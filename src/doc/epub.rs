//! EPUB parsing: the container points at an OPF package document which lists
//! the metadata, the spine (reading order) and the manifest. Every spine item
//! is converted to styled blocks by the shared HTML walker.

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read, Seek};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use scraper::{Html, Selector};
use zip::ZipArchive;

use crate::doc::html::blocks_from_html_with_images;
use crate::doc::{
    MAX_DECOMPRESSED_ENTRY, MAX_INLINE_IMAGE_BYTES, MAX_INLINE_IMAGES_TOTAL, dir_of,
    read_zip_bytes, read_zip_bytes_limited, read_zip_text, resolve_zip_path,
};
use crate::model::{Block, BlockKind, Chapter, Document, Format};

const MAX_ARCHIVE_ENTRIES: usize = 20_000;
const MAX_ARCHIVE_UNCOMPRESSED: u64 = 512 * 1024 * 1024;

#[derive(Default)]
struct ManifestItem {
    id: String,
    href: String,
    media_type: String,
    properties: String,
}

impl ManifestItem {
    fn is_content(&self) -> bool {
        matches!(
            self.media_type.as_str(),
            "application/xhtml+xml" | "text/html" | "application/x-dtbook+xml"
        )
    }

    fn is_cover_image(&self) -> bool {
        self.properties
            .split_whitespace()
            .any(|property| property == "cover-image")
    }

    fn is_nav(&self) -> bool {
        self.properties
            .split_whitespace()
            .any(|property| property == "nav")
    }
}

#[derive(Default)]
struct Package {
    title: String,
    creator: Vec<String>,
    language: String,
    manifest: Vec<ManifestItem>,
    spine: Vec<String>,
    toc: Option<String>,
    cover_meta: Option<String>,
}

impl Package {
    fn item_by_id(&self, id: &str) -> Option<&ManifestItem> {
        self.manifest.iter().find(|item| item.id == id)
    }

    fn cover_item(&self) -> Option<&ManifestItem> {
        if let Some(id) = &self.cover_meta
            && let Some(item) = self.item_by_id(id)
        {
            return Some(item);
        }
        self.manifest
            .iter()
            .find(|item| item.is_cover_image())
            .or_else(|| {
                self.manifest.iter().find(|item| {
                    item.media_type.starts_with("image/")
                        && (item.id.to_ascii_lowercase().contains("cover")
                            || item.href.to_ascii_lowercase().contains("cover"))
                })
            })
    }
}

pub fn parse(bytes: &[u8], path: &Path) -> Result<Document> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).context("This EPUB archive is corrupt")?;
    anyhow::ensure!(
        zip.len() <= MAX_ARCHIVE_ENTRIES,
        "EPUB contains too many archive entries"
    );
    let mut uncompressed_total = 0u64;
    for index in 0..zip.len() {
        let entry = zip
            .by_index(index)
            .context("Could not inspect EPUB archive entry")?;
        anyhow::ensure!(
            entry.size() <= MAX_DECOMPRESSED_ENTRY,
            "EPUB entry is too large to safely decompress"
        );
        uncompressed_total = uncompressed_total
            .checked_add(entry.size())
            .context("EPUB uncompressed size overflow")?;
        anyhow::ensure!(
            uncompressed_total <= MAX_ARCHIVE_UNCOMPRESSED,
            "EPUB expands beyond the safe 512 MiB limit"
        );
    }

    let container = read_text(&mut zip, "META-INF/container.xml")
        .context("EPUB is missing META-INF/container.xml")?;
    let opf_path = rootfile_path(&container).context("EPUB package document was not found")?;
    let opf = read_text(&mut zip, &opf_path).context("Could not read the EPUB package")?;
    let package = parse_package(&opf);
    let base = dir_of(&opf_path);

    let mut doc = Document {
        format: Format::Epub,
        title: package.title.clone(),
        author: package.creator.join(", "),
        language: package.language.clone(),
        chapters: Vec::new(),
        pdf: None,
        cover: None,
        images: Default::default(),
        notes: Default::default(),
        source_path: path.to_path_buf(),
        source_size: bytes.len() as u64,
        source_mtime: 0,
        cache_key: String::new(),
        char_count_cache: Default::default(),
    };

    let titles = load_titles(&mut zip, &package, &base);

    // Manifest-declared images are the ones worth resolving inside chapters.
    // The resolver also accepts well-known extensions for books that forget to
    // list every illustration in the manifest.
    let image_paths: HashSet<String> = package
        .manifest
        .iter()
        .filter(|item| {
            is_supported_image_media_type(&item.media_type)
                || has_supported_image_extension(&item.href)
        })
        .map(|item| normalize_key(&resolve_zip_path(&base, &item.href)))
        .collect();
    let mut image_budget = 0usize;

    let mut spine_items: Vec<&ManifestItem> = package
        .spine
        .iter()
        .filter_map(|id| package.item_by_id(id))
        .filter(|item| item.is_content())
        .collect();
    if spine_items.is_empty() {
        spine_items = package
            .manifest
            .iter()
            .filter(|item| item.is_content())
            .collect();
    }

    for item in spine_items {
        let zip_path = resolve_zip_path(&base, &item.href);
        let Some(markup) = read_text(&mut zip, &zip_path) else {
            continue;
        };
        let chapter_base = dir_of(&zip_path);
        let mut resolve = |src: &str| {
            resolve_epub_image(
                &mut zip,
                &chapter_base,
                &image_paths,
                &mut doc.images,
                &mut image_budget,
                src,
            )
        };
        let (blocks, heading) = blocks_from_html_with_images(&markup, &mut resolve);
        drop(resolve);
        if blocks.iter().all(Block::is_empty) {
            continue;
        }
        let title = titles
            .get(&normalize_key(&zip_path))
            .cloned()
            .or(heading)
            .or_else(|| first_heading(&blocks))
            .unwrap_or_else(|| format!("Chapter {}", doc.chapters.len() + 1));
        doc.chapters.push(Chapter { title, blocks });
    }

    if let Some(cover) = package.cover_item() {
        let cover_path = resolve_zip_path(&base, &cover.href);
        doc.cover = read_bytes(&mut zip, &cover_path).map(Arc::from);
    }

    if doc.title.trim().is_empty() {
        doc.title = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Untitled")
            .to_string();
    }

    Ok(doc)
}

fn first_heading(blocks: &[Block]) -> Option<String> {
    blocks.iter().find_map(|block| match block.kind {
        BlockKind::Heading(_) => {
            let text = block.text();
            let trimmed = text.trim();
            (!trimmed.is_empty() && trimmed.chars().count() <= 200).then(|| trimmed.to_string())
        }
        _ => None,
    })
}

fn normalize_key(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

fn read_text<R: Read + Seek>(zip: &mut ZipArchive<R>, name: &str) -> Option<String> {
    if let Some(text) = read_zip_text(zip, name) {
        return Some(text);
    }
    let actual = find_name(zip, name)?;
    read_zip_text(zip, &actual)
}

fn read_bytes<R: Read + Seek>(zip: &mut ZipArchive<R>, name: &str) -> Option<Vec<u8>> {
    if let Some(bytes) = read_zip_bytes(zip, name) {
        return Some(bytes);
    }
    let actual = find_name(zip, name)?;
    read_zip_bytes(zip, &actual)
}

fn find_name<R: Read + Seek>(zip: &ZipArchive<R>, name: &str) -> Option<String> {
    let wanted = name.replace('\\', "/");
    zip.file_names()
        .flatten()
        .find(|candidate| candidate.eq_ignore_ascii_case(&wanted))
        .map(|candidate| candidate.to_string())
}

fn read_bytes_limited<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Option<Vec<u8>> {
    if let Some(bytes) = read_zip_bytes_limited(zip, name, limit) {
        return Some(bytes);
    }
    let actual = find_name(zip, name)?;
    read_zip_bytes_limited(zip, &actual, limit)
}

/// Resolve one chapter image reference to a stored image key.
///
/// Remote sources, `data:` URIs, unsupported formats, duplicates, images that
/// exceed the per-image budget and 1x1 tracking pixels are ignored.
fn resolve_epub_image<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    base: &str,
    declared: &HashSet<String>,
    images: &mut HashMap<String, Arc<[u8]>>,
    budget: &mut usize,
    src: &str,
) -> Option<String> {
    let src = src.trim();
    if src.is_empty()
        || src.starts_with('#')
        || src.starts_with("//")
        || src.contains("://")
        || src
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
    {
        return None;
    }
    let src = src.split(['?', '#']).next().unwrap_or(src);
    let path = resolve_zip_path(base, src);
    let key = normalize_key(&path);
    if images.contains_key(&key) {
        return Some(key);
    }
    if !declared.contains(&key) && !has_supported_image_extension(&key) {
        return None;
    }

    let remaining = MAX_INLINE_IMAGES_TOTAL.saturating_sub(*budget);
    let limit = MAX_INLINE_IMAGE_BYTES.min(remaining) as u64;
    if limit == 0 {
        return None;
    }
    let bytes = read_bytes_limited(zip, &path, limit)?;
    let (width, height) = image_dimensions(&bytes)?;
    if width <= 1 && height <= 1 {
        return None;
    }
    *budget += bytes.len();
    images.insert(key.clone(), Arc::from(bytes));
    Some(key)
}

fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let format = image::guess_format(bytes).ok()?;
    if !matches!(
        format,
        image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::WebP
            | image::ImageFormat::Gif
    ) {
        return None;
    }
    image::ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .ok()
}

fn is_supported_image_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/jpg" | "image/webp" | "image/gif"
    )
}

fn has_supported_image_extension(path: &str) -> bool {
    path.rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .is_some_and(|extension| {
            matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif")
        })
}

fn rootfile_path(container: &str) -> Option<String> {
    let mut reader = Reader::from_str(container);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(element)) | Ok(Event::Empty(element)) => {
                if element.local_name().as_ref() == "rootfile"
                    && let Some(path) = attr(&element, "full-path")
                {
                    return Some(path);
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        buf.clear();
    }
    None
}

fn parse_package(xml: &str) -> Package {
    let mut package = Package::default();
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().allow_dangling_amp = true;
    reader.config_mut().allow_unmatched_ends = true;

    #[derive(Clone, Copy, PartialEq)]
    enum Capture {
        Title,
        Creator,
        Language,
    }
    let mut capture: Option<Capture> = None;
    let mut buffer = String::new();
    let mut in_metadata = false;

    let mut buf = Vec::new();
    while let Ok(event) = reader.read_event_into(&mut buf) {
        match event {
            Event::Start(element) | Event::Empty(element) => {
                let name = element.local_name();
                match name.as_ref() {
                    "metadata" => in_metadata = true,
                    "manifest" => {}
                    "spine" => package.toc = attr(&element, "toc"),
                    "item" => package.manifest.push(manifest_item(&element)),
                    "itemref" => {
                        if let Some(idref) = attr(&element, "idref") {
                            package.spine.push(idref);
                        }
                    }
                    "meta" => {
                        let name = attr(&element, "name").unwrap_or_default();
                        if name.eq_ignore_ascii_case("cover")
                            && let Some(content) = attr(&element, "content")
                        {
                            package.cover_meta = Some(content);
                        }
                    }
                    "title" if in_metadata => {
                        capture = Some(Capture::Title);
                        buffer.clear();
                    }
                    "creator" if in_metadata => {
                        capture = Some(Capture::Creator);
                        buffer.clear();
                    }
                    "language" if in_metadata => {
                        capture = Some(Capture::Language);
                        buffer.clear();
                    }
                    _ => {}
                }
            }
            Event::Text(text) => {
                if capture.is_some() {
                    buffer.push_str(text.as_ref());
                }
            }
            Event::CData(text) => {
                if capture.is_some() {
                    buffer.push_str(text.as_ref());
                }
            }
            Event::GeneralRef(reference) => {
                if capture.is_some() {
                    buffer.push_str(&resolve_reference(reference.as_ref()));
                }
            }
            Event::End(element) => {
                let name = element.local_name();
                match name.as_ref() {
                    "metadata" => in_metadata = false,
                    "title" if capture == Some(Capture::Title) => {
                        package.title = collapse(&buffer);
                        capture = None;
                    }
                    "creator" if capture == Some(Capture::Creator) => {
                        let name = collapse(&buffer);
                        if !name.is_empty() {
                            package.creator.push(name);
                        }
                        capture = None;
                    }
                    "language" if capture == Some(Capture::Language) => {
                        package.language = collapse(&buffer);
                        capture = None;
                    }
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }

    if package.title.is_empty()
        && let Some(item) = package.item_by_id("title")
    {
        package.title = item.href.clone();
    }
    package
}

fn manifest_item(element: &BytesStart<'_>) -> ManifestItem {
    ManifestItem {
        id: attr(element, "id").unwrap_or_default(),
        href: attr(element, "href").unwrap_or_default(),
        media_type: attr(element, "media-type").unwrap_or_default(),
        properties: attr(element, "properties").unwrap_or_default(),
    }
}

fn load_titles<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    package: &Package,
    base: &str,
) -> HashMap<String, String> {
    let mut titles = HashMap::new();

    if let Some(nav) = package.manifest.iter().find(|item| item.is_nav()) {
        let nav_path = resolve_zip_path(base, &nav.href);
        if let Some(markup) = read_text(zip, &nav_path) {
            parse_nav(&markup, &dir_of(&nav_path), &mut titles);
        }
    }

    let ncx = package
        .toc
        .as_deref()
        .and_then(|id| package.item_by_id(id))
        .or_else(|| {
            package.manifest.iter().find(|item| {
                item.media_type == "application/x-dtbncx+xml"
                    || item.href.to_ascii_lowercase().ends_with(".ncx")
            })
        });
    if let Some(ncx) = ncx {
        let ncx_path = resolve_zip_path(base, &ncx.href);
        if let Some(markup) = read_text(zip, &ncx_path) {
            parse_ncx(&markup, &dir_of(&ncx_path), &mut titles);
        }
    }

    titles
}

fn parse_nav(markup: &str, base: &str, titles: &mut HashMap<String, String>) {
    let document = Html::parse_document(markup);
    let Ok(selector) = Selector::parse("a[href]") else {
        return;
    };
    for link in document.select(&selector) {
        let Some(href) = link.value().attr("href") else {
            continue;
        };
        let label = collapse(&link.text().collect::<String>());
        if label.is_empty() || href.starts_with('#') || href.contains("://") {
            continue;
        }
        let path = normalize_key(&resolve_zip_path(base, href));
        titles.entry(path).or_insert(label);
    }
}

fn parse_ncx(markup: &str, base: &str, titles: &mut HashMap<String, String>) {
    let mut reader = Reader::from_str(markup);
    reader.config_mut().trim_text(false);
    reader.config_mut().allow_dangling_amp = true;
    reader.config_mut().allow_unmatched_ends = true;

    let mut label = String::new();
    let mut capturing = false;
    let mut buf = Vec::new();
    while let Ok(event) = reader.read_event_into(&mut buf) {
        match event {
            Event::Start(element) | Event::Empty(element) => match element.local_name().as_ref() {
                "text" => {
                    capturing = true;
                    label.clear();
                }
                "content" => {
                    if let Some(src) = attr(&element, "src") {
                        record_ncx_title(&src, &label, base, titles);
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if capturing {
                    label.push_str(text.as_ref());
                }
            }
            Event::CData(text) => {
                if capturing {
                    label.push_str(text.as_ref());
                }
            }
            Event::GeneralRef(reference) => {
                if capturing {
                    label.push_str(&resolve_reference(reference.as_ref()));
                }
            }
            Event::End(element) => {
                if element.local_name().as_ref() == "text" {
                    capturing = false;
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
}

fn record_ncx_title(src: &str, label: &str, base: &str, titles: &mut HashMap<String, String>) {
    let label = collapse(label);
    if label.is_empty() {
        return;
    }
    let path = normalize_key(&resolve_zip_path(base, src));
    titles.entry(path).or_insert(label);
}

fn attr(element: &BytesStart<'_>, name: &str) -> Option<String> {
    for attribute in element.attributes().flatten() {
        if attribute.key.as_ref() == name {
            let raw = attribute.value.as_ref();
            return Some(unescape(raw));
        }
    }
    None
}

fn unescape(value: &str) -> String {
    if !value.contains('&') {
        return value.to_string();
    }
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn resolve_reference(reference: &str) -> String {
    let name = reference.trim();
    if let Some(number) = name.strip_prefix('#') {
        let code = if let Some(hex) = number
            .strip_prefix('x')
            .or_else(|| number.strip_prefix('X'))
        {
            u32::from_str_radix(hex, 16).ok()
        } else {
            number.parse::<u32>().ok()
        };
        if let Some(code) = code
            && let Some(ch) = char::from_u32(code)
        {
            return ch.to_string();
        }
        return String::new();
    }
    match name {
        "lt" => "<".to_string(),
        "gt" => ">".to_string(),
        "quot" => "\"".to_string(),
        "apos" => "'".to_string(),
        "amp" => "&".to_string(),
        "nbsp" => "\u{a0}".to_string(),
        _ => String::new(),
    }
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_rootfile() {
        let xml = r#"<?xml version="1.0"?>
            <container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
              <rootfiles>
                <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
              </rootfiles>
            </container>"#;
        assert_eq!(rootfile_path(xml).as_deref(), Some("OEBPS/content.opf"));
    }

    #[test]
    fn reads_package() {
        let xml = r#"<?xml version="1.0"?>
            <package xmlns="http://www.idpf.org/2007/opf" version="2.0">
              <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
                <dc:title>Dune &amp; Beyond</dc:title>
                <dc:creator>Frank Herbert</dc:creator>
                <dc:language>en</dc:language>
                <meta name="cover" content="cover"/>
              </metadata>
              <manifest>
                <item id="cover" href="images/cover.jpg" media-type="image/jpeg"/>
                <item id="c1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
                <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
              </manifest>
              <spine toc="ncx"><itemref idref="c1"/></spine>
            </package>"#;
        let package = parse_package(xml);
        assert_eq!(package.title, "Dune & Beyond");
        assert_eq!(package.creator, vec!["Frank Herbert".to_string()]);
        assert_eq!(package.spine, vec!["c1".to_string()]);
        assert_eq!(
            package.cover_item().map(|item| item.href.as_str()),
            Some("images/cover.jpg")
        );
    }

    #[test]
    fn reads_ncx_titles() {
        let xml = r#"<ncx><navMap><navPoint>
            <navLabel><text>Chapter One</text></navLabel>
            <content src="ch1.xhtml"/>
        </navPoint></navMap></ncx>"#;
        let mut titles = HashMap::new();
        parse_ncx(xml, "OEBPS", &mut titles);
        assert_eq!(
            titles.get("oebps/ch1.xhtml").map(String::as_str),
            Some("Chapter One")
        );
    }

    #[test]
    fn parses_inline_images_and_skips_tracking_pixels() {
        use std::io::Write as _;

        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;

        fn png(width: u32, height: u32) -> Vec<u8> {
            let image =
                image::RgbaImage::from_pixel(width, height, image::Rgba([180, 40, 40, 255]));
            let mut out = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        }

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let container = r#"<?xml version="1.0"?>
            <container><rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles></container>"#;
        let opf = r#"<?xml version="1.0"?>
            <package><metadata><dc:title>Pictures</dc:title></metadata>
              <manifest>
                <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
                <item id="pic" href="images/pic.png" media-type="image/png"/>
                <item id="tiny" href="images/tiny.png" media-type="image/png"/>
              </manifest>
              <spine><itemref idref="ch1"/></spine>
            </package>"#;
        let chapter = r#"<html><body><h1>One</h1><p>Before</p>
            <p><img src="../images/pic.png"/></p>
            <p><img src="../images/tiny.png"/></p>
            <p><img src="https://example.com/remote.png"/></p></body></html>"#;
        for (name, bytes) in [
            ("mimetype", b"application/epub+zip".as_slice()),
            ("META-INF/container.xml", container.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/text/ch1.xhtml", chapter.as_bytes()),
        ] {
            writer.start_file(name, stored).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.start_file("OEBPS/images/pic.png", stored).unwrap();
        writer.write_all(&png(4, 3)).unwrap();
        writer.start_file("OEBPS/images/tiny.png", stored).unwrap();
        writer.write_all(&png(1, 1)).unwrap();
        let bytes = writer.finish().unwrap().into_inner();

        let doc = parse(&bytes, Path::new("pictures.epub")).unwrap();
        assert_eq!(doc.images.len(), 1);
        assert!(doc.images.contains_key("oebps/images/pic.png"));
        assert!(!doc.images.contains_key("oebps/images/tiny.png"));
        assert!(
            doc.chapters
                .iter()
                .flat_map(|chapter| &chapter.blocks)
                .any(|block| matches!(
                    &block.kind,
                    BlockKind::Image(key) if key == "oebps/images/pic.png"
                ))
        );
    }
}
