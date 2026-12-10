use std::path::Path;

use anyhow::{Context, Result};
use base64::Engine as _;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

use crate::model::{Block, BlockKind, Chapter, Document, Format, Inline, InlineStyle};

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
        cover: None,
        source_path: path.to_path_buf(),
        source_size: bytes.len() as u64,
        source_mtime: 0,
        cache_key: String::new(),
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
    let mut cover_binary_id: String = String::new();
    let mut binary_data = String::new();
    let mut in_binary = false;

    let mut buf = Vec::new();
    loop {
        let event = reader
            .read_event_into(&mut buf)
            .context("Malformed FB2 XML")?;
        match event {
            Event::Start(e) => {
                let local = e.local_name();
                let name = local.as_ref();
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
                    "binary" => {
                        let id = attr_value(&e, "id").unwrap_or_default();
                        let wanted = cover_href
                            .as_deref()
                            .map(|h| h.trim_start_matches('#'))
                            .unwrap_or("");
                        if !wanted.is_empty() && id == wanted {
                            in_binary = true;
                            cover_binary_id = id;
                            binary_data.clear();
                        }
                    }
                    "section" => {
                        finish_chapter(&mut doc.chapters, &mut current);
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
                    "empty-line" if in_title == 0 => {
                        flush_block(&mut current, &mut block);
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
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
                        if !cover_binary_id.is_empty() {
                            let cleaned: String =
                                binary_data.chars().filter(|c| !c.is_whitespace()).collect();
                            if let Ok(bytes) =
                                base64::engine::general_purpose::STANDARD.decode(cleaned)
                            {
                                doc.cover = Some(bytes);
                            }
                        }
                        binary_data.clear();
                    }
                    "section" => {
                        if !current.blocks.is_empty() {
                            finish_chapter(&mut doc.chapters, &mut current);
                        }
                    }
                    "title" if in_description == 0 => {
                        in_title = in_title.saturating_sub(1);
                        let title = collapse(&title_buf);
                        if !title.is_empty() && current.title.is_empty() {
                            current.title = title;
                        }
                    }
                    "p" => {
                        if in_title == 0 {
                            flush_block(&mut current, &mut block);
                        }
                    }
                    "subtitle" | "v" | "text" => {
                        if in_title == 0 {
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
                if in_binary {
                    binary_data.push_str(&value);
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
                if in_binary {
                    binary_data.push_str(&value);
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
                if in_binary {
                    binary_data.push_str(&value);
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

fn flush_block(current: &mut Chapter, block: &mut Option<Block>) {
    let Some(mut finished) = block.take() else {
        return;
    };
    finished.inlines = normalize_inlines(finished.inlines);
    if finished.inlines.is_empty() {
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
        _ => String::new(),
    }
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
}
