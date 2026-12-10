//! PDF text extraction.
//!
//! Parsing and layout happen in `pdf-extract`; the recovered text is then fed
//! through the same paragraph/chapter heuristics as plain text files. PDFs that
//! contain only scanned images have no text layer and are reported as such.

use std::path::Path;

use anyhow::{Result, bail};

use crate::doc::txt;
use crate::model::{Document, Format};

pub fn parse(bytes: &[u8], path: &Path) -> Result<Document> {
    let raw = pdf_extract::extract_text_from_mem(bytes)
        .map_err(|error| anyhow::anyhow!("Could not read this PDF: {error}"))?;

    // Form feeds separate pages; turn them into paragraph breaks.
    let mut text = raw.replace("\r\n", "\n").replace('\u{c}', "\n\n");
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }

    if text.trim().is_empty() {
        bail!("This PDF has no extractable text (scanned pages are not supported yet)");
    }

    let mut doc = txt::parse(text.as_bytes(), path)?;
    doc.format = Format::Pdf;
    doc.source_path = path.to_path_buf();
    doc.source_size = bytes.len() as u64;

    if let Some(title) = pdf_title(bytes)
        && doc.title.trim().is_empty()
    {
        doc.title = title;
    }

    Ok(doc)
}

/// Pull `/Title (...)` out of the document information dictionary when it is
/// stored as plain text. Encrypted or UTF-16 titles are ignored.
fn pdf_title(bytes: &[u8]) -> Option<String> {
    let haystack = String::from_utf8_lossy(bytes);
    let start = haystack.find("/Title")?;
    let rest = &haystack[start + "/Title".len()..];
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('(')?;
    let mut out = String::new();
    let mut depth = 1usize;
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push(match ch {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            });
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '(' => {
                depth += 1;
                out.push(ch);
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    let title = out.split_whitespace().collect::<Vec<_>>().join(" ");
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_plain_title() {
        let bytes = b"%PDF-1.7\n1 0 obj << /Title (The Deep Blue) /Author (A. Writer) >>";
        assert_eq!(pdf_title(bytes).as_deref(), Some("The Deep Blue"));
    }
}
