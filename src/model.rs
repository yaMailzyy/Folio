//! Core document model shared by every parser and by the reader.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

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
        let capacity: usize = self.inlines.iter().map(|inline| inline.text.len()).sum();
        let mut out = String::with_capacity(capacity);
        for inline in &self.inlines {
            out.push_str(&inline.text);
        }
        out
    }

    /// Number of characters without materializing the concatenated text.
    /// An image occupies a single layout slot even though it has no text.
    pub fn char_count(&self) -> usize {
        if matches!(self.kind, BlockKind::Image(_)) {
            return 1;
        }
        self.inlines
            .iter()
            .map(|inline| inline.text.chars().count())
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        match self.kind {
            BlockKind::Rule | BlockKind::Image(_) => false,
            _ => self.inlines.iter().all(|i| i.text.trim().is_empty()),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    pub blocks: Vec<Block>,
}

/// Page geometry for a PDF document. PDFs are shown as rendered pages rather
/// than reflowed text, so each chapter maps to one page and the page count is
/// authoritative for progress and navigation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PdfInfo {
    pub page_count: usize,
    /// Rotated page dimensions in PDF points, one per page.
    pub page_sizes: Vec<(f32, f32)>,
}

impl PdfInfo {
    pub fn page_size(&self, page: usize) -> (f32, f32) {
        self.page_sizes
            .get(page)
            .copied()
            .filter(|&(w, h)| w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
            .unwrap_or((595.0, 842.0))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Document {
    pub format: Format,
    pub title: String,
    pub author: String,
    pub language: String,
    pub chapters: Vec<Chapter>,
    /// Present when this document is a PDF rendered page by page.
    #[serde(default)]
    pub pdf: Option<PdfInfo>,
    /// Normalized PNG cover bytes, if the source had one.
    pub cover: Option<Arc<[u8]>>,
    /// Inline illustrations keyed by the id/href used in the source document.
    /// Bytes are reference-counted so a background decode can read them
    /// without copying the whole image.
    #[serde(default)]
    pub images: HashMap<String, Arc<[u8]>>,
    /// Footnote and endnote texts keyed by their anchor id. The reader shows
    /// these in a tooltip when the pointer rests on a reference such as `[1]`.
    #[serde(default)]
    pub notes: HashMap<String, String>,
    pub source_path: PathBuf,
    pub source_size: u64,
    pub source_mtime: i64,
    pub cache_key: String,
    /// Lazily built character counts for hot progress/page calculations.
    /// Parsers and callers should finish mutating `chapters` before using the
    /// document; call `invalidate_char_count_cache` after intentional edits.
    #[serde(skip)]
    #[doc(hidden)]
    pub char_count_cache: OnceLock<DocumentCharIndex>,
}

#[derive(Clone, Debug, Default)]
pub struct DocumentCharIndex {
    chapter_counts: Vec<usize>,
    chapter_starts: Vec<usize>,
    block_counts: Vec<Vec<usize>>,
    total_chars: usize,
}

impl Document {
    pub fn is_pdf(&self) -> bool {
        self.pdf.is_some()
    }

    fn char_index(&self) -> &DocumentCharIndex {
        self.char_count_cache.get_or_init(|| {
            let mut index = DocumentCharIndex {
                chapter_counts: Vec::with_capacity(self.chapters.len()),
                chapter_starts: Vec::with_capacity(self.chapters.len()),
                block_counts: Vec::with_capacity(self.chapters.len()),
                total_chars: 0,
            };
            for chapter in &self.chapters {
                index.chapter_starts.push(index.total_chars);
                let blocks: Vec<usize> = chapter.blocks.iter().map(Block::char_count).collect();
                let count = blocks.iter().sum::<usize>() + blocks.len().saturating_sub(1);
                index.chapter_counts.push(count);
                index.block_counts.push(blocks);
                index.total_chars += count;
            }
            index
        })
    }

    /// Drop cached lengths after mutating chapters or block text.
    pub fn invalidate_char_count_cache(&mut self) {
        let _ = self.char_count_cache.take();
    }

    pub fn total_chars(&self) -> usize {
        self.char_index().total_chars
    }

    pub fn chapter_char_count(&self, chapter: usize) -> usize {
        self.char_index()
            .chapter_counts
            .get(chapter)
            .copied()
            .unwrap_or(0)
    }

    /// Character offset of a chapter, relative to the whole book.
    pub fn chapter_start_chars(&self, chapter: usize) -> usize {
        self.char_index()
            .chapter_starts
            .get(chapter)
            .copied()
            .unwrap_or_else(|| self.total_chars())
    }

    /// Character offset of a locator relative to the start of the whole book.
    ///
    /// The offset follows the same layout used by the reader: blocks are joined
    /// with a single newline, so every block contributes its own characters plus
    /// one separator (except the first block of a chapter).
    pub fn locator_char_offset(&self, locator: Locator) -> usize {
        if self.chapters.is_empty() {
            return 0;
        }
        let index = self.char_index();
        let chapter_index = locator.chapter.min(self.chapters.len() - 1);
        let mut chars = index.chapter_starts[chapter_index];
        let chapter = &self.chapters[chapter_index];
        if chapter.blocks.is_empty() {
            return chars;
        }
        let block_index = locator.block.min(chapter.blocks.len() - 1);
        let lengths = &index.block_counts[chapter_index];
        for length in lengths.iter().take(block_index) {
            chars += length + 1;
        }
        chars + locator.offset.min(lengths[block_index])
    }

    /// Global progress as a value in `0.0..=1.0`. PDFs advance by page.
    pub fn progress(&self, locator: Locator) -> f32 {
        if let Some(pdf) = &self.pdf {
            let pages = pdf.page_count.max(1);
            let page = locator.chapter.min(pages - 1);
            return ((page + 1) as f32 / pages as f32).clamp(0.0, 1.0);
        }
        if self.chapters.is_empty() {
            return 0.0;
        }
        let total = self.total_chars().max(1) as f64;
        (self.locator_char_offset(locator) as f64 / total).clamp(0.0, 1.0) as f32
    }

    /// Convert a locator into a whole-book page estimate (1-based). Text books
    /// break pages at chapter boundaries, so every chapter contributes at least
    /// one page; this matches how the paged reader lays chapters out.
    pub fn estimated_page(&self, locator: Locator) -> i64 {
        if let Some(pdf) = &self.pdf {
            let pages = pdf.page_count.max(1);
            return locator.chapter.min(pages - 1) as i64 + 1;
        }
        if self.chapters.is_empty() {
            return 1;
        }
        let index = self.char_index();
        let chapter = locator.chapter.min(self.chapters.len() - 1);
        let pages_before: i64 = index
            .chapter_counts
            .iter()
            .take(chapter)
            .map(|&chars| Self::chapter_pages(chars))
            .sum();
        let chapter_start: usize = index.chapter_counts.iter().take(chapter).sum();
        let within = self
            .locator_char_offset(locator)
            .saturating_sub(chapter_start) as f64;
        let offset = (within / CHARS_PER_PAGE_ESTIMATE).floor() as i64;
        let last_offset = Self::chapter_pages(index.chapter_counts[chapter]) - 1;
        pages_before + offset.min(last_offset) + 1
    }

    pub fn estimated_pages(&self) -> i64 {
        if let Some(pdf) = &self.pdf {
            return pdf.page_count.max(1) as i64;
        }
        let index = self.char_index();
        let pages: i64 = index
            .chapter_counts
            .iter()
            .map(|&chars| Self::chapter_pages(chars))
            .sum();
        pages.max(1)
    }

    /// Pages a chapter occupies in the estimate. A short chapter still starts
    /// its own page in the paged reader, so it never counts as zero.
    fn chapter_pages(chars: usize) -> i64 {
        ((chars as f64 / CHARS_PER_PAGE_ESTIMATE).ceil() as i64).max(1)
    }

    pub fn find_chapter_by_offset(&self, chars: usize) -> Locator {
        let index = self.char_index();
        let mut remaining = chars;
        for (ci, _chapter) in self.chapters.iter().enumerate() {
            let length = index.chapter_counts[ci];
            if remaining < length || ci + 1 == self.chapters.len() {
                let mut block_offset = remaining;
                for (bi, &block_len) in index.block_counts[ci].iter().enumerate() {
                    if block_offset <= block_len || bi + 1 == index.block_counts[ci].len() {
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
        let len = document.chapters[self.chapter].blocks[self.block].char_count();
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
        count += block.char_count();
    }
    count
}

/// Character range of every block in the layout text, without building that
/// text. The reader only needs the ranges for image placement and locators.
pub fn chapter_block_ranges(chapter: &Chapter, separator: &str) -> Vec<Range<usize>> {
    let sep = separator.chars().count();
    let mut ranges = Vec::with_capacity(chapter.blocks.len());
    let mut chars = 0usize;
    for (i, block) in chapter.blocks.iter().enumerate() {
        if i > 0 {
            chars += sep;
        }
        let start = chars;
        chars += block.char_count();
        ranges.push(start..chars);
    }
    ranges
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
        if matches!(block.kind, BlockKind::Image(_)) {
            // Images occupy one transparent placeholder char in the galley.
            text.push('\u{00A0}');
            chars += 1;
        } else {
            for inline in &block.inlines {
                text.push_str(&inline.text);
                chars += inline.text.chars().count();
            }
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
    fn progress_counts_real_block_lengths() {
        let doc = Document {
            chapters: vec![
                Chapter {
                    title: "One".into(),
                    blocks: vec![Block::paragraph("aaaa"), Block::paragraph("bbbbbbbb")],
                },
                Chapter {
                    title: "Two".into(),
                    blocks: vec![Block::paragraph("cccc"), Block::paragraph("dddddd")],
                },
            ],
            ..Default::default()
        };
        // Chapter 0 layout: "aaaa\nbbbbbbbb" (4 + 1 + 8 = 13 chars).
        // Chapter 1 starts at 13: "cccc\ndddddd" (4 + 1 + 6 = 11 chars).
        assert_eq!(doc.total_chars(), 24);
        assert_eq!(doc.locator_char_offset(Locator::new(0, 0, 0)), 0);
        assert_eq!(doc.locator_char_offset(Locator::new(0, 1, 0)), 5);
        assert_eq!(doc.locator_char_offset(Locator::new(0, 1, 4)), 9);
        assert_eq!(doc.locator_char_offset(Locator::new(1, 0, 0)), 13);
        assert_eq!(doc.locator_char_offset(Locator::new(1, 1, 2)), 20);

        let early = doc.progress(Locator::new(0, 0, 0));
        let middle = doc.progress(Locator::new(0, 1, 4));
        let late = doc.progress(Locator::new(1, 1, 6));
        assert!((early - 0.0).abs() < f32::EPSILON);
        assert!((middle - 9.0 / 24.0).abs() < 1e-6);
        assert!((late - 1.0).abs() < 1e-6);
    }

    #[test]
    fn estimated_page_uses_offsets_and_previous_blocks() {
        let blocks: Vec<Block> = (0..4)
            .map(|_| Block::paragraph("x".repeat(1_000)))
            .collect();
        let doc = Document {
            chapters: vec![
                Chapter {
                    title: "One".into(),
                    blocks: blocks.clone(),
                },
                Chapter {
                    title: "Two".into(),
                    blocks: blocks.clone(),
                },
            ],
            ..Default::default()
        };
        // First chapter has 4 * 1000 + 3 separators = 4003 chars -> 3 pages.
        assert_eq!(doc.chapter_char_count(0), 4_003);
        assert_eq!(doc.estimated_page(Locator::new(0, 0, 0)), 1);
        assert_eq!(doc.estimated_page(Locator::new(0, 0, 1_000)), 1);
        // The second block starts after 1000 chars and one separator.
        assert_eq!(doc.estimated_page(Locator::new(0, 1, 699)), 2);
        // Third block starts at 2002 chars -> page 2.
        assert_eq!(doc.estimated_page(Locator::new(0, 2, 0)), 2);
        // The second chapter begins on its own page, after the first three.
        assert_eq!(doc.estimated_page(Locator::new(1, 0, 0)), 4);
        assert_eq!(doc.estimated_page(Locator::new(1, 1, 699)), 5);
        assert_eq!(doc.estimated_page(Locator::new(1, 3, 0)), 5);
        assert_eq!(doc.estimated_pages(), 6);
    }

    #[test]
    fn short_chapters_still_get_their_own_page() {
        let doc = Document {
            chapters: (0..3)
                .map(|index| Chapter {
                    title: format!("Chapter {index}"),
                    blocks: vec![Block::paragraph("short text")],
                })
                .collect(),
            ..Default::default()
        };
        assert_eq!(doc.estimated_pages(), 3);
        assert_eq!(doc.estimated_page(Locator::new(0, 0, 0)), 1);
        assert_eq!(doc.estimated_page(Locator::new(1, 0, 0)), 2);
        assert_eq!(doc.estimated_page(Locator::new(2, 0, 5)), 3);
    }

    #[test]
    fn pdf_pages_drive_page_numbers_and_progress() {
        let doc = Document {
            format: Format::Pdf,
            chapters: (0..10).map(|_| Chapter::default()).collect(),
            pdf: Some(PdfInfo {
                page_count: 10,
                page_sizes: vec![(595.0, 842.0); 10],
            }),
            ..Default::default()
        };
        assert!(doc.is_pdf());
        assert_eq!(doc.estimated_pages(), 10);
        assert_eq!(doc.estimated_page(Locator::new(0, 0, 0)), 1);
        assert_eq!(doc.estimated_page(Locator::new(3, 0, 0)), 4);
        assert_eq!(doc.estimated_page(Locator::new(999, 0, 0)), 10);
        assert!((doc.progress(Locator::new(0, 0, 0)) - 0.1).abs() < 1e-6);
        assert!((doc.progress(Locator::new(4, 0, 0)) - 0.5).abs() < 1e-6);
        assert!((doc.progress(Locator::new(9, 0, 0)) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn character_count_cache_can_be_invalidated_after_edits() {
        let mut doc = Document {
            chapters: vec![Chapter {
                title: "One".into(),
                blocks: vec![Block::paragraph("abc")],
            }],
            ..Default::default()
        };
        assert_eq!(doc.total_chars(), 3);
        doc.chapters[0].blocks[0] = Block::paragraph("expanded");
        doc.invalidate_char_count_cache();
        assert_eq!(doc.total_chars(), 8);
    }

    #[test]
    fn document_length_cache_is_omitted_from_serialized_data() {
        let doc = Document {
            chapters: vec![Chapter {
                title: "One".into(),
                blocks: vec![Block::paragraph("cached text")],
            }],
            ..Default::default()
        };
        assert_eq!(doc.total_chars(), 11);
        let bytes = bincode::serialize(&doc).unwrap();
        let decoded: Document = bincode::deserialize(&bytes).unwrap();
        assert_eq!(decoded.total_chars(), 11);
        assert_eq!(decoded.estimated_page(Locator::new(0, 0, 6)), 1);
    }

    #[test]
    fn image_bytes_roundtrip_through_the_cache() {
        let mut doc = Document::default();
        doc.images.insert("pic".into(), Arc::from(vec![1u8, 2, 3]));
        doc.cover = Some(Arc::from(vec![4u8, 5]));

        let bytes = bincode::serialize(&doc).unwrap();
        let decoded: Document = bincode::deserialize(&bytes).unwrap();
        assert_eq!(
            decoded.images.get("pic").map(|bytes| bytes.as_ref()),
            Some(&[1u8, 2, 3][..])
        );
        assert_eq!(decoded.cover.as_deref(), Some(&[4u8, 5][..]));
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
        assert_eq!(chapter_block_ranges(&chapter, "\n\n"), ranges);
    }
}
