//! Import pipeline: format detection, parsing, cover normalization and a
//! compressed on-disk cache so re-opening a book is fast.

pub mod epub;
pub mod fb2;
pub mod html;
pub mod markdown;
pub mod pdf;
pub mod txt;

use std::fs;
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};

use crate::model::{Document, Format};

const CACHE_VERSION: u32 = 8;
const MAX_SOURCE_FILE_SIZE: u64 = 512 * 1024 * 1024;

/// Upper bound for a single decompressed archive entry. Books are text, and
/// covers are normalized later; refusing gigantic entries protects the reader
/// from a malicious or broken archive (zip-bomb).
pub const MAX_DECOMPRESSED_ENTRY: u64 = 64 * 1024 * 1024;

/// A single embedded illustration over this size is ignored, so a malformed
/// book cannot exhaust memory while it is being parsed.
pub const MAX_INLINE_IMAGE_BYTES: usize = 12 * 1024 * 1024;

/// Total budget for inline illustrations kept in one document.
pub const MAX_INLINE_IMAGES_TOTAL: usize = 96 * 1024 * 1024;

/// Load a document from disk, transparently using the parsed cache when the
/// source file has not changed.
pub fn load_document(path: &Path) -> Result<Document> {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = fs::metadata(&path).with_context(|| format!("Could not read {}", path.display()))?;
    let size = meta.len();
    anyhow::ensure!(
        size <= MAX_SOURCE_FILE_SIZE,
        "File is too large to import (maximum {})",
        crate::util::format_bytes(MAX_SOURCE_FILE_SIZE)
    );
    // Nanosecond precision avoids reusing a cache entry when a file is edited
    // twice within the same second (common for scripts and sync clients).
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    let cache_key = cache_key(&path, size, mtime);

    if let Some(doc) = load_cached(&cache_key) {
        return Ok(doc);
    }

    let bytes = fs::read(&path).with_context(|| format!("Could not read {}", path.display()))?;
    let extension = path.extension().and_then(|e| e.to_str());
    let format = Format::from_bytes(&bytes, extension);

    let mut doc = match format {
        Format::Epub => epub::parse(&bytes, &path)?,
        // PDF parsing hands the file bytes to the renderer, so avoid a second
        // copy of a potentially large document.
        Format::Pdf => pdf::parse(bytes, &path)?,
        Format::Fb2 => fb2::parse(&bytes, &path)?,
        Format::Txt => txt::parse(&bytes, &path)?,
        Format::Html => html::parse_document_file(&bytes, &path)?,
        Format::Markdown => markdown::parse(&bytes, &path)?,
    };

    doc.format = format;
    doc.source_path = path.clone();
    doc.source_size = size;
    doc.source_mtime = mtime;
    doc.cache_key = cache_key.clone();
    doc.title = doc.title.trim().to_string();
    if doc.title.is_empty() {
        doc.title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Untitled")
            .to_string();
    }
    if doc.author.trim().is_empty() {
        doc.author = "Unknown author".to_string();
    }
    if doc.pdf.is_none() {
        if doc.chapters.is_empty() || doc.chapters.iter().all(|c| c.blocks.is_empty()) {
            anyhow::bail!("No readable text found in this file");
        }
        doc.chapters
            .retain(|c| !c.blocks.is_empty() || !c.title.is_empty());
    }
    doc.invalidate_char_count_cache();

    // A cover can be large; keep a single well-sized PNG for the library.
    doc.cover = doc
        .cover
        .take()
        .and_then(|bytes| normalize_cover(&bytes))
        .map(std::sync::Arc::from);

    let _ = save_cached(&cache_key, &doc);
    Ok(doc)
}

pub fn cache_key(path: &Path, size: u64, mtime: i64) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    feed(path.to_string_lossy().as_bytes());
    feed(&size.to_le_bytes());
    feed(&mtime.to_le_bytes());
    feed(&CACHE_VERSION.to_le_bytes());
    format!("{hash:016x}")
}

pub fn cache_dir() -> PathBuf {
    crate::util::data_dir().join("cache")
}

fn cache_path(key: &str) -> PathBuf {
    cache_dir().join(format!("{key}.folio"))
}

pub fn load_cached(key: &str) -> Option<Document> {
    let bytes = fs::read(cache_path(key)).ok()?;
    let decompressed = zstd::decode_all(Cursor::new(bytes)).ok()?;
    bincode::deserialize(&decompressed).ok()
}

pub fn save_cached(key: &str, doc: &Document) -> Result<()> {
    let dir = cache_dir();
    fs::create_dir_all(&dir)?;
    let encoded = bincode::serialize(doc)?;
    let compressed = zstd::encode_all(Cursor::new(encoded), 3)?;
    let tmp = dir.join(format!("{key}.tmp"));
    fs::write(&tmp, &compressed)?;
    fs::rename(&tmp, cache_path(key))?;
    Ok(())
}

pub fn clear_cache() -> Result<()> {
    let dir = cache_dir();
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    Ok(())
}

pub fn cache_size() -> u64 {
    let mut total = 0;
    if let Ok(entries) = fs::read_dir(cache_dir()) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

pub fn normalize_cover(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = crate::util::decode_image_bounded(bytes, 8192, 8192, 128 * 1024 * 1024)?;
    let image = image.thumbnail(640, 960);
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

pub fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).replace('\r', "");
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let encoding = if bytes[0] == 0xFF {
            encoding_rs::UTF_16LE
        } else {
            encoding_rs::UTF_16BE
        };
        let (text, _, _) = encoding.decode(bytes);
        return text.replace('\r', "");
    }
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
    detector.feed(bytes, true);
    let encoding = detector.guess(None, chardetng::Utf8Detection::Allow);
    let (text, _, _) = encoding.decode(bytes);
    text.replace('\r', "")
}

pub fn read_zip_text<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Option<String> {
    let bytes = read_zip_bytes(zip, name)?;
    Some(decode_text(&bytes))
}

pub fn read_zip_bytes<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Option<Vec<u8>> {
    read_zip_bytes_limited(zip, name, MAX_DECOMPRESSED_ENTRY)
}

/// Read one archive entry, refusing to allocate more than `limit` bytes.
pub fn read_zip_bytes_limited<R: Read + Seek>(
    zip: &mut zip::ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Option<Vec<u8>> {
    let mut file = zip.by_name(name).ok()?;
    if file.size() > limit {
        return None;
    }
    let mut bytes = Vec::with_capacity(file.size().min(1024 * 1024) as usize);
    let mut limited = (&mut file).take(limit + 1);
    limited.read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    Some(bytes)
}

/// Resolve a relative href against a directory inside a zip archive.
pub fn resolve_zip_path(base_dir: &str, href: &str) -> String {
    let href = href.split('#').next().unwrap_or(href);
    let href = percent_decode(href);
    if base_dir.is_empty() {
        return normalize_zip_path(&href);
    }
    normalize_zip_path(&format!("{base_dir}/{href}"))
}

fn normalize_zip_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            let decoded = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok());
            if let Some(byte) = decoded {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn dir_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

pub fn write_cover_file(name: &str, bytes: &[u8]) -> Option<PathBuf> {
    let path = cache_dir().join(name);
    fs::create_dir_all(path.parent()?).ok()?;
    let mut file = fs::File::create(&path).ok()?;
    file.write_all(bytes).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_handles_non_ascii_without_panicking() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("%界"), "%界");
    }
}
