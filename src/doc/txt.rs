use std::path::Path;

use anyhow::Result;

use crate::doc::decode_text;
use crate::model::{Block, Chapter, Document, Format};

const MAX_CHAPTER_CHARS: usize = 24_000;

pub fn parse(bytes: &[u8], path: &Path) -> Result<Document> {
    let text = decode_text(bytes);
    let fallback_title = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Untitled")
        .to_string();

    let mut chapters: Vec<Chapter> = Vec::new();
    let mut current = Chapter::default();
    let mut paragraph = String::new();
    let mut explicit_headings = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush_paragraph(&mut chapters, &mut current, &mut paragraph);
            continue;
        }
        if let Some(heading) = heading_text(line) {
            flush_paragraph(&mut chapters, &mut current, &mut paragraph);
            explicit_headings = true;
            if !current.blocks.is_empty() || !current.title.is_empty() {
                chapters.push(std::mem::take(&mut current));
            }
            current.title = heading.to_string();
            continue;
        }
        if !paragraph.is_empty() {
            paragraph.push(' ');
        }
        paragraph.push_str(line);
    }
    flush_paragraph(&mut chapters, &mut current, &mut paragraph);
    if !current.blocks.is_empty() || !current.title.is_empty() {
        chapters.push(current);
    }

    if chapters.is_empty() {
        chapters.push(Chapter {
            title: fallback_title.clone(),
            blocks: vec![Block::paragraph("This file appears to be empty.")],
        });
    }

    if !explicit_headings {
        for chapter in &mut chapters {
            if chapter.title.is_empty() {
                chapter.title = fallback_title.clone();
            }
        }
    } else {
        for (index, chapter) in chapters.iter_mut().enumerate() {
            if chapter.title.is_empty() {
                chapter.title = format!("Part {}", index + 1);
            }
        }
    }

    Ok(Document {
        format: Format::Txt,
        title: fallback_title,
        author: String::new(),
        language: String::new(),
        chapters,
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

fn flush_paragraph(chapters: &mut Vec<Chapter>, current: &mut Chapter, paragraph: &mut String) {
    let text = paragraph.trim().to_string();
    paragraph.clear();
    if text.is_empty() {
        return;
    }
    let used: usize = current
        .blocks
        .iter()
        .map(|b| b.text().chars().count())
        .sum();
    if used > MAX_CHAPTER_CHARS {
        chapters.push(std::mem::take(current));
        current.title = String::new();
    }
    current.blocks.push(Block::paragraph(text));
}

fn heading_text(line: &str) -> Option<&str> {
    if line.chars().count() > 100 {
        return None;
    }
    let lower = line.to_ascii_lowercase();
    let prefixes = [
        "chapter",
        "part ",
        "book ",
        "section",
        "prologue",
        "epilogue",
        "introduction",
        "preface",
        "afterword",
        "interlude",
        "appendix",
    ];
    if prefixes.iter().any(|p| lower.starts_with(p)) {
        return Some(line);
    }
    let letters: Vec<char> = line.chars().filter(|c| c.is_alphabetic()).collect();
    let words = line.split_whitespace().count();
    if letters.len() >= 3
        && words <= 12
        && letters.iter().all(|c| c.is_uppercase())
        && !line.ends_with('.')
    {
        return Some(line);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_chapters() {
        let doc = parse(
            b"Chapter 1\n\nHello world.\n\nCHAPTER 2\n\nSecond part.",
            Path::new("book.txt"),
        )
        .unwrap();
        assert_eq!(doc.chapters.len(), 2);
        assert_eq!(doc.chapters[0].title, "Chapter 1");
        assert_eq!(doc.chapters[0].blocks[0].text(), "Hello world.");
        assert_eq!(doc.chapters[1].title, "CHAPTER 2");
    }

    #[test]
    fn joins_wrapped_lines() {
        let doc = parse(b"one\ntwo\n\nthree", Path::new("a.txt")).unwrap();
        assert_eq!(doc.chapters[0].blocks[0].text(), "one two");
    }
}
