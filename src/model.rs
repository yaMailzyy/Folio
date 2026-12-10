//! Core document model shared by every parser and by the reader.

use std::ops::Range;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Estimated number of characters on a page. Used for library-wide page numbers
/// before a chapter has been laid out on screen.
pub const CHARS_PER_PAGE_ESTIMATE: f64 = 1_700.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    Epub,
    Pdf,
    Fb2,
    #[default]
    Txt,
    Html,
    Markdown,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Epub => "EPUB",
            Self::Pdf => "PDF",
            Self::Fb2 => "FB2",
            Self::Txt => "TXT",
            Self::Html => "HTML",
            Self::Markdown => "Markdown",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "epub" => Some(Self::Epub),
            "pdf" => Some(Self::Pdf),
            "fb2" => Some(Self::Fb2),
            "txt" | "text" => Some(Self::Txt),
            "html" | "htm" | "xhtml" => Some(Self::Html),
            "md" | "markdown" => Some(Self::Markdown),
            _ => None,
        }
    }

    pub fn from_bytes(bytes: &[u8], extension: Option<&str>) -> Self {
        if bytes.starts_with(b"%PDF") {
            return Self::Pdf;
        }
        if bytes.starts_with(b"PK\x03\x04") {
            return Self::Epub;
        }
        if let Some(ext) = extension
            && let Some(format) = Self::from_extension(ext)
        {
            return format;
        }
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
        if head.contains("<FictionBook") {
            Self::Fb2
        } else if head.contains("<html") || head.contains("<!DOCTYPE html") {
            Self::Html
        } else {
            Self::Txt
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Inline {
    pub text: String,
    pub style: InlineStyle,
}

impl Inline {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: InlineStyle::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BlockKind {
    Paragraph,
    Heading(u8),
    Quote,
    ListItem(Option<String>),
    Preformatted,
    Rule,
    Image(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub kind: BlockKind,
    pub inlines: Vec<Inline>,
}

impl Block {
    pub fn paragraph(text: impl Into<String>) -> Self {
        Self {
            kind: BlockKind::Paragraph,
            inlines: vec![Inline::new(text)],
        }
    }

    pub fn heading(level: u8, text: impl Into<String>) -> Self {
        Self {
            kind: BlockKind::Heading(level.clamp(1, 6)),
            inlines: vec![Inline::new(text)],
        }
    }

    pub fn text(&self) -> String {
        let mut out = String::new();
        for inline in &self.inlines {
            out.push_str(&inline.text);
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        match self.kind {
            BlockKind::Rule => false,
            _ => self.inlines.iter().all(|i| i.text.trim().is_empty()),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Document {
    pub format: Format,
    pub title: String,
    pub author: String,
    pub language: String,
    pub chapters: Vec<Chapter>,
    /// Normalized PNG cover bytes, if the source had one.
    pub cover: Option<Vec<u8>>,
    pub source_path: PathBuf,
    pub source_size: u64,
    pub source_mtime: i64,
    pub cache_key: String,
}

impl Document {
    pub fn total_chars(&self) -> usize {
        self.chapters
            .iter()
            .map(|c| chapter_char_count(c, "\n"))
            .sum()
    }

    pub fn chapter_char_count(&self, chapter: usize) -> usize {
        self.chapters
            .get(chapter)
            .map(|c| chapter_char_count(c, "\n"))
            .unwrap_or(0)
    }

    /// Character offset of a chapter, relative to the whole book.
    pub fn chapter_start_chars(&self, chapter: usize) -> usize {
        self.chapters
            .iter()
            .take(chapter)
            .map(|c| chapter_char_count(c, "\n"))
            .sum()
    }

    /// Global progress as a value in `0.0..=1.0`.
    pub fn progress(&self, locator: Locator) -> f32 {
        if self.chapters.is_empty() {
            return 0.0;
        }
        let chapter = locator.chapter.min(self.chapters.len() - 1);
        let total = self.total_chars().max(1) as f64;
        let within = self.chapter_char_count(chapter).max(1) as f64;
        let block_count = self.chapters[chapter].blocks.len().max(1);
        let chapter_fraction = (locator.block as f64 / block_count as f64).clamp(0.0, 1.0);
        let chars = self.chapter_start_chars(chapter) as f64 + within * chapter_fraction;
        (chars / total).clamp(0.0, 1.0) as f32
    }

    /// Convert a locator into a whole-book page estimate (1-based).
    pub fn estimated_page(&self, locator: Locator) -> i64 {
        let start = self.chapter_start_chars(locator.chapter) as f64;
        let block_chars = self
            .chapters
            .get(locator.chapter)
            .and_then(|c| c.blocks.get(locator.block))
            .map(|b| b.text().chars().count())
            .unwrap_or(0) as f64;
        let offset = block_chars.min(locator.offset as f64);
        let page = (start + offset) / CHARS_PER_PAGE_ESTIMATE;
        page.floor() as i64 + 1
    }

    pub fn estimated_pages(&self) -> i64 {
        (self.total_chars() as f64 / CHARS_PER_PAGE_ESTIMATE)
            .ceil()
            .max(1.0) as i64
    }

    pub fn find_chapter_by_offset(&self, chars: usize) -> Locator {
        let mut remaining = chars;
        for (ci, chapter) in self.chapters.iter().enumerate() {
            let length = chapter_char_count(chapter, "\n");
            if remaining < length || ci + 1 == self.chapters.len() {
                let mut block_offset = remaining;
                for (bi, block) in chapter.blocks.iter().enumerate() {
                    let block_len = block.text().chars().count();
                    if block_offset <= block_len || bi + 1 == chapter.blocks.len() {
                        return Locator {
                            chapter: ci,
                            block: bi,
                            offset: block_offset.min(block_len),
                        };
                    }
                    block_offset = block_offset.saturating_sub(block_len + 1);
                }
                return Locator {
                    chapter: ci,
                    block: 0,
                    offset: 0,
                };
            }
            remaining = remaining.saturating_sub(length);
        }
        Locator::default()
    }

    pub fn chapter_plain_text(&self, chapter: usize) -> String {
        self.chapters
            .get(chapter)
            .map(|c| {
                let mut text = String::new();
                for block in &c.blocks {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&block.text());
                }
                text
            })
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Locator {
    pub chapter: usize,
    pub block: usize,
    pub offset: usize,
}

impl Locator {
    pub fn new(chapter: usize, block: usize, offset: usize) -> Self {
        Self {
            chapter,
            block,
            offset,
        }
    }

    pub fn clamp(&mut self, document: &Document) {
        if document.chapters.is_empty() {
            *self = Self::default();
            return;
        }
        self.chapter = self.chapter.min(document.chapters.len() - 1);
        let blocks = document.chapters[self.chapter].blocks.len();
        if blocks == 0 {
            self.block = 0;
            self.offset = 0;
            return;
        }
        self.block = self.block.min(blocks - 1);
        let len = document.chapters[self.chapter].blocks[self.block]
            .text()
            .chars()
            .count();
        self.offset = self.offset.min(len);
    }
}

/// Count characters in a chapter, treating blocks as separated by `separator`.
pub fn chapter_char_count(chapter: &Chapter, separator: &str) -> usize {
    let sep = separator.chars().count();
    let mut count = 0usize;
    for (i, block) in chapter.blocks.iter().enumerate() {
        if i > 0 {
            count += sep;
        }
        count += block.text().chars().count();
    }
    count
}

/// Build the text used for layout, along with the character range of every block.
pub fn chapter_layout_text(chapter: &Chapter, separator: &str) -> (String, Vec<Range<usize>>) {
    let mut text = String::new();
    let mut ranges = Vec::with_capacity(chapter.blocks.len());
    let mut chars = 0usize;
    for (i, block) in chapter.blocks.iter().enumerate() {
        if i > 0 {
            text.push_str(separator);
            chars += separator.chars().count();
        }
        let start = chars;
        for inline in &block.inlines {
            text.push_str(&inline.text);
            chars += inline.text.chars().count();
        }
        ranges.push(start..chars);
    }
    (text, ranges)
}

/// 1-based page number for a character offset inside a chapter.
pub fn page_in_chapter_for_char(chapter: &Chapter, chars: usize, per_page: usize) -> usize {
    let total = chapter_char_count(chapter, "\n").max(1);
    let per_page = per_page.max(1);
    ((chars.min(total) / per_page) + 1).min(total.div_ceil(per_page).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locator_roundtrip() {
        let doc = Document {
            chapters: vec![Chapter {
                title: "One".into(),
                blocks: vec![Block::paragraph("hello"), Block::paragraph("world")],
            }],
            ..Default::default()
        };
        let locator = Locator::new(0, 1, 2);
        assert_eq!(doc.estimated_page(locator), 1);
        assert!(doc.progress(locator) > 0.0);
    }

    #[test]
    fn layout_ranges() {
        let chapter = Chapter {
            title: String::new(),
            blocks: vec![Block::paragraph("abc"), Block::paragraph("de")],
        };
        let (text, ranges) = chapter_layout_text(&chapter, "\n\n");
        assert_eq!(text, "abc\n\nde");
        assert_eq!(ranges, vec![0..3, 5..7]);
    }
}
