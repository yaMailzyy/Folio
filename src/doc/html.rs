use std::path::Path;

use anyhow::Result;
use ego_tree::NodeRef;
use scraper::node::Element;
use scraper::{Html, Node, Selector};

use crate::doc::decode_text;
use crate::model::{Block, BlockKind, Chapter, Document, Format, Inline, InlineStyle};

pub fn parse_document_file(bytes: &[u8], path: &Path) -> Result<Document> {
    let html = decode_text(bytes);
    let (blocks, heading) = blocks_from_html(&html);
    let fallback = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .to_string();
    let title = heading.filter(|h| !h.trim().is_empty()).unwrap_or(fallback);

    let blocks = if blocks.is_empty() {
        vec![Block::paragraph("This file appears to be empty.")]
    } else {
        blocks
    };

    Ok(Document {
        format: Format::Html,
        title: title.clone(),
        author: String::new(),
        language: String::new(),
        chapters: vec![Chapter { title, blocks }],
        pdf: None,
        cover: None,
        images: Default::default(),
        notes: Default::default(),
        source_path: path.to_path_buf(),
        source_size: bytes.len() as u64,
        source_mtime: 0,
        cache_key: String::new(),
        char_count_cache: Default::default(),
    })
}

/// Convert the body of an HTML/XHTML document into styled blocks.
/// Returns the blocks and the text of the first level-1 heading, if any.
pub fn blocks_from_html(html: &str) -> (Vec<Block>, Option<String>) {
    blocks_from_html_with_images(html, &mut |_| None)
}

/// Like [`blocks_from_html`], but asks `resolve` for the key of every image
/// referenced by the document. Returning `None` drops the image.
///
/// The shared walker stays format-agnostic: EPUB supplies archive paths,
/// standalone HTML has no image store and passes a resolver that always fails.
pub fn blocks_from_html_with_images(
    html: &str,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
) -> (Vec<Block>, Option<String>) {
    let document = Html::parse_document(html);
    let body_selector = Selector::parse("body").expect("valid selector");
    let body = document
        .select(&body_selector)
        .next()
        .unwrap_or_else(|| document.root_element());

    let mut blocks = Vec::new();
    walk_blocks(*body, &mut blocks, false, resolve);

    let heading_selector = Selector::parse("h1").expect("valid selector");
    let heading = document
        .select(&heading_selector)
        .next()
        .map(|element| collapse_text(element.text()));

    (blocks, heading)
}

fn walk_blocks(
    node: NodeRef<Node>,
    out: &mut Vec<Block>,
    quoted: bool,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
) {
    for child in node.children() {
        match child.value() {
            Node::Element(element) => {
                let name = element.name();
                match name {
                    "script" | "style" | "head" | "template" | "noscript" => {}
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        let level = name[1..].parse::<u8>().unwrap_or(1);
                        push_inline_blocks(out, BlockKind::Heading(level), child, resolve);
                    }
                    "p" => {
                        let kind = if quoted {
                            BlockKind::Quote
                        } else {
                            BlockKind::Paragraph
                        };
                        push_inline_blocks(out, kind, child, resolve);
                    }
                    "blockquote" => walk_blocks(child, out, true, resolve),
                    "pre" => {
                        let text = element_text_preserve(child);
                        if !text.trim().is_empty() {
                            out.push(Block {
                                kind: BlockKind::Preformatted,
                                inlines: vec![Inline::new(text)],
                            });
                        }
                    }
                    "hr" => out.push(Block {
                        kind: BlockKind::Rule,
                        inlines: Vec::new(),
                    }),
                    "img" | "image" => push_image_block(out, element, resolve),
                    "ul" | "ol" => {
                        let ordered = name == "ol";
                        let mut index = 1usize;
                        for item in child.children() {
                            if let Node::Element(item_element) = item.value()
                                && item_element.name() == "li"
                            {
                                let marker = if ordered {
                                    format!("{index}.")
                                } else {
                                    "•".to_string()
                                };
                                index += 1;
                                push_inline_blocks(
                                    out,
                                    BlockKind::ListItem(Some(marker)),
                                    item,
                                    resolve,
                                );
                            }
                        }
                    }
                    "table" => walk_table(child, out, resolve),
                    "div" | "section" | "article" | "header" | "footer" | "main" | "aside"
                    | "figure" | "figcaption" | "body" | "html" | "nav" => {
                        walk_blocks(child, out, quoted, resolve);
                    }
                    "br" => {}
                    _ => {
                        if has_block_descendant(child) {
                            walk_blocks(child, out, quoted, resolve);
                        } else {
                            let kind = if quoted {
                                BlockKind::Quote
                            } else {
                                BlockKind::Paragraph
                            };
                            push_inline_blocks(out, kind, child, resolve);
                        }
                    }
                }
            }
            Node::Text(text) => {
                let value = text.text.trim();
                if !value.is_empty() {
                    out.push(Block::paragraph(collapse_text(std::iter::once(value))));
                }
            }
            _ => {}
        }
    }
}

/// Tables are flattened into one paragraph per row. Images are kept as image
/// blocks and emitted after the row they belong to.
fn walk_table(
    table: NodeRef<Node>,
    out: &mut Vec<Block>,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
) {
    for row in table
        .descendants()
        .filter_map(|node| node.value().as_element().map(|e| (node, e)))
        .filter(|(_, e)| e.name() == "tr")
    {
        let mut cells: Vec<String> = Vec::new();
        let mut images: Vec<Block> = Vec::new();
        for cell in row.0.children() {
            let Some(element) = cell.value().as_element() else {
                continue;
            };
            if element.name() != "td" && element.name() != "th" {
                continue;
            }
            let mut blocks = Vec::new();
            push_inline_blocks(&mut blocks, BlockKind::Paragraph, cell, resolve);
            let mut text = String::new();
            for block in blocks {
                if matches!(block.kind, BlockKind::Image(_)) {
                    images.push(block);
                    continue;
                }
                let value = collapse_text(block.inlines.iter().map(|inline| inline.text.as_str()));
                if !value.is_empty() {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(&value);
                }
            }
            if !text.is_empty() {
                cells.push(text);
            }
        }
        if !cells.is_empty() {
            out.push(Block::paragraph(cells.join(" · ")));
        }
        out.append(&mut images);
    }
}

/// Collect the inline content of a block, splitting it around images.
fn push_inline_blocks(
    out: &mut Vec<Block>,
    kind: BlockKind,
    node: NodeRef<Node>,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
) {
    let mut pending = Vec::new();
    let mut marker_pending = matches!(kind, BlockKind::ListItem(Some(_)));
    collect_inline_blocks(
        node,
        &InlineStyle::default(),
        out,
        &kind,
        &mut pending,
        &mut marker_pending,
        resolve,
    );
    flush_inline_block(out, &kind, &mut pending, &mut marker_pending);
}

#[allow(clippy::too_many_arguments)]
fn collect_inline_blocks(
    node: NodeRef<Node>,
    base: &InlineStyle,
    out: &mut Vec<Block>,
    kind: &BlockKind,
    pending: &mut Vec<Inline>,
    marker_pending: &mut bool,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
) {
    for child in node.children() {
        match child.value() {
            Node::Text(text) => append_text(pending, &text.text, base.clone()),
            Node::Element(element) => {
                let name = element.name();
                let mut style = base.clone();
                match name {
                    "script" | "style" | "template" => continue,
                    "br" => {
                        pending.push(Inline {
                            text: "\n".to_string(),
                            style,
                        });
                        continue;
                    }
                    "img" | "image" => {
                        if let Some(key) = image_key(element, resolve) {
                            flush_inline_block(out, kind, pending, marker_pending);
                            out.push(Block {
                                kind: BlockKind::Image(key),
                                inlines: Vec::new(),
                            });
                        }
                        continue;
                    }
                    "strong" | "b" => style.bold = true,
                    "em" | "i" => style.italic = true,
                    "code" | "tt" | "kbd" | "samp" => style.code = true,
                    "a" => {
                        if let Some(href) = element.attr("href") {
                            style.link = Some(href.to_string());
                        }
                    }
                    _ => {}
                }
                collect_inline_blocks(child, &style, out, kind, pending, marker_pending, resolve);
            }
            _ => {}
        }
    }
}

fn flush_inline_block(
    out: &mut Vec<Block>,
    kind: &BlockKind,
    pending: &mut Vec<Inline>,
    marker_pending: &mut bool,
) {
    if pending.is_empty() {
        return;
    }
    let inlines = clean_inlines(std::mem::take(pending));
    if inlines.is_empty() {
        return;
    }
    let kind = match kind {
        BlockKind::ListItem(Some(marker)) if *marker_pending => {
            *marker_pending = false;
            BlockKind::ListItem(Some(marker.clone()))
        }
        BlockKind::ListItem(_) => BlockKind::ListItem(None),
        other => other.clone(),
    };
    out.push(Block { kind, inlines });
}

fn push_image_block(
    out: &mut Vec<Block>,
    element: &Element,
    resolve: &mut dyn FnMut(&str) -> Option<String>,
) {
    if let Some(key) = image_key(element, resolve) {
        out.push(Block {
            kind: BlockKind::Image(key),
            inlines: Vec::new(),
        });
    }
}

/// Find the source of an `<img>` or SVG `<image>` and resolve it to a key.
fn image_key(element: &Element, resolve: &mut dyn FnMut(&str) -> Option<String>) -> Option<String> {
    let src = element
        .attr("src")
        .or_else(|| {
            element
                .attrs()
                .find_map(|(name, value)| (name == "href").then_some(value))
        })?
        .trim();
    resolve(src)
}

fn append_text(out: &mut Vec<Inline>, text: &str, style: InlineStyle) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.style == style
    {
        last.text.push_str(text);
    } else {
        out.push(Inline {
            text: text.to_string(),
            style,
        });
    }
}

/// Collapse runs of whitespace to single spaces, but keep a single space across
/// inline style boundaries so words do not run together.
fn clean_inlines(raw: Vec<Inline>) -> Vec<Inline> {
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

fn has_block_descendant(node: NodeRef<Node>) -> bool {
    node.descendants().any(|child| {
        child
            .value()
            .as_element()
            .map(|element| {
                matches!(
                    element.name(),
                    "p" | "div"
                        | "section"
                        | "article"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "ul"
                        | "ol"
                        | "li"
                        | "blockquote"
                        | "pre"
                        | "table"
                        | "figure"
                )
            })
            .unwrap_or(false)
    })
}

fn element_text_preserve(node: NodeRef<Node>) -> String {
    let mut text = String::new();
    for descendant in node.descendants() {
        if let Node::Text(t) = descendant.value() {
            text.push_str(&t.text);
        }
    }
    text.trim().to_string()
}

fn collapse_text<'a>(iter: impl Iterator<Item = &'a str>) -> String {
    let mut joined = String::new();
    for part in iter {
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(part);
    }
    joined.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_and_emphasis() {
        let (blocks, heading) = blocks_from_html(
            "<html><body><h1>Title</h1><p>Hello <em>wide</em> world.</p></body></html>",
        );
        assert_eq!(heading.as_deref(), Some("Title"));
        assert!(matches!(blocks[0].kind, BlockKind::Heading(1)));
        assert_eq!(blocks[1].text(), "Hello wide world.");
        assert!(blocks[1].inlines[1].style.italic);
    }

    #[test]
    fn entities_and_lists() {
        let (blocks, _) = blocks_from_html(
            "<body><ul><li>One &amp; two</li><li>Three</li></ul><blockquote><p>Quoted</p></blockquote></body>",
        );
        assert_eq!(blocks[0].text(), "One & two");
        assert!(matches!(blocks[2].kind, BlockKind::Quote));
    }

    #[test]
    fn images_split_paragraphs_and_keep_order() {
        let mut resolve = |src: &str| (src == "pic.png").then(|| "pic.png".to_string());
        let (blocks, _) = blocks_from_html_with_images(
            "<body><h1>Title</h1><p>Before <img src=\"pic.png\"/> after</p>\
             <p><img src=\"remote.png\"/></p><img src=\"pic.png\"/></body>",
            &mut resolve,
        );
        assert!(matches!(blocks[0].kind, BlockKind::Heading(1)));
        assert_eq!(blocks[1].text(), "Before");
        assert!(matches!(&blocks[2].kind, BlockKind::Image(key) if key == "pic.png"));
        assert_eq!(blocks[3].text(), "after");
        assert!(matches!(&blocks[4].kind, BlockKind::Image(key) if key == "pic.png"));
        assert_eq!(blocks.len(), 5);
    }

    #[test]
    fn svg_image_href_is_resolved() {
        let mut resolve = |src: &str| (src == "art.svg").then(|| "art.svg".to_string());
        let (blocks, _) = blocks_from_html_with_images(
            "<body><svg><image xlink:href=\"art.svg\"/></svg></body>",
            &mut resolve,
        );
        assert!(matches!(&blocks[0].kind, BlockKind::Image(key) if key == "art.svg"));
    }

    #[test]
    fn list_marker_is_emitted_once_around_images() {
        let mut resolve = |_src: &str| Some("pic.png".to_string());
        let (blocks, _) = blocks_from_html_with_images(
            "<body><ul><li>One <img src=\"pic.png\"/> two</li></ul></body>",
            &mut resolve,
        );
        assert!(matches!(&blocks[0].kind, BlockKind::ListItem(Some(marker)) if marker == "•"));
        assert!(matches!(blocks[1].kind, BlockKind::Image(_)));
        assert_eq!(blocks[2].text(), "two");
        assert!(matches!(blocks[2].kind, BlockKind::ListItem(None)));
    }
}
