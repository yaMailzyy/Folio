//! Export and import of bookmarks and highlights.
//!
//! JSON is the lossless interchange format: it keeps locators, quoted text,
//! notes, colours and timestamps so annotations survive a round trip. Markdown
//! is a read-only convenience export for sharing notes outside Folio.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::model::Document;
use crate::store::{Bookmark, Highlight, Store};
use crate::util::now_ts;

/// Tag stored in every export so a random JSON file is not imported by mistake.
pub const FORMAT_TAG: &str = "folio-annotations";
pub const VERSION: u32 = 1;

/// Used when an imported highlight carries an unreadable colour.
const DEFAULT_HIGHLIGHT: &str = "#F6D365";

/// Annotations are small; anything larger than this is not a Folio export.
const MAX_IMPORT_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnnotationFile {
    pub format: String,
    pub version: u32,
    #[serde(default)]
    pub exported_at: i64,
    #[serde(default)]
    pub book: BookInfo,
    #[serde(default)]
    pub bookmarks: Vec<BookmarkEntry>,
    #[serde(default)]
    pub highlights: Vec<HighlightEntry>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BookInfo {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub format: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BookmarkEntry {
    pub chapter: usize,
    pub block: usize,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub page: i64,
    #[serde(default)]
    pub chapter_title: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HighlightEntry {
    pub chapter: usize,
    pub block: usize,
    pub start: usize,
    pub end: usize,
    #[serde(default)]
    pub page: i64,
    #[serde(default)]
    pub chapter_title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportOutcome {
    pub bookmarks_added: usize,
    pub bookmarks_skipped: usize,
    pub highlights_added: usize,
    pub highlights_skipped: usize,
    /// Existing highlights that had no note and received one from the file.
    pub notes_filled: usize,
    /// Entries pointing outside the current document (or with an empty range).
    pub invalid: usize,
}

/// Snapshot the current annotations of a book into an exportable structure.
pub fn build(
    document: &Document,
    bookmarks: &[Bookmark],
    highlights: &[Highlight],
) -> AnnotationFile {
    AnnotationFile {
        format: FORMAT_TAG.to_string(),
        version: VERSION,
        exported_at: now_ts(),
        book: BookInfo {
            title: document.title.clone(),
            author: document.author.clone(),
            format: document.format.as_str().to_string(),
        },
        bookmarks: bookmarks
            .iter()
            .map(|bookmark| BookmarkEntry {
                chapter: bookmark.chapter,
                block: bookmark.block,
                offset: bookmark.offset,
                page: if bookmark.page > 0 {
                    bookmark.page
                } else {
                    document.estimated_page(bookmark.locator())
                },
                chapter_title: chapter_title(document, bookmark.chapter),
                label: bookmark.label.clone(),
                note: bookmark.note.clone(),
                created_at: bookmark.created_at,
            })
            .collect(),
        highlights: highlights
            .iter()
            .map(|highlight| HighlightEntry {
                chapter: highlight.chapter,
                block: highlight.block,
                start: highlight.start,
                end: highlight.end,
                page: document.estimated_page(crate::model::Locator::new(
                    highlight.chapter,
                    highlight.block,
                    highlight.start,
                )),
                chapter_title: chapter_title(document, highlight.chapter),
                text: highlight.text.clone(),
                note: highlight.note.clone(),
                color: highlight.color.clone(),
                created_at: highlight.created_at,
            })
            .collect(),
    }
}

fn chapter_title(document: &Document, chapter: usize) -> String {
    document
        .chapters
        .get(chapter)
        .map(|chapter| chapter.title.clone())
        .unwrap_or_default()
}

pub fn to_json(file: &AnnotationFile) -> Result<String> {
    serde_json::to_string_pretty(file).context("Could not encode annotations")
}

pub fn to_markdown(file: &AnnotationFile) -> String {
    let mut out = String::new();
    out.push_str("# ");
    out.push_str(if file.book.title.trim().is_empty() {
        "Untitled book"
    } else {
        file.book.title.trim()
    });
    out.push_str("\n\n");

    let mut meta = Vec::new();
    if !file.book.author.trim().is_empty() {
        meta.push(file.book.author.trim().to_string());
    }
    if !file.book.format.trim().is_empty() {
        meta.push(file.book.format.trim().to_string());
    }
    if !meta.is_empty() {
        out.push_str(&meta.join(" · "));
        out.push_str("\n\n");
    }
    out.push_str("_Exported from Folio._\n");

    if !file.bookmarks.is_empty() {
        out.push_str(&format!("\n## Bookmarks ({})\n", file.bookmarks.len()));
        let mut chapter = usize::MAX;
        for bookmark in &file.bookmarks {
            if bookmark.chapter != chapter {
                chapter = bookmark.chapter;
                out.push_str(&format!(
                    "\n### {}\n\n",
                    chapter_heading(bookmark.chapter, &bookmark.chapter_title)
                ));
            }
            let label = if bookmark.label.trim().is_empty() {
                format!("Page {}", bookmark.page.max(1))
            } else {
                bookmark.label.trim().to_string()
            };
            out.push_str(&format!(
                "- **Page {}** · {}\n",
                bookmark.page.max(1),
                label
            ));
            if !bookmark.note.trim().is_empty() {
                for line in bookmark.note.trim().lines() {
                    out.push_str("  ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }

    if !file.highlights.is_empty() {
        out.push_str(&format!("\n## Highlights ({})\n", file.highlights.len()));
        let mut chapter = usize::MAX;
        for highlight in &file.highlights {
            if highlight.chapter != chapter {
                chapter = highlight.chapter;
                out.push_str(&format!(
                    "\n### {}\n\n",
                    chapter_heading(highlight.chapter, &highlight.chapter_title)
                ));
            }
            if highlight.text.trim().is_empty() {
                out.push_str("> (empty selection)\n");
            } else {
                for line in highlight.text.trim().lines() {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
            out.push_str(&format!(
                "\n_Page {} · {}_\n",
                highlight.page.max(1),
                highlight.color
            ));
            if !highlight.note.trim().is_empty() {
                out.push('\n');
                out.push_str(highlight.note.trim());
                out.push('\n');
            }
            out.push('\n');
        }
    }

    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    out.push('\n');
    out
}

fn chapter_heading(index: usize, title: &str) -> String {
    if title.trim().is_empty() {
        format!("Chapter {}", index + 1)
    } else {
        title.trim().to_string()
    }
}

/// Read and validate a JSON annotations file.
pub fn read_file(path: &Path) -> Result<AnnotationFile> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("Could not read {}", path.display()))?;
    if meta.len() > MAX_IMPORT_BYTES {
        bail!("This annotations file is too large");
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("Could not read {}", path.display()))?;
    parse(&text)
}

pub fn parse(text: &str) -> Result<AnnotationFile> {
    // Tolerate a UTF-8 BOM, which some editors add on Windows.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let file: AnnotationFile =
        serde_json::from_str(text).context("The file is not valid Folio annotations JSON")?;
    if file.format != FORMAT_TAG {
        bail!("This file is not a Folio annotations export");
    }
    if file.version == 0 || file.version > VERSION {
        bail!("This annotations file was created by a newer version of Folio");
    }
    Ok(file)
}

/// True when the export looks like it came from the same book. Missing
/// metadata on either side is treated as a match, so hand-written files still
/// import; different non-empty values are a mismatch.
pub fn books_match(document: &Document, file: &AnnotationFile) -> bool {
    let same = |a: &str, b: &str| {
        let a = normalize(a);
        let b = normalize(b);
        a.is_empty() || b.is_empty() || a == b
    };
    same(&document.title, &file.book.title)
        && same(&document.author, &file.book.author)
        && same(document.format.as_str(), &file.book.format)
}

fn normalize(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Merge an export into the current book. Existing annotations are kept; new
/// ones are appended, and an existing highlight with no note receives the
/// imported note when the file has one.
pub fn import_into(
    store: &Store,
    book_id: i64,
    document: &Document,
    file: &AnnotationFile,
) -> Result<ImportOutcome> {
    let mut outcome = ImportOutcome::default();

    let mut bookmark_keys: std::collections::HashSet<(usize, usize, usize, String)> = store
        .list_bookmarks(book_id)?
        .into_iter()
        .map(|bookmark| {
            (
                bookmark.chapter,
                bookmark.block,
                bookmark.offset,
                bookmark.label.trim().to_string(),
            )
        })
        .collect();

    for entry in &file.bookmarks {
        if !valid_bookmark(document, entry) {
            outcome.invalid += 1;
            continue;
        }
        let label = if entry.label.trim().is_empty() {
            format!("Page {}", entry.page.max(1))
        } else {
            entry.label.trim().to_string()
        };
        let key = (entry.chapter, entry.block, entry.offset, label.clone());
        if !bookmark_keys.insert(key) {
            outcome.bookmarks_skipped += 1;
            continue;
        }
        let bookmark = Bookmark {
            id: 0,
            chapter: entry.chapter,
            block: entry.block,
            offset: entry.offset,
            page: entry.page.max(1),
            label,
            note: entry.note.trim().to_string(),
            created_at: timestamp(entry.created_at),
        };
        store.insert_bookmark(book_id, &bookmark)?;
        outcome.bookmarks_added += 1;
    }

    // Selection key -> (row id, current note) so a later duplicate in the same
    // file can fill a note that is still empty.
    let mut highlight_keys: HashMap<(usize, usize, usize, usize), (i64, String)> = store
        .list_highlights(book_id)?
        .into_iter()
        .map(|highlight| {
            (
                (
                    highlight.chapter,
                    highlight.block,
                    highlight.start,
                    highlight.end,
                ),
                (highlight.id, highlight.note),
            )
        })
        .collect();

    for entry in &file.highlights {
        let Some((start, end, text)) = valid_highlight(document, entry) else {
            outcome.invalid += 1;
            continue;
        };
        let key = (entry.chapter, entry.block, start, end);
        let note = entry.note.trim().to_string();
        if let Some((id, existing_note)) = highlight_keys.get_mut(&key) {
            if existing_note.trim().is_empty() && !note.is_empty() {
                store.update_highlight_note(*id, &note)?;
                *existing_note = note;
                outcome.notes_filled += 1;
            } else {
                outcome.highlights_skipped += 1;
            }
            continue;
        }
        let highlight = Highlight {
            id: 0,
            chapter: entry.chapter,
            block: entry.block,
            start,
            end,
            text,
            note: note.clone(),
            color: normalize_color(&entry.color),
            created_at: timestamp(entry.created_at),
        };
        let id = store.insert_highlight(book_id, &highlight)?;
        highlight_keys.insert(key, (id, note));
        outcome.highlights_added += 1;
    }

    Ok(outcome)
}

fn timestamp(value: i64) -> i64 {
    if value > 0 { value } else { now_ts() }
}

fn valid_bookmark(document: &Document, entry: &BookmarkEntry) -> bool {
    let Some(chapter) = document.chapters.get(entry.chapter) else {
        return false;
    };
    if chapter.blocks.is_empty() {
        // PDF pages may have no text layer but are still valid bookmarks.
        return entry.block == 0;
    }
    let Some(block) = chapter.blocks.get(entry.block) else {
        return false;
    };
    entry.offset <= block.char_count()
}

/// Clamp the range to the current block and rebuild the quoted text from the
/// document, so a highlight always paints exactly the text it describes.
fn valid_highlight(document: &Document, entry: &HighlightEntry) -> Option<(usize, usize, String)> {
    let block = document
        .chapters
        .get(entry.chapter)?
        .blocks
        .get(entry.block)?;
    let length = block.char_count();
    let start = entry.start.min(length);
    let end = entry.end.min(length);
    if start >= end {
        return None;
    }
    let text = block.text().chars().skip(start).take(end - start).collect();
    Some((start, end, text))
}

fn normalize_color(color: &str) -> String {
    crate::util::hex_to_color(color)
        .map(crate::util::color_to_hex)
        .unwrap_or_else(|| DEFAULT_HIGHLIGHT.to_string())
}

/// Human-readable toast text for a completed import.
pub fn summary(outcome: &ImportOutcome) -> String {
    let mut parts = Vec::new();
    if outcome.highlights_added > 0 {
        parts.push(count(outcome.highlights_added, "highlight"));
    }
    if outcome.bookmarks_added > 0 {
        parts.push(count(outcome.bookmarks_added, "bookmark"));
    }
    if outcome.notes_filled > 0 {
        parts.push(format!(
            "{} note{} merged",
            outcome.notes_filled,
            plural(outcome.notes_filled)
        ));
    }

    let skipped = outcome.bookmarks_skipped + outcome.highlights_skipped;
    let mut text = if parts.is_empty() {
        if skipped > 0 {
            "No new annotations: everything is already imported".to_string()
        } else if outcome.invalid > 0 {
            "No annotations could be imported from this file".to_string()
        } else {
            "This file contains no annotations".to_string()
        }
    } else {
        format!("Imported {}", parts.join(" and "))
    };

    if !parts.is_empty() {
        if skipped > 0 {
            text.push_str(&format!(
                " ({skipped} duplicate{} skipped)",
                plural(skipped)
            ));
        }
        if outcome.invalid > 0 {
            text.push_str(&format!(
                " ({} out-of-range item{} skipped)",
                outcome.invalid,
                plural(outcome.invalid)
            ));
        }
    }
    text
}

fn count(value: usize, noun: &str) -> String {
    format!("{value} {noun}{}", plural(value))
}

fn plural(value: usize) -> &'static str {
    if value == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Chapter, Format, Locator};
    use crate::store::NewHighlight;

    fn sample_document() -> Document {
        Document {
            format: Format::Epub,
            title: "Test Book".into(),
            author: "Author".into(),
            chapters: vec![
                Chapter {
                    title: "One".into(),
                    blocks: vec![
                        Block::paragraph("Hello world"),
                        Block::paragraph("Second block"),
                    ],
                },
                Chapter {
                    title: "Two".into(),
                    blocks: vec![Block::paragraph("Another chapter")],
                },
            ],
            ..Document::default()
        }
    }

    fn sample_file() -> AnnotationFile {
        let document = sample_document();
        let bookmarks = [Bookmark {
            id: 1,
            chapter: 1,
            block: 0,
            offset: 0,
            page: 7,
            label: "Chapter two".into(),
            note: "Remember this".into(),
            created_at: 123,
        }];
        let highlights = [Highlight {
            id: 2,
            chapter: 0,
            block: 0,
            start: 0,
            end: 5,
            text: "Hello".into(),
            note: "Greeting".into(),
            color: "#F6D365".into(),
            created_at: 456,
        }];
        build(&document, &bookmarks, &highlights)
    }

    #[test]
    fn json_round_trip_keeps_notes_and_positions() {
        let document = sample_document();
        let file = sample_file();
        let json = to_json(&file).unwrap();
        let parsed = parse(&json).unwrap();
        assert_eq!(parsed.book.title, "Test Book");
        assert_eq!(parsed.bookmarks[0].label, "Chapter two");
        assert_eq!(parsed.bookmarks[0].note, "Remember this");
        assert_eq!(parsed.highlights[0].start, 0);
        assert_eq!(parsed.highlights[0].end, 5);
        assert_eq!(parsed.highlights[0].note, "Greeting");
        assert_eq!(parsed.highlights[0].chapter_title, "One");

        let store = Store::open(Path::new(":memory:")).unwrap();
        let id = store.upsert_book(&document).unwrap();
        let outcome = import_into(&store, id, &document, &parsed).unwrap();
        assert_eq!(outcome.bookmarks_added, 1);
        assert_eq!(outcome.highlights_added, 1);
        assert_eq!(outcome.invalid, 0);

        let highlights = store.list_highlights(id).unwrap();
        assert_eq!(highlights.len(), 1);
        assert_eq!(highlights[0].text, "Hello");
        assert_eq!(highlights[0].note, "Greeting");
        assert_eq!(highlights[0].color, "#F6D365");
        let bookmarks = store.list_bookmarks(id).unwrap();
        assert_eq!(bookmarks.len(), 1);
        assert_eq!(bookmarks[0].note, "Remember this");
        assert_eq!(bookmarks[0].page, 7);
    }

    #[test]
    fn importing_twice_skips_duplicates_and_merges_notes() {
        let document = sample_document();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let id = store.upsert_book(&document).unwrap();
        store
            .add_highlights(
                id,
                &[NewHighlight {
                    chapter: 0,
                    block: 0,
                    start: 0,
                    end: 5,
                    text: "Hello".into(),
                    color: "#F6D365".into(),
                }],
            )
            .unwrap();

        let file = sample_file();
        let first = import_into(&store, id, &document, &file).unwrap();
        assert_eq!(first.highlights_added, 0);
        assert_eq!(first.highlights_skipped, 0);
        assert_eq!(first.notes_filled, 1);
        assert_eq!(first.bookmarks_added, 1);

        let highlights = store.list_highlights(id).unwrap();
        assert_eq!(highlights[0].note, "Greeting");

        let second = import_into(&store, id, &document, &file).unwrap();
        assert_eq!(second.highlights_added, 0);
        assert_eq!(second.highlights_skipped, 1);
        assert_eq!(second.bookmarks_added, 0);
        assert_eq!(second.bookmarks_skipped, 1);
        assert_eq!(store.list_highlights(id).unwrap().len(), 1);
        assert_eq!(store.list_bookmarks(id).unwrap().len(), 1);
    }

    #[test]
    fn out_of_range_entries_are_skipped_and_colours_normalized() {
        let document = sample_document();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let id = store.upsert_book(&document).unwrap();
        let mut file = build(&document, &[], &[]);
        file.highlights.push(HighlightEntry {
            chapter: 9,
            block: 0,
            start: 0,
            end: 3,
            page: 1,
            chapter_title: String::new(),
            text: "bad".into(),
            note: String::new(),
            color: "#F6D365".into(),
            created_at: 0,
        });
        file.highlights.push(HighlightEntry {
            chapter: 0,
            block: 0,
            start: 0,
            end: 5,
            page: 1,
            chapter_title: String::new(),
            text: "ignored".into(),
            note: String::new(),
            color: "red".into(),
            created_at: 0,
        });
        file.highlights.push(HighlightEntry {
            chapter: 0,
            block: 0,
            start: 4,
            end: 4,
            page: 1,
            chapter_title: String::new(),
            text: String::new(),
            note: String::new(),
            color: "#F6D365".into(),
            created_at: 0,
        });
        let outcome = import_into(&store, id, &document, &file).unwrap();
        assert_eq!(outcome.invalid, 2);
        assert_eq!(outcome.highlights_added, 1);
        let highlights = store.list_highlights(id).unwrap();
        assert_eq!(highlights[0].color, DEFAULT_HIGHLIGHT);
        assert_eq!(highlights[0].text, "Hello");
    }

    #[test]
    fn bookmark_on_an_empty_pdf_page_is_valid() {
        let document = Document {
            format: Format::Pdf,
            chapters: vec![Chapter {
                title: String::new(),
                blocks: Vec::new(),
            }],
            ..Document::default()
        };
        let file = build(
            &document,
            &[Bookmark {
                id: 1,
                chapter: 0,
                block: 0,
                offset: 0,
                page: 1,
                label: "Page 1".into(),
                note: String::new(),
                created_at: 1,
            }],
            &[],
        );
        let store = Store::open(Path::new(":memory:")).unwrap();
        let id = store.upsert_book(&document).unwrap();
        let outcome = import_into(&store, id, &document, &file).unwrap();
        assert_eq!(outcome.bookmarks_added, 1);
        assert_eq!(store.list_bookmarks(id).unwrap().len(), 1);
    }

    #[test]
    fn markdown_contains_quotes_and_notes() {
        let markdown = to_markdown(&sample_file());
        assert!(markdown.contains("# Test Book"));
        assert!(markdown.contains("Author · EPUB"));
        assert!(markdown.contains("## Bookmarks (1)"));
        assert!(markdown.contains("- **Page 7** · Chapter two"));
        assert!(markdown.contains("Remember this"));
        assert!(markdown.contains("## Highlights (1)"));
        assert!(markdown.contains("> Hello"));
        assert!(markdown.contains("Greeting"));
    }

    #[test]
    fn foreign_and_newer_files_are_rejected() {
        let mut file = sample_file();
        file.format = "something-else".into();
        assert!(parse(&to_json(&file).unwrap()).is_err());

        let mut file = sample_file();
        file.version = VERSION + 1;
        assert!(parse(&to_json(&file).unwrap()).is_err());
    }

    #[test]
    fn book_matching_tolerates_missing_metadata() {
        let document = sample_document();
        let mut file = build(&document, &[], &[]);
        assert!(books_match(&document, &file));

        file.book.title = "Another Book".into();
        assert!(!books_match(&document, &file));

        file.book.title = String::new();
        assert!(books_match(&document, &file));
    }

    #[test]
    fn markdown_pages_fall_back_to_the_estimate() {
        let document = sample_document();
        let file = build(
            &document,
            &[],
            &[Highlight {
                id: 1,
                chapter: 1,
                block: 0,
                start: 0,
                end: 7,
                text: "Another".into(),
                note: String::new(),
                color: "#F6D365".into(),
                created_at: 1,
            }],
        );
        let locator = Locator::new(1, 0, 0);
        assert_eq!(file.highlights[0].page, document.estimated_page(locator));
    }
}
