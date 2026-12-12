use std::path::Path;

use anyhow::Result;
use ego_tree::NodeRef;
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
    let document = Html::parse_document(html);
    let body_selector = Selector::parse("body").expect("valid selector");
    let body = document
        .select(&body_selector)
        .next()
        .unwrap_or_else(|| document.root_element());

    let mut blocks = Vec::new();
    walk_blocks(*body, &mut blocks, false);

    let heading_selector = Selector::parse("h1").expect("valid selector");
    let heading = document
        .select(&heading_selector)
        .next()
        .map(|element| collapse_text(element.text()));

    (blocks, heading)
}

fn walk_blocks(node: NodeRef<Node>, out: &mut Vec<Block>, quoted: bool) {
    for child in node.children() {
        match child.value() {
            Node::Element(element) => {
                let name = element.name();
                match name {
                    "script" | "style" | "head" | "template" | "noscript" => {}
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        let level = name[1..].parse::<u8>().unwrap_or(1);
                        let inlines = inline_children(child, InlineStyle::default());
                        push_block(out, BlockKind::Heading(level), inlines);
                    }
                    "p" => {
                        let inlines = inline_children(child, InlineStyle::default());
                        let kind = if quoted {
                            BlockKind::Quote
                        } else {
                            BlockKind::Paragraph
                        };
                        push_block(out, kind, inlines);
                    }
                    "blockquote" => walk_blocks(child, out, true),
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
                                let inlines = inline_children(item, InlineStyle::default());
                                push_block(out, BlockKind::ListItem(Some(marker)), inlines);
                            }
                        }
                    }
                    "table" => {
                        for row in child
                            .descendants()
                            .filter_map(|node| node.value().as_element().map(|e| (node, e)))
                            .filter(|(_, e)| e.name() == "tr")
                        {
                            let cells: Vec<String> =
                                row.0
                                    .children()
                                    .filter_map(|cell| {
                                        let element = cell.value().as_element()?;
                                        if element.name() == "td" || element.name() == "th" {
                                            Some(collapse_text(cell.descendants().filter_map(
                                                |n| n.value().as_text().map(|t| &*t.text),
                                            )))
                                        } else {
                                            None
                                        }
                                    })
                                    .filter(|cell| !cell.is_empty())
                                    .collect();
                            if !cells.is_empty() {
                                out.push(Block::paragraph(cells.join(" · ")));
                            }
                        }
                    }
                    "div" | "section" | "article" | "header" | "footer" | "main" | "aside"
                    | "figure" | "figcaption" | "body" | "html" | "nav" => {
                        walk_blocks(child, out, quoted);
                    }
                    "br" => {}
                    _ => {
                        if has_block_descendant(child) {
                            walk_blocks(child, out, quoted);
                        } else {
                            let inlines = inline_children(child, InlineStyle::default());
                            let kind = if quoted {
                                BlockKind::Quote
                            } else {
                                BlockKind::Paragraph
                            };
                            push_block(out, kind, inlines);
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

fn push_block(out: &mut Vec<Block>, kind: BlockKind, inlines: Vec<Inline>) {
    let inlines = clean_inlines(inlines);
    if inlines.is_empty() {
        return;
    }
    out.push(Block { kind, inlines });
}

fn inline_children(node: NodeRef<Node>, base: InlineStyle) -> Vec<Inline> {
    let mut out = Vec::new();
    for child in node.children() {
        match child.value() {
            Node::Text(text) => append_text(&mut out, &text.text, base.clone()),
            Node::Element(element) => {
                let name = element.name();
                let mut style = base.clone();
                match name {
                    "script" | "style" | "template" => continue,
                    "br" => {
                        out.push(Inline {
                            text: "\n".to_string(),
                            style: style.clone(),
                        });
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
                let mut children = inline_children(child, style);
                out.append(&mut children);
            }
            _ => {}
        }
    }
    out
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
}
