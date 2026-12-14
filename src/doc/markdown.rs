use std::path::Path;

use anyhow::Result;

use crate::doc::decode_text;
use crate::model::{Block, BlockKind, Chapter, Document, Format, Inline, InlineStyle};

pub fn parse(bytes: &[u8], path: &Path) -> Result<Document> {
    let text = decode_text(bytes);
    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .to_string();

    let mut blocks: Vec<Block> = Vec::new();
    let mut paragraph = String::new();
    let mut quote = String::new();
    let mut in_code = false;
    let mut code = String::new();
    let mut title = String::new();

    let flush_paragraph = |blocks: &mut Vec<Block>, paragraph: &mut String| {
        let text = paragraph.trim().to_string();
        paragraph.clear();
        if !text.is_empty() {
            blocks.push(Block {
                kind: BlockKind::Paragraph,
                inlines: parse_inlines(&text),
            });
        }
    };
    let flush_quote = |blocks: &mut Vec<Block>, quote: &mut String| {
        let text = quote.trim().to_string();
        quote.clear();
        if !text.is_empty() {
            blocks.push(Block {
                kind: BlockKind::Quote,
                inlines: parse_inlines(&text),
            });
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        let trimmed = line.trim();
        if in_code {
            if trimmed.starts_with("```") {
                in_code = false;
                blocks.push(Block {
                    kind: BlockKind::Preformatted,
                    inlines: vec![Inline::new(std::mem::take(&mut code))],
                });
            } else {
                if !code.is_empty() {
                    code.push('\n');
                }
                code.push_str(line);
            }
            continue;
        }
        if trimmed.starts_with("```") {
            flush_paragraph(&mut blocks, &mut paragraph);
            flush_quote(&mut blocks, &mut quote);
            in_code = true;
            continue;
        }
        if trimmed.is_empty() {
            flush_paragraph(&mut blocks, &mut paragraph);
            flush_quote(&mut blocks, &mut quote);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            let level = trimmed.chars().take_while(|c| *c == '#').count() as u8;
            let heading = rest.trim_start_matches('#').trim();
            if !heading.is_empty() {
                flush_paragraph(&mut blocks, &mut paragraph);
                flush_quote(&mut blocks, &mut quote);
                if title.is_empty() {
                    title = heading.to_string();
                }
                blocks.push(Block {
                    kind: BlockKind::Heading(level.clamp(1, 6)),
                    inlines: parse_inlines(heading),
                });
                continue;
            }
        }
        if trimmed.starts_with('>') {
            flush_paragraph(&mut blocks, &mut paragraph);
            let content = trimmed.trim_start_matches('>').trim_start();
            if !quote.is_empty() {
                quote.push(' ');
            }
            quote.push_str(content);
            continue;
        }
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            flush_paragraph(&mut blocks, &mut paragraph);
            flush_quote(&mut blocks, &mut quote);
            blocks.push(Block {
                kind: BlockKind::Rule,
                inlines: Vec::new(),
            });
            continue;
        }
        if let Some((marker, content)) = list_item(trimmed) {
            flush_paragraph(&mut blocks, &mut paragraph);
            flush_quote(&mut blocks, &mut quote);
            blocks.push(Block {
                kind: BlockKind::ListItem(Some(marker)),
                inlines: parse_inlines(content),
            });
            continue;
        }
        if !paragraph.is_empty() {
            paragraph.push(' ');
        }
        paragraph.push_str(trimmed);
    }
    flush_paragraph(&mut blocks, &mut paragraph);
    flush_quote(&mut blocks, &mut quote);
    if in_code && !code.is_empty() {
        blocks.push(Block {
            kind: BlockKind::Preformatted,
            inlines: vec![Inline::new(code)],
        });
    }

    if blocks.is_empty() {
        blocks.push(Block::paragraph("This file appears to be empty."));
    }

    let chapter_title = if title.is_empty() {
        fallback_title.clone()
    } else {
        title.clone()
    };

    Ok(Document {
        format: Format::Markdown,
        title: if title.is_empty() {
            fallback_title
        } else {
            title
        },
        author: String::new(),
        language: String::new(),
        chapters: vec![Chapter {
            title: chapter_title,
            blocks,
        }],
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

fn list_item(line: &str) -> Option<(String, &str)> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return Some(("•".to_string(), rest.trim()));
        }
    }
    let digits: String = line.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() {
        let rest = &line[digits.len()..];
        if let Some(content) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some((format!("{digits}."), content.trim()));
        }
    }
    None
}

pub fn parse_inlines(text: &str) -> Vec<Inline> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<Inline> = Vec::new();
    let mut buffer = String::new();
    let mut style = InlineStyle::default();
    let mut i = 0usize;

    let flush = |out: &mut Vec<Inline>, buffer: &mut String, style: &InlineStyle| {
        if !buffer.is_empty() {
            out.push(Inline {
                text: std::mem::take(buffer),
                style: style.clone(),
            });
        }
    };

    while i < chars.len() {
        match chars[i] {
            '*' if i + 1 < chars.len() && chars[i + 1] == '*' => {
                flush(&mut out, &mut buffer, &style);
                style.bold = !style.bold;
                i += 2;
            }
            '*' | '_' => {
                if style.italic || (i + 1 < chars.len() && chars[i + 1..].contains(&chars[i])) {
                    flush(&mut out, &mut buffer, &style);
                    style.italic = !style.italic;
                } else {
                    buffer.push(chars[i]);
                }
                i += 1;
            }
            '`' => {
                if style.code || (i + 1 < chars.len() && chars[i + 1..].contains(&'`')) {
                    flush(&mut out, &mut buffer, &style);
                    style.code = !style.code;
                } else {
                    buffer.push('`');
                }
                i += 1;
            }
            '[' => {
                // [label](target)
                if let Some(close) = text_close(&chars, i, ']')
                    && close + 1 < chars.len()
                    && chars[close + 1] == '('
                    && let Some(end) = text_close(&chars, close + 1, ')')
                {
                    flush(&mut out, &mut buffer, &style);
                    let label: String = chars[i + 1..close].iter().collect();
                    let target: String = chars[close + 2..end].iter().collect();
                    let mut link_style = style.clone();
                    link_style.link = Some(target);
                    if !label.is_empty() {
                        out.push(Inline {
                            text: label,
                            style: link_style,
                        });
                    }
                    i = end + 1;
                    continue;
                }
                buffer.push('[');
                i += 1;
            }
            ch => {
                buffer.push(ch);
                i += 1;
            }
        }
    }
    flush(&mut out, &mut buffer, &style);
    if out.is_empty() {
        out.push(Inline::new(text));
    }
    out
}

fn text_close(chars: &[char], from: usize, close: char) -> Option<usize> {
    chars
        .iter()
        .enumerate()
        .skip(from + 1)
        .find(|(_, c)| **c == close)
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles() {
        let inlines = parse_inlines("plain **bold** and *italic* with `code`");
        assert!(inlines.iter().any(|i| i.style.bold && i.text == "bold"));
        assert!(inlines.iter().any(|i| i.style.italic && i.text == "italic"));
        assert!(inlines.iter().any(|i| i.style.code && i.text == "code"));
    }

    #[test]
    fn headings_and_lists() {
        let doc = parse(b"# Title\n\nHello\n\n- one\n- two\n", Path::new("notes.md")).unwrap();
        assert_eq!(doc.title, "Title");
        assert!(matches!(
            doc.chapters[0].blocks[0].kind,
            BlockKind::Heading(1)
        ));
        assert!(matches!(
            doc.chapters[0].blocks[2].kind,
            BlockKind::ListItem(Some(_))
        ));
    }
}
