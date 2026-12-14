//! PDF import and page rasterization.
//!
//! `hayro` parses the document and renders pages to pixels on demand in the
//! reader. Each PDF page becomes one chapter in the document model so paging,
//! progress, bookmarks and search use the real page indices. A text layer is
//! extracted page by page with `pdf-extract` for search; pages without text
//! (for example scans) stay as empty chapters and still render normally.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use hayro::hayro_interpret::InterpreterSettings;
pub use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};

use crate::model::{Block, Chapter, Document, Format, PdfInfo};

/// Pixels produced by a background page render.
pub struct RenderedPage {
    pub width: usize,
    pub height: usize,
    /// Premultiplied RGBA8 pixels.
    pub pixels: Vec<u8>,
}

/// Open a PDF from disk for rendering. The file bytes live in `Pdf` for as
/// long as the reader keeps it open.
pub fn open(path: &Path) -> std::result::Result<Arc<Pdf>, String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("Could not read the PDF file: {error}"))?;
    Pdf::new(bytes)
        .map(Arc::new)
        .map_err(|error| format!("Could not open this PDF: {error}"))
}

/// Render one page at the requested pixel size. Returns `None` when the page
/// does not exist, rendering fails, or the job was cancelled.
pub fn render_page(
    pdf: &Pdf,
    page_index: usize,
    width: u32,
    height: u32,
    cancel: &AtomicBool,
) -> Option<RenderedPage> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let pages = pdf.pages();
    let page = pages.get(page_index)?;
    let (page_width, page_height) = page.render_dimensions();
    if !(page_width.is_finite() && page_height.is_finite() && page_width > 0.0 && page_height > 0.0)
    {
        return None;
    }
    let width = width.clamp(1, 4096);
    let height = height.clamp(1, 4096);
    let x_scale = width as f32 / page_width;
    let y_scale = height as f32 / page_height;
    let cache = RenderCache::new();
    let pixmap = render(
        page,
        &cache,
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale,
            y_scale,
            bg_color: WHITE,
        },
    );
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let pixel_width = pixmap.width() as usize;
    let pixel_height = pixmap.height() as usize;
    if pixel_width == 0 || pixel_height == 0 {
        return None;
    }
    let pixels = pixmap.take_rgba8(hayro::vello_cpu::peniko::ImageAlphaType::AlphaPremultiplied);
    if pixels.len() != pixel_width.saturating_mul(pixel_height).saturating_mul(4) {
        return None;
    }
    Some(RenderedPage {
        width: pixel_width,
        height: pixel_height,
        pixels,
    })
}

pub fn parse(bytes: Vec<u8>, path: &Path) -> Result<Document> {
    let source_size = bytes.len() as u64;
    let pdf =
        Pdf::new(bytes).map_err(|error| anyhow::anyhow!("Could not read this PDF: {error}"))?;
    let pages = pdf.pages();
    if pages.is_empty() {
        bail!("This PDF has no pages");
    }

    let page_sizes: Vec<(f32, f32)> = pages.iter().map(|page| page.render_dimensions()).collect();
    let page_count = pages.len();
    let page_texts = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pdf_extract::extract_text_from_mem_by_pages(pdf.data().as_ref())
    }))
    .ok()
    .and_then(|result| result.ok())
    .unwrap_or_default();

    let chapters: Vec<Chapter> = (0..page_count)
        .map(|index| {
            let text = page_texts.get(index).map(String::as_str).unwrap_or("");
            Chapter {
                title: String::new(),
                blocks: page_blocks(text),
            }
        })
        .collect();

    let metadata = pdf.metadata();
    let title = metadata
        .title
        .as_deref()
        .and_then(decode_pdf_string)
        .or_else(|| pdf_title(pdf.data().as_ref()))
        .unwrap_or_default();
    let author = metadata
        .author
        .as_deref()
        .and_then(decode_pdf_string)
        .unwrap_or_default();

    Ok(Document {
        format: Format::Pdf,
        title,
        author,
        language: String::new(),
        chapters,
        pdf: Some(PdfInfo {
            page_count,
            page_sizes,
        }),
        cover: None,
        images: Default::default(),
        notes: Default::default(),
        source_path: path.to_path_buf(),
        source_size,
        source_mtime: 0,
        cache_key: String::new(),
        char_count_cache: Default::default(),
    })
}

/// Turn the extracted text layer of a single page into paragraphs. Wrapped
/// lines are joined, blank lines start a new paragraph, and a page without text
/// simply has no blocks.
fn page_blocks(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut paragraph = String::new();
    let push = |blocks: &mut Vec<Block>, paragraph: &mut String| {
        let trimmed = paragraph.trim();
        if !trimmed.is_empty() {
            blocks.push(Block::paragraph(trimmed.to_string()));
        }
        paragraph.clear();
    };
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            push(&mut blocks, &mut paragraph);
            continue;
        }
        if !paragraph.is_empty() {
            paragraph.push(' ');
        }
        paragraph.push_str(line);
    }
    push(&mut blocks, &mut paragraph);
    blocks
}

fn decode_pdf_string(bytes: &[u8]) -> Option<String> {
    let text = if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (pairs, _) = rest.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|pair| u16::from_be_bytes(*pair)).collect();
        String::from_utf16(&units).ok()?
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (pairs, _) = rest.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        String::from_utf16(&units).ok()?
    } else {
        match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => crate::doc::decode_text(bytes),
        }
    };
    let text = text
        .trim_matches(|ch: char| ch == '\0' || ch.is_whitespace())
        .to_string();
    (!text.is_empty()).then_some(text)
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
pub(crate) fn test_pdf(pages: &[&str]) -> Vec<u8> {
    // Build a small valid PDF with one page per content stream entry.
    let mut objects: Vec<String> = Vec::new();
    let mut kids = String::new();
    for index in 0..pages.len() {
        let page_id = 3 + index * 2;
        if index > 0 {
            kids.push(' ');
        }
        kids.push_str(&format!("{page_id} 0 R"));
    }
    objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
    objects.push(format!(
        "<< /Type /Pages /Kids [{kids}] /Count {} >>",
        pages.len()
    ));
    for (index, content) in pages.iter().enumerate() {
        let page_id = 3 + index * 2;
        let content_id = page_id + 1;
        let mut stream = content.as_bytes().to_vec();
        stream.push(b'\n');
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] \
             /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> \
             /Contents {content_id} 0 R >>"
        ));
        let mut stream_object = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
        stream_object.extend_from_slice(&stream);
        stream_object.extend_from_slice(b"endstream");
        objects.push(String::from_utf8(stream_object).expect("ASCII test PDF"));
    }

    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = vec![0usize; objects.len() + 1];
    for (index, object) in objects.iter().enumerate() {
        let id = index + 1;
        offsets[id] = out.len();
        out.extend_from_slice(format!("{id} 0 obj\n{object}\nendobj\n").as_bytes());
    }
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets.iter().skip(1) {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_plain_title() {
        let bytes = b"%PDF-1.7\n1 0 obj << /Title (The Deep Blue) /Author (A. Writer) >>";
        assert_eq!(pdf_title(bytes).as_deref(), Some("The Deep Blue"));
    }

    #[test]
    fn parses_pages_including_image_only_pages() {
        let bytes = test_pdf(&[
            "BT /F1 18 Tf 12 250 Td (Hello PDF) Tj ET",
            "0.1 0.1 0.1 rg 20 20 160 260 re f",
        ]);
        let doc = parse(bytes, Path::new("sample.pdf")).unwrap();
        assert!(doc.is_pdf());
        let info = doc.pdf.as_ref().unwrap();
        assert_eq!(info.page_count, 2);
        assert_eq!(doc.chapters.len(), 2);
        assert_eq!(info.page_size(0), (200.0, 300.0));
        assert!(
            doc.chapters[0]
                .blocks
                .iter()
                .any(|block| block.text().contains("Hello PDF"))
        );
        assert!(doc.chapters[1].blocks.is_empty());
    }

    #[test]
    fn renders_a_page_to_pixels() {
        let bytes = test_pdf(&["0.1 0.1 0.1 rg 0 0 200 300 re f"]);
        let pdf = Pdf::new(bytes).unwrap();
        let cancel = AtomicBool::new(false);
        let rendered = render_page(&pdf, 0, 100, 150, &cancel).unwrap();
        assert_eq!(rendered.width, 100);
        assert_eq!(rendered.height, 150);
        assert_eq!(rendered.pixels.len(), 100 * 150 * 4);
        // The page is filled dark, with an opaque white-free sample.
        let center = (75 * 100 + 50) * 4;
        assert!(rendered.pixels[center] < 64);
        assert_eq!(rendered.pixels[center + 3], 255);
    }

    #[test]
    fn cancelled_or_missing_page_returns_nothing() {
        let bytes = test_pdf(&[""]);
        let pdf = Pdf::new(bytes).unwrap();
        let cancelled = AtomicBool::new(true);
        assert!(render_page(&pdf, 0, 50, 75, &cancelled).is_none());
        let cancel = AtomicBool::new(false);
        assert!(render_page(&pdf, 4, 50, 75, &cancel).is_none());
    }
}
