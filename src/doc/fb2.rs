use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use base64::Engine as _;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

use crate::doc::{MAX_INLINE_IMAGE_BYTES, MAX_INLINE_IMAGES_TOTAL};
use crate::model::{Block, BlockKind, Chapter, Document, Format, Inline, InlineStyle};

/// Longest note text shown in the hover tooltip.
const MAX_NOTE_CHARS: usize = 2_000;

#[derive(Default)]
struct AnchorCapture {
    id: String,
    depth: usize,
    text: String,
}

#[derive(Clone, Copy)]
enum MetaField {
    BookTitle,
    FirstName,
    MiddleName,
    LastName,
    Nickname,
    Language,
}

#[derive(Default)]
struct AuthorBuffer {
    first: String,
    middle: String,
    last: String,
    nickname: String,
}

impl AuthorBuffer {
    fn finish(&self) -> Option<String> {
        let mut name = String::new();
        for part in [&self.first, &self.middle, &self.last] {
            if !part.trim().is_empty() {
                if !name.is_empty() {
                    name.push(' ');
                }
                name.push_str(part.trim());
            }
        }
        if name.is_empty() {
            name = self.nickname.trim().to_string();
        }
        (!name.is_empty()).then_some(name)
    }
}

pub fn parse(bytes: &[u8], path: &Path) -> Result<Document> {
    let original_len = bytes.len();
    // FB2 files are XML and may declare a legacy single-byte encoding such as
    // windows-1251. quick-xml works on bytes and rejects non-UTF-8 text, so
    // transcode the document first when its declaration asks for it.
    let decoded = decode_xml(bytes);
    let bytes: &[u8] = decoded.as_deref().unwrap_or(bytes);

    let mut reader = Reader::from_reader(bytes);
    reader.config_mut().trim_text(false);
    reader.config_mut().allow_dangling_amp = true;
    reader.config_mut().allow_unmatched_ends = true;

    let mut doc = Document {
        format: Format::Fb2,
        title: String::new(),
        author: String::new(),
        language: String::new(),
        chapters: Vec::new(),
        pdf: None,
        cover: None,
        images: HashMap::new(),
        notes: HashMap::new(),
        source_path: path.to_path_buf(),
        source_size: original_len as u64,
        source_mtime: 0,
        cache_key: String::new(),
        char_count_cache: Default::default(),
    };
    let mut authors: Vec<String> = Vec::new();
    let mut author = AuthorBuffer::default();

    let mut in_description = 0usize;
    let mut in_title_info = 0usize;
    let mut in_author = false;
    let mut meta_field: Option<MetaField> = None;
    let mut meta_buf = String::new();

    let mut in_title = 0usize;
    let mut title_buf = String::new();
    let mut current = Chapter::default();
    let mut block: Option<Block> = None;
    let mut styles: Vec<InlineStyle> = vec![InlineStyle::default()];
    let mut quote_depth = 0usize;

    let mut cover_href: Option<String> = None;
    let mut binary_id = String::new();
    let mut binary_data = String::new();
    let mut in_binary = false;
    let mut binary_oversized = false;
    let mut image_budget = 0usize;

    // Footnote bodies are parsed for their text but must not become chapters.
    let mut notes_body_depth = 0usize;
    let mut element_depth = 0usize;
    let mut anchors: Vec<AnchorCapture> = Vec::new();

    let mut buf = Vec::new();
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .context("Malformed FB2 XML")?;
        match event {
            Event::Start(e) => {
                element_depth += 1;
                let local = e.local_name();
                let name = local.as_ref();
                if notes_body_depth > 0
                    && let Some(id) = attr_value(&e, "id")
                    && !id.is_empty()
                {
                    anchors.push(AnchorCapture {
                        id,
                        depth: element_depth,
                        text: String::new(),
                    });
                }
                match name {
                    "description" => in_description += 1,
                    "title-info" if in_description > 0 => in_title_info += 1,
                    "author" if in_description > 0 => {
                        in_author = true;
                        author = AuthorBuffer::default();
                    }
                    "book-title" if in_title_info > 0 => {
                        set_field(&mut meta_field, &mut meta_buf, MetaField::BookTitle)
                    }
                    "first-name" if in_title_info > 0 => {
                        set_field(&mut meta_field, &mut meta_buf, MetaField::FirstName)
                    }
                    "middle-name" if in_title_info > 0 => {
                        set_field(&mut meta_field, &mut meta_buf, MetaField::MiddleName)
                    }
                    "last-name" if in_title_info > 0 => {
                        set_field(&mut meta_field, &mut meta_buf, MetaField::LastName)
                    }
                    "nickname" if in_title_info > 0 => {
                        set_field(&mut meta_field, &mut meta_buf, MetaField::Nickname)
                    }
                    "lang" if in_title_info > 0 => {
                        set_field(&mut meta_field, &mut meta_buf, MetaField::Language)
                    }
                    "coverpage" if in_description > 0 => {}
                    "image" if in_description > 0 => {
                        if let Some(href) = attr_value(&e, "href") {
                            cover_href = Some(href);
                        }
                    }
                    "body" => {
                        let body_name = attr_value(&e, "name")
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        if matches!(body_name.as_str(), "notes" | "footnotes" | "comments") {
                            if notes_body_depth == 0 {
                                flush_block(&mut current, &mut block);
                                finish_chapter(&mut doc.chapters, &mut current);
                            }
                            notes_body_depth += 1;
                        }
                    }
                    "binary" => {
                        in_binary = true;
                        binary_id = attr_value(&e, "id").unwrap_or_default();
                        binary_data.clear();
                        binary_oversized = false;
                    }
                    "section" => {
                        if notes_body_depth == 0 {
                            finish_chapter(&mut doc.chapters, &mut current);
                        }
                    }
                    "title" if notes_body_depth > 0 => push_capture_space(&mut anchors),
                    "p" | "subtitle" | "v" | "text" if notes_body_depth > 0 => {
                        push_capture_space(&mut anchors)
                    }
                    "title" if in_description == 0 => {
                        in_title += 1;
                        title_buf.clear();
                    }
                    "p" if in_title == 0 => {
                        flush_block(&mut current, &mut block);
                        block = Some(Block {
                            kind: if quote_depth > 0 {
                                BlockKind::Quote
                            } else {
                                BlockKind::Paragraph
                            },
                            inlines: Vec::new(),
                        });
                    }
                    "subtitle" if in_title == 0 => {
                        flush_block(&mut current, &mut block);
                        block = Some(Block {
                            kind: BlockKind::Heading(2),
                            inlines: Vec::new(),
                        });
                    }
                    "v" | "text" if in_title == 0 => {
                        flush_block(&mut current, &mut block);
                        block = Some(Block {
                            kind: if quote_depth > 0 {
                                BlockKind::Quote
                            } else {
                                BlockKind::Paragraph
                            },
                            inlines: Vec::new(),
                        });
                    }
                    "image" if in_description == 0 && in_title == 0 && notes_body_depth == 0 => {
                        push_image_block(&mut current, &mut block, &e);
                    }
                    "cite" | "epigraph" => quote_depth += 1,
                    "strong" => push_style(&mut styles, |s| s.bold = true),
                    "emphasis" => push_style(&mut styles, |s| s.italic = true),
                    "code" => push_style(&mut styles, |s| s.code = true),
                    "strikethrough" => {}
                    "a" => {
                        let href = attr_value(&e, "href");
                        push_style(&mut styles, |s| s.link = href.clone());
                    }
                    "style" => {
                        let style_name = attr_value(&e, "name")
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let bold = style_name.contains("bold");
                        let italic = style_name.contains("italic");
                        push_style(&mut styles, |s| {
                            s.bold |= bold;
                            s.italic |= italic;
                        });
                    }
                    _ => {}
                }
            }
            Event::Empty(e) => {
                let local = e.local_name();
                let name = local.as_ref();
                match name {
                    "image" if in_description > 0 => {
                        if let Some(href) = attr_value(&e, "href") {
                            cover_href = Some(href);
                        }
                    }
                    "empty-line" if in_title == 0 && notes_body_depth == 0 => {
                        flush_block(&mut current, &mut block);
                    }
                    "image" if in_description == 0 && in_title == 0 && notes_body_depth == 0 => {
                        push_image_block(&mut current, &mut block, &e);
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                // Finish capturing the text of any note anchor that ends here.
                while anchors.last().is_some_and(|a| a.depth == element_depth) {
                    if let Some(capture) = anchors.pop() {
                        store_note(&mut doc.notes, capture);
                    }
                }
                let local = e.local_name();
                let name = local.as_ref();
                match name {
                    "description" => in_description = in_description.saturating_sub(1),
                    "title-info" => in_title_info = in_title_info.saturating_sub(1),
                    "author" if in_author => {
                        in_author = false;
                        if let Some(name) = author.finish() {
                            authors.push(name);
                        }
                    }
                    "book-title" | "first-name" | "middle-name" | "last-name" | "nickname"
                    | "lang"
                        if meta_field.is_some() =>
                    {
                        finish_field(&mut doc, &mut author, &mut meta_field, &mut meta_buf);
                    }
                    "binary" if in_binary => {
                        in_binary = false;
                        if !binary_oversized && !binary_id.is_empty() {
                            let cleaned: String =
                                binary_data.chars().filter(|c| !c.is_whitespace()).collect();
                            if let Ok(bytes) =
                                base64::engine::general_purpose::STANDARD.decode(cleaned)
                                && bytes.len() <= MAX_INLINE_IMAGE_BYTES
                                && image_budget + bytes.len() <= MAX_INLINE_IMAGES_TOTAL
                            {
                                image_budget += bytes.len();
                                doc.images
                                    .insert(std::mem::take(&mut binary_id), bytes.into());
                            }
                        }
                        binary_data.clear();
                    }
                    "body" => {
                        notes_body_depth = notes_body_depth.saturating_sub(1);
                    }
                    "section" => {
                        if notes_body_depth == 0 && !current.blocks.is_empty() {
                            finish_chapter(&mut doc.chapters, &mut current);
                        }
                    }
                    "title" if in_description == 0 && notes_body_depth == 0 => {
                        in_title = in_title.saturating_sub(1);
                        let title = collapse(&title_buf);
                        if !title.is_empty() && current.title.is_empty() {
                            current.title = title;
                        }
                    }
                    "p" => {
                        if in_title == 0 && notes_body_depth == 0 {
                            flush_block(&mut current, &mut block);
                        }
                    }
                    "subtitle" | "v" | "text" => {
                        if in_title == 0 && notes_body_depth == 0 {
                            flush_block(&mut current, &mut block);
                        }
                    }
                    "cite" | "epigraph" => quote_depth = quote_depth.saturating_sub(1),
                    "strong" | "emphasis" | "code" | "strikethrough" | "a" | "style"
                        if styles.len() > 1 =>
                    {
                        styles.pop();
                    }
                    _ => {}
                }
                element_depth = element_depth.saturating_sub(1);
            }
            Event::Text(text) => {
                let value = text.as_ref().to_string();
                append_text(
                    &mut doc,
                    &mut author,
                    &mut meta_field,
                    &mut meta_buf,
                    &mut title_buf,
                    &mut block,
                    &styles,
                    in_description,
                    in_title_info,
                    in_title,
                    in_binary,
                    &value,
                );
                capture_anchor_text(&mut anchors, notes_body_depth, &value);
                if in_binary {
                    append_binary(&mut binary_data, &mut binary_oversized, &value);
                }
            }
            Event::CData(text) => {
                let value = text.as_ref().to_string();
                append_text(
                    &mut doc,
                    &mut author,
                    &mut meta_field,
                    &mut meta_buf,
                    &mut title_buf,
                    &mut block,
                    &styles,
                    in_description,
                    in_title_info,
                    in_title,
                    in_binary,
                    &value,
                );
                capture_anchor_text(&mut anchors, notes_body_depth, &value);
                if in_binary {
                    append_binary(&mut binary_data, &mut binary_oversized, &value);
                }
            }
            Event::GeneralRef(reference) => {
                let value = resolve_reference(reference.as_ref());
                append_text(
                    &mut doc,
                    &mut author,
                    &mut meta_field,
                    &mut meta_buf,
                    &mut title_buf,
                    &mut block,
                    &styles,
                    in_description,
                    in_title_info,
                    in_title,
                    in_binary,
                    &value,
                );
                capture_anchor_text(&mut anchors, notes_body_depth, &value);
                if in_binary {
                    append_binary(&mut binary_data, &mut binary_oversized, &value);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }

    flush_block(&mut current, &mut block);
    finish_chapter(&mut doc.chapters, &mut current);
    if !authors.is_empty() {
        doc.author = authors.join(", ");
    }

    // The cover image is just another `<binary>`; resolve it after the whole
    // file has been read so its position in the document does not matter.
    if let Some(href) = cover_href {
        let id = href.trim().trim_start_matches('#');
        if let Some(bytes) = doc.images.get(id) {
            doc.cover = Some(bytes.clone());
        }
    }

    if doc.chapters.is_empty() && !doc.title.is_empty() {
        doc.chapters.push(Chapter {
            title: doc.title.clone(),
            blocks: vec![Block::paragraph("No text content found.")],
        });
    }

    Ok(doc)
}

#[allow(clippy::too_many_arguments)]
fn append_text(
    doc: &mut Document,
    author: &mut AuthorBuffer,
    meta_field: &mut Option<MetaField>,
    meta_buf: &mut String,
    title_buf: &mut String,
    block: &mut Option<Block>,
    styles: &[InlineStyle],
    in_description: usize,
    in_title_info: usize,
    in_title: usize,
    in_binary: bool,
    value: &str,
) {
    if in_binary {
        return;
    }
    if let Some(field) = *meta_field {
        meta_buf.push_str(value);
        let _ = field;
        return;
    }
    if in_description > 0 {
        if in_title_info > 0 && author_has_field(author) {
            // Handled by the active meta field; nothing else to do.
        }
        return;
    }
    if in_title > 0 {
        title_buf.push_str(value);
        return;
    }
    if let Some(block) = block {
        append_inline(
            &mut block.inlines,
            value,
            styles.last().cloned().unwrap_or_default(),
        );
    }
    let _ = doc;
}

fn author_has_field(_author: &AuthorBuffer) -> bool {
    false
}

fn set_field(field: &mut Option<MetaField>, buffer: &mut String, value: MetaField) {
    *field = Some(value);
    buffer.clear();
}

fn finish_field(
    doc: &mut Document,
    author: &mut AuthorBuffer,
    field: &mut Option<MetaField>,
    buffer: &mut String,
) {
    let value = collapse(buffer);
    let Some(kind) = field.take() else {
        return;
    };
    match kind {
        MetaField::BookTitle => doc.title = value,
        MetaField::FirstName => author.first = value,
        MetaField::MiddleName => author.middle = value,
        MetaField::LastName => author.last = value,
        MetaField::Nickname => author.nickname = value,
        MetaField::Language => doc.language = value,
    }
    buffer.clear();
}

fn push_style(styles: &mut Vec<InlineStyle>, mutate: impl FnOnce(&mut InlineStyle)) {
    let mut style = styles.last().cloned().unwrap_or_default();
    mutate(&mut style);
    styles.push(style);
}

/// Append the visible content of a note element to every open anchor inside a
/// notes body. Anchors are opened for elements carrying an `id`.
fn capture_anchor_text(anchors: &mut [AnchorCapture], notes_body_depth: usize, value: &str) {
    if notes_body_depth == 0 {
        return;
    }
    for anchor in anchors.iter_mut() {
        anchor.text.push_str(value);
    }
}

/// Separate paragraphs/titles inside a note so their text does not run
/// together in the tooltip.
fn push_capture_space(anchors: &mut [AnchorCapture]) {
    for anchor in anchors.iter_mut() {
        if !anchor.text.is_empty() && !anchor.text.chars().last().is_some_and(char::is_whitespace) {
            anchor.text.push(' ');
        }
    }
}

fn store_note(notes: &mut HashMap<String, String>, capture: AnchorCapture) {
    let mut text = collapse(&capture.text);
    if text.is_empty() {
        return;
    }
    if let Some(rest) = strip_note_marker(&text, &capture.id) {
        text = rest;
    }
    if text.chars().count() > MAX_NOTE_CHARS {
        text = text.chars().take(MAX_NOTE_CHARS).collect();
        text.push('…');
    }
    notes.entry(capture.id).or_insert(text);
}

/// Drop a leading marker such as `1`, `1.` or `[1]` that merely repeats the
/// reference number already visible in the text. The marker must match the
/// trailing digits of the anchor id (for example `n_7` → `7`), so a note that
/// genuinely starts with a year is left alone.
fn strip_note_marker(text: &str, id: &str) -> Option<String> {
    let expected: String = id
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if expected.is_empty() {
        return None;
    }
    let mut parts = text.splitn(2, char::is_whitespace);
    let first = parts.next()?;
    let rest = parts.next()?.trim();
    if rest.is_empty() {
        return None;
    }
    let marker = first.trim_matches(|c: char| {
        matches!(c, '[' | ']' | '(' | ')' | '.' | ',' | ':' | '-' | '–' | '—')
    });
    (marker == expected).then(|| rest.to_string())
}

fn push_image_block(current: &mut Chapter, block: &mut Option<Block>, e: &BytesStart<'_>) {
    let Some(href) = attr_value(e, "href") else {
        return;
    };
    let id = href.trim().trim_start_matches('#').to_string();
    if id.is_empty() {
        return;
    }
    // An image inline may sit between two text runs of the same paragraph.
    // Keep a paragraph open after the image so the trailing text is not lost.
    let continuation = block.is_some();
    flush_block(current, block);
    current.blocks.push(Block {
        kind: BlockKind::Image(id),
        inlines: Vec::new(),
    });
    if continuation {
        *block = Some(Block {
            kind: BlockKind::Paragraph,
            inlines: Vec::new(),
        });
    }
}

fn append_binary(data: &mut String, oversized: &mut bool, value: &str) {
    if *oversized {
        return;
    }
    data.push_str(value);
    // Base64 is ~4/3 of the decoded size; 2x leaves comfortable headroom.
    if data.len() > MAX_INLINE_IMAGE_BYTES.saturating_mul(2) {
        *oversized = true;
        data.clear();
    }
}

fn flush_block(current: &mut Chapter, block: &mut Option<Block>) {
    let Some(mut finished) = block.take() else {
        return;
    };
    finished.inlines = normalize_inlines(finished.inlines);
    if finished.inlines.is_empty() && !matches!(finished.kind, BlockKind::Image(_)) {
        return;
    }
    current.blocks.push(finished);
}

fn finish_chapter(chapters: &mut Vec<Chapter>, current: &mut Chapter) {
    if current.blocks.is_empty() && current.title.is_empty() {
        return;
    }
    let chapter = std::mem::take(current);
    chapters.push(chapter);
}

fn append_inline(inlines: &mut Vec<Inline>, text: &str, style: InlineStyle) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = inlines.last_mut()
        && last.style == style
    {
        last.text.push_str(text);
    } else {
        inlines.push(Inline {
            text: text.to_string(),
            style,
        });
    }
}

fn normalize_inlines(raw: Vec<Inline>) -> Vec<Inline> {
    let mut out: Vec<Inline> = Vec::new();
    let mut pending_space = false;
    for inline in raw {
        for ch in inline.text.chars() {
            if ch.is_whitespace() {
                pending_space = true;
            } else {
                if pending_space && !out.is_empty() {
                    append_char(&mut out, ' ', &inline.style);
                }
                pending_space = false;
                append_char(&mut out, ch, &inline.style);
            }
        }
    }
    if let Some(last) = out.last_mut() {
        while last.text.ends_with(' ') {
            last.text.pop();
        }
    }
    out.retain(|inline| !inline.text.is_empty());
    out
}

fn append_char(out: &mut Vec<Inline>, ch: char, style: &InlineStyle) {
    if let Some(last) = out.last_mut()
        && last.style == *style
    {
        last.text.push(ch);
    } else {
        out.push(Inline {
            text: ch.to_string(),
            style: style.clone(),
        });
    }
}

fn attr_value(start: &BytesStart<'_>, name: &str) -> Option<String> {
    for attribute in start.attributes().flatten() {
        if attribute.key.local_name().as_ref() == name {
            return attribute
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned());
        }
    }
    None
}

fn resolve_reference(name: &str) -> String {
    if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
        return u32::from_str_radix(hex, 16)
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_default();
    }
    if let Some(dec) = name.strip_prefix('#') {
        return dec
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_default();
    }
    match name {
        "amp" => "&".to_string(),
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "quot" => "\"".to_string(),
        "apos" => "'".to_string(),
        "nbsp" => " ".to_string(),
        "mdash" => "—".to_string(),
        "ndash" => "–".to_string(),
        "hellip" => "…".to_string(),
        "laquo" => "«".to_string(),
        "raquo" => "»".to_string(),
        "ldquo" => "“".to_string(),
        "rdquo" => "”".to_string(),
        "lsquo" => "‘".to_string(),
        "rsquo" => "’".to_string(),
        "bull" => "•".to_string(),
        "middot" => "·".to_string(),
        "copy" => "©".to_string(),
        "reg" => "®".to_string(),
        "trade" => "™".to_string(),
        "deg" => "°".to_string(),
        "plusmn" => "±".to_string(),
        "times" => "×".to_string(),
        "divide" => "÷".to_string(),
        "euro" => "€".to_string(),
        "sect" => "§".to_string(),
        "para" => "¶".to_string(),
        "dagger" => "†".to_string(),
        "frac12" => "½".to_string(),
        "frac14" => "¼".to_string(),
        "frac34" => "¾".to_string(),
        "sup2" => "²".to_string(),
        "sup3" => "³".to_string(),
        "micro" => "µ".to_string(),
        // Soft hyphen and zero-width characters are invisible by design.
        "shy" | "zwj" | "zwnj" | "ensp" | "emsp" | "thinsp" => String::new(),
        _ => String::new(),
    }
}

/// Convert a legacy-encoded FB2 document to UTF-8. Returns `None` when the
/// bytes are already usable, so the common UTF-8 path stays allocation-free.
fn decode_xml(bytes: &[u8]) -> Option<Vec<u8>> {
    if let Some(bom_stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some(bom_stripped.to_vec());
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let encoding = if bytes[0] == 0xFF {
            encoding_rs::UTF_16LE
        } else {
            encoding_rs::UTF_16BE
        };
        let (text, _, _) = encoding.decode(bytes);
        return Some(text.into_owned().into_bytes());
    }
    if let Some(label) = xml_encoding_declaration(bytes) {
        let label = label.trim();
        if label.eq_ignore_ascii_case("utf-8") || label.eq_ignore_ascii_case("utf8") {
            return std::str::from_utf8(bytes)
                .is_err()
                .then(|| crate::doc::decode_text(bytes).into_bytes());
        }
        if let Some(encoding) = encoding_rs::Encoding::for_label(label.as_bytes())
            && encoding != encoding_rs::UTF_8
        {
            let (text, _, _) = encoding.decode(bytes);
            return Some(text.into_owned().into_bytes());
        }
    }
    std::str::from_utf8(bytes)
        .is_err()
        .then(|| crate::doc::decode_text(bytes).into_bytes())
}

/// Read `encoding="..."` from the XML declaration without decoding the whole
/// file. The declaration is ASCII, so a lossy conversion is safe here.
fn xml_encoding_declaration(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(1024)];
    let head = String::from_utf8_lossy(head);
    let lower = head.to_ascii_lowercase();
    let index = lower.find("encoding")?;
    let rest = head.get(index + "encoding".len()..)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &rest[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_fb2() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
<description><title-info><book-title>Test Book</book-title><author><first-name>Ada</first-name><last-name>Lovelace</last-name></author><lang>en</lang></title-info></description>
<body><section><title><p>Chapter One</p></title><p>Hello <emphasis>world</emphasis>.</p></section>
<section><title><p>Chapter Two</p></title><p>Second.</p></section></body>
</FictionBook>"#;
        let doc = parse(xml.as_bytes(), Path::new("test.fb2")).unwrap();
        assert_eq!(doc.title, "Test Book");
        assert_eq!(doc.author, "Ada Lovelace");
        assert_eq!(doc.chapters.len(), 2);
        assert_eq!(doc.chapters[0].title, "Chapter One");
        assert!(
            doc.chapters[0].blocks[0]
                .inlines
                .iter()
                .any(|i| i.style.italic)
        );
    }

    #[test]
    fn decodes_windows_1251_and_legacy_entities() {
        let xml = "<?xml version=\"1.0\" encoding=\"windows-1251\"?>\
<FictionBook xmlns=\"http://www.gribuser.ru/xml/fictionbook/2.0\">\
<description><title-info><book-title>Бойцовский клуб</book-title>\
<author><first-name>Чак</first-name><last-name>Паланик</last-name></author>\
</title-info></description>\
<body><section><title><p>Глава</p></title>\
<p>Текст &mdash; с тире &laquo;и кавычками&raquo;.</p></section></body></FictionBook>";
        let (encoded, _, _) = encoding_rs::WINDOWS_1251.encode(xml);
        let doc = parse(&encoded, Path::new("cp1251.fb2")).unwrap();
        assert_eq!(doc.title, "Бойцовский клуб");
        assert_eq!(doc.author, "Чак Паланик");
        assert_eq!(
            doc.chapters[0].blocks[0].text(),
            "Текст — с тире «и кавычками»."
        );
    }

    #[test]
    fn parses_images_cover_and_notes() {
        let xml = r##"<?xml version="1.0" encoding="utf-8"?>
<FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0" xmlns:l="http://www.w3.org/1999/xlink">
<description><title-info><book-title>Illustrated</book-title></title-info>
<coverpage><image l:href="#cover"/></coverpage></description>
<body><section><title><p>Chapter</p></title>
<p>Text with a reference <a l:href="#n1">[1]</a> and a picture.</p>
<image l:href="#pic1"/>
</section></body>
<body name="notes"><section id="n1"><title><p>1</p></title><p>The note body.</p></section></body>
<binary id="pic1" content-type="image/png">QUJD</binary>
<binary id="cover" content-type="image/png">QUJD</binary>
</FictionBook>"##;
        let doc = parse(xml.as_bytes(), Path::new("test.fb2")).unwrap();
        assert_eq!(doc.chapters.len(), 1, "notes must not become a chapter");
        assert_eq!(
            doc.images.get("pic1").map(|bytes| bytes.as_ref()),
            Some(b"ABC".as_slice())
        );
        assert_eq!(doc.cover.as_deref(), Some(b"ABC".as_slice()));
        assert_eq!(
            doc.notes.get("n1").map(String::as_str),
            Some("The note body.")
        );
        assert!(
            doc.chapters[0]
                .blocks
                .iter()
                .any(|b| matches!(&b.kind, BlockKind::Image(id) if id == "pic1")),
            "the image reference should become an image block"
        );
        assert!(
            doc.chapters[0]
                .blocks
                .iter()
                .flat_map(|b| &b.inlines)
                .any(|inline| inline.style.link.as_deref() == Some("#n1"))
        );
    }
}
