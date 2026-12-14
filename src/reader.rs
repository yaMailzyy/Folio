//! Reader view: layout, paged and scrolling modes, selection, highlights and
//! search. A chapter is laid out as a single galley; in Paged mode that galley
//! is split into viewport-sized pages, in Scroll mode it moves smoothly inside
//! a chapter-long scroll area.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use egui::text::{CCursor, Galley, LayoutJob, TextFormat};
use egui::{
    Align2, Color32, FontFamily, FontId, Id, Key, Order, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};

use crate::doc::pdf::{self as pdfdoc, Pdf, RenderedPage};
use crate::fonts::Families;
use crate::model::{Block, BlockKind, CHARS_PER_PAGE_ESTIMATE, Document, InlineStyle, Locator};
use crate::store::{Bookmark, Highlight, NewHighlight, Store};
use crate::theme::{Palette, ReadingMode, Settings};
use crate::util::{hex_to_color, mix, now_ts};

#[derive(Clone, Debug, Default)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub results: Vec<SearchHit>,
    pub focus: bool,
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub chapter: usize,
    pub block: usize,
    pub offset: usize,
    pub chapter_title: String,
    pub snippet: String,
}

#[derive(Clone, Copy, Debug)]
struct PageSpan {
    first_row: usize,
    last_row: usize,
    start_char: usize,
    end_char: usize,
}

/// A hyperlink run in content characters (without the layout prefix).
#[derive(Clone, Debug)]
struct LinkSpan {
    start: usize,
    end: usize,
    href: String,
}

/// Where an inline illustration is painted inside the galley.
#[derive(Clone, Debug)]
struct ImagePlacement {
    key: String,
    row: usize,
    width: f32,
    height: f32,
}

/// RGBA pixels produced by a background decode job and handed back to the UI
/// thread, where they are uploaded as a texture.
struct DecodedImage {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

/// A decode in flight. Dropping the receiver does not stop the worker, so a
/// cancellation flag lets a chapter change retire old work early.
struct ImageJob {
    receiver: Receiver<Option<DecodedImage>>,
    cancel: Arc<AtomicBool>,
}

/// Background loading of the PDF file, kept separate from the parsed document
/// cache: page pixels are rendered from the source file on demand.
enum PdfSource {
    Loading(Receiver<std::result::Result<Arc<Pdf>, String>>),
    Ready(Arc<Pdf>),
    Failed(String),
}

/// A rendered page kept as a GPU texture, together with the pixel size it was
/// rendered at so the reader knows whether zooming needs a sharper render.
struct PdfTexture {
    pixel_width: u32,
    texture: egui::TextureHandle,
}

/// One page render in flight. Only the current page (or a near neighbour) is
/// rendered at a time; changing the page or the zoom cancels stale work.
struct PdfRenderJob {
    page: usize,
    target_width: u32,
    receiver: Receiver<Option<RenderedPage>>,
    cancel: Arc<AtomicBool>,
}

struct PdfState {
    source: PdfSource,
    textures: HashMap<usize, PdfTexture>,
    job: Option<PdfRenderJob>,
    /// Cancelled jobs whose workers may still be finishing a render. Keeping
    /// their receivers lets us wait for them before starting new work so fast
    /// page turns or zooms cannot pile up threads.
    retired_jobs: Vec<Receiver<Option<RenderedPage>>>,
    zoom: f32,
    pan: Vec2,
    error: Option<String>,
    /// The page and target width that failed, so a broken page does not retry
    /// on every frame. A zoom change gives it another chance.
    error_page: Option<(usize, u32)>,
}

impl PdfState {
    fn new(path: &std::path::Path) -> Self {
        let (sender, receiver) = mpsc::channel();
        let path = path.to_path_buf();
        std::thread::Builder::new()
            .name("folio-pdf-load".into())
            .spawn(move || {
                let _ = sender.send(pdfdoc::open(&path));
            })
            .ok();
        Self {
            source: PdfSource::Loading(receiver),
            textures: HashMap::new(),
            job: None,
            retired_jobs: Vec::new(),
            zoom: PDF_ZOOM_MIN,
            pan: Vec2::ZERO,
            error: None,
            error_page: None,
        }
    }
}

/// Longest edge of a rendered PDF page texture.
const PDF_RENDER_MAX_EDGE: u32 = 4096;
/// Memory budget for one rendered PDF page (RGBA8).
const PDF_RENDER_MAX_PIXELS: u64 = 8_000_000;
const PDF_ZOOM_MIN: f32 = 1.0;
const PDF_ZOOM_MAX: f32 = 6.0;
/// At most this many rendered pages stay in GPU memory.
const PDF_MAX_TEXTURES: usize = 3;

/// Longest edge of an inline illustration texture. A page column is at most
/// about 1000 points wide, so 1600 pixels stays sharp on HiDPI screens while
/// keeping each texture small.
const IMAGE_TEXTURE_MAX_EDGE: u32 = 1600;
/// Never decode an image larger than this; protects against pathological scans.
const IMAGE_DECODE_MAX_EDGE: u32 = 6000;
/// Memory budget for a single decode job.
const IMAGE_DECODE_MAX_BYTES: u64 = 128 * 1024 * 1024;
/// At most this many images decode in parallel while pages are turned.
const MAX_IMAGE_JOBS: usize = 4;

#[derive(Clone)]
struct Layout {
    galley: Arc<Galley>,
    pages: Vec<PageSpan>,
    ranges: Vec<Range<usize>>,
    links: Vec<LinkSpan>,
    images: Vec<ImagePlacement>,
    prefix: usize,
    width: f32,
    height: f32,
    font_size: f32,
    line_spacing: f32,
    font_key: u64,
    palette_key: u64,
    chapter: usize,
}

#[derive(Clone, Copy, Debug)]
struct Selection {
    start: usize,
    end: usize,
}

impl Selection {
    fn ordered(self) -> (usize, usize) {
        (self.start.min(self.end), self.start.max(self.end))
    }

    fn is_empty(self) -> bool {
        let (start, end) = self.ordered();
        end.saturating_sub(start) < 1
    }
}

impl Layout {
    fn link_at(&self, content_char: usize) -> Option<&LinkSpan> {
        self.links
            .iter()
            .find(|link| content_char >= link.start && content_char < link.end)
    }
}

pub struct Reader {
    pub doc: Document,
    pub book_id: i64,
    pub chapter: usize,
    layout: Option<Arc<Layout>>,
    pub search: SearchState,
    pub highlights: Vec<Highlight>,
    pub bookmarks: Vec<Bookmark>,
    /// User-created colours (persisted history). The fixed palette lives in
    /// [`crate::theme::default_colors`] and is shown separately.
    pub colors: Vec<String>,
    pub color_limit: usize,
    pub pending_note: String,
    pub notice: Option<(String, f64)>,
    pub total_read_seconds: i64,
    pub session_started: i64,
    pub session_start_page: i64,
    pub session_seconds: i64,
    session_data_changed: bool,
    /// Custom colour currently being edited in the highlight popup.
    popup_hex: String,
    popup_rgb: [u8; 3],

    pending_locator: Option<Locator>,
    /// Current page index in the paged view (first visible column).
    page: usize,
    /// Effective column count for the current paged layout.
    columns: usize,
    /// Reading mode mirrored from settings for position queries and input.
    mode: ReadingMode,
    pending_last_page: bool,
    /// 1 → 0 page-turn animation, with the direction it entered from.
    page_anim: f32,
    anim_dir: f32,
    selection: Option<Selection>,
    popup: Option<Pos2>,
    dirty: bool,
    dirty_since: Option<i64>,
    last_saved_page: i64,
    last_activity: i64,
    scroll_offset: f32,
    scroll_target: f32,
    max_scroll: f32,
    viewport_height: f32,
    wheel_accum: f32,
    last_wheel_turn: f64,
    /// Decoded inline illustrations, keyed by their FB2 binary id. `None`
    /// means the binary could not be decoded.
    image_textures: HashMap<String, Option<egui::TextureHandle>>,
    /// Intrinsic pixel dimensions read from image headers, without decoding.
    image_dims: HashMap<String, Option<(u32, u32)>>,
    /// Background decode jobs currently in flight.
    image_jobs: HashMap<String, ImageJob>,
    /// Images requested or painted during the current frame; used to drop
    /// textures that scrolled away.
    visible_images: HashSet<String>,
    /// Page rendering state for PDF documents.
    pdf: Option<PdfState>,
}

impl Reader {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        doc: Document,
        book_id: i64,
        locator: Locator,
        highlights: Vec<Highlight>,
        bookmarks: Vec<Bookmark>,
        colors: Vec<String>,
        color_limit: usize,
        total_read_seconds: i64,
    ) -> Self {
        let chapter = locator.chapter.min(doc.chapters.len().saturating_sub(1));
        let popup_hex = crate::theme::default_colors()
            .first()
            .cloned()
            .unwrap_or_else(|| "#F6D365".into());
        let popup_rgb = hex_to_color(&popup_hex)
            .map(|color| [color.r(), color.g(), color.b()])
            .unwrap_or([246, 211, 101]);
        let pdf = doc.is_pdf().then(|| PdfState::new(&doc.source_path));
        Self {
            doc,
            book_id,
            chapter,
            layout: None,
            search: SearchState::default(),
            highlights,
            bookmarks,
            colors,
            color_limit: color_limit.clamp(5, 100),
            pending_note: String::new(),
            notice: None,
            total_read_seconds,
            session_started: now_ts(),
            session_start_page: 1,
            session_seconds: 0,
            session_data_changed: false,
            popup_hex,
            popup_rgb,
            pending_locator: Some(locator),
            page: 0,
            columns: 1,
            mode: ReadingMode::Paged,
            pending_last_page: false,
            page_anim: 0.0,
            anim_dir: 1.0,
            selection: None,
            popup: None,
            dirty: false,
            dirty_since: None,
            last_saved_page: 0,
            last_activity: now_ts(),
            scroll_offset: 0.0,
            scroll_target: 0.0,
            max_scroll: 0.0,
            viewport_height: 400.0,
            wheel_accum: 0.0,
            last_wheel_turn: 0.0,
            image_textures: HashMap::new(),
            image_dims: HashMap::new(),
            image_jobs: HashMap::new(),
            visible_images: HashSet::new(),
            pdf,
        }
    }

    pub fn chapter_title(&self, chapter: usize) -> &str {
        self.doc
            .chapters
            .get(chapter)
            .map(|c| c.title.as_str())
            .unwrap_or("")
    }

    pub fn current_locator(&self) -> Locator {
        if let Some(layout) = &self.layout {
            let char = match self.mode {
                ReadingMode::Paged => layout
                    .pages
                    .get(self.page)
                    .map(|page| page.start_char)
                    .unwrap_or(0),
                ReadingMode::Scroll => char_at_scroll(layout, self.scroll_offset),
            };
            self.locator_from_char(layout, char)
        } else {
            self.pending_locator
                .unwrap_or(Locator::new(self.chapter, 0, 0))
        }
    }

    pub fn current_page(&self) -> i64 {
        self.doc.estimated_page(self.current_locator())
    }

    pub fn total_pages(&self) -> i64 {
        self.doc.estimated_pages()
    }

    pub fn progress(&self) -> f32 {
        self.doc.progress(self.current_locator())
    }

    pub fn go_to(&mut self, locator: Locator) {
        let chapter = locator
            .chapter
            .min(self.doc.chapters.len().saturating_sub(1));
        self.chapter = chapter;
        self.pending_locator = Some(locator);
        self.pending_last_page = false;
        self.layout = None;
        self.page = 0;
        self.scroll_offset = 0.0;
        self.scroll_target = 0.0;
        self.selection = None;
        self.popup = None;
        self.page_anim = 1.0;
        self.anim_dir = 1.0;
        self.dirty = true;
        self.last_activity = now_ts();
        if self.doc.is_pdf()
            && let Some(state) = &mut self.pdf
        {
            state.pan = Vec2::ZERO;
        }
    }

    pub fn go_to_page(&mut self, page: i64) {
        if self.doc.is_pdf() {
            let chapter = (page.max(1) - 1) as usize;
            self.go_to(Locator::new(chapter, 0, 0));
            return;
        }
        let chars = (page.max(1) as f64 - 1.0) * CHARS_PER_PAGE_ESTIMATE;
        let locator = self.doc.find_chapter_by_offset(chars as usize);
        self.go_to(locator);
    }

    pub fn next_chapter(&mut self) {
        if self.chapter + 1 < self.doc.chapters.len() {
            self.go_to(Locator::new(self.chapter + 1, 0, 0));
        } else if self.doc.is_pdf() {
            self.set_notice("You have reached the last page");
        } else {
            self.set_notice("You have reached the end");
        }
    }

    pub fn previous_chapter(&mut self) {
        if self.chapter > 0 {
            self.go_to(Locator::new(self.chapter - 1, 0, 0));
        } else if self.doc.is_pdf() {
            self.set_notice("This is the first page");
        } else {
            self.set_notice("This is the first chapter");
        }
    }

    /// Open the previous chapter at its final page. Used when turning back
    /// from the first page of the current chapter in the paged view.
    fn previous_chapter_end(&mut self) {
        if self.chapter == 0 {
            self.set_notice("This is the first chapter");
            return;
        }
        self.chapter -= 1;
        self.pending_locator = None;
        self.pending_last_page = true;
        self.layout = None;
        self.page = 0;
        self.page_anim = 1.0;
        self.anim_dir = -1.0;
        self.selection = None;
        self.popup = None;
        self.dirty = true;
        self.last_activity = now_ts();
        if self.doc.is_pdf()
            && let Some(state) = &mut self.pdf
        {
            state.pan = Vec2::ZERO;
        }
    }

    pub fn run_search(&mut self) {
        self.search.results.clear();
        let query = self.search.query.trim().to_string();
        if query.chars().count() < 2 {
            return;
        }
        let needle = query.to_lowercase();
        'chapters: for (ci, chapter) in self.doc.chapters.iter().enumerate() {
            for (bi, block) in chapter.blocks.iter().enumerate() {
                let text = block.text();
                let lower = text.to_lowercase();
                let mut from = 0usize;
                while let Some(relative) = lower[from..].find(&needle) {
                    let byte_pos = from + relative;
                    let char_offset = text
                        .get(..byte_pos)
                        .map(|prefix| prefix.chars().count())
                        .unwrap_or(0);
                    self.search.results.push(SearchHit {
                        chapter: ci,
                        block: bi,
                        offset: char_offset,
                        chapter_title: if self.doc.is_pdf() {
                            format!("Page {}", ci + 1)
                        } else if chapter.title.is_empty() {
                            format!("Chapter {}", ci + 1)
                        } else {
                            chapter.title.clone()
                        },
                        snippet: snippet(&text, char_offset, needle.chars().count()),
                    });
                    if self.search.results.len() >= 250 {
                        break 'chapters;
                    }
                    from = byte_pos + needle.len().max(1);
                    if from >= lower.len() {
                        break;
                    }
                }
            }
        }
    }

    pub fn go_to_hit(&mut self, hit: &SearchHit) {
        self.go_to(Locator::new(hit.chapter, hit.block, hit.offset));
        self.search.open = false;
    }

    pub fn reload_annotations(&mut self, store: &Store) {
        if let Ok(items) = store.list_highlights(self.book_id) {
            self.highlights = items;
        }
        if let Ok(items) = store.list_bookmarks(self.book_id) {
            self.bookmarks = items;
        }
        if let Ok(colors) = store.recent_colors(self.color_limit) {
            self.colors = colors;
        }
    }

    pub fn set_notice(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), 2.6));
    }

    /// Dismiss any transient text selection and highlight popup.
    pub fn popup_clear(&mut self) {
        self.selection = None;
        self.popup = None;
        self.pending_note.clear();
    }

    /// Save progress when it changed and roll idle reading into sessions.
    /// Writes are debounced so scrolling does not hit SQLite every frame.
    pub fn flush(&mut self, store: &Store) {
        let idle = now_ts() - self.last_activity;
        if idle > 900 && self.session_seconds > 60 {
            self.session_data_changed |= self.close_session(store);
        }
        if self.dirty {
            let now = now_ts();
            let since = *self.dirty_since.get_or_insert(now);
            if now.saturating_sub(since) >= 1 {
                let locator = self.current_locator();
                let page = self.doc.estimated_page(locator);
                let _ = store.save_progress(self.book_id, locator, page, self.progress());
                self.last_saved_page = page;
                self.session_seconds = (now - self.session_started).max(0);
                self.dirty = false;
                self.dirty_since = None;
            }
        }
    }

    pub fn close(&mut self, store: &Store) -> bool {
        let changed = self.close_session(store) || self.session_data_changed;
        self.session_data_changed = false;
        let locator = self.current_locator();
        let _ = store.save_progress(
            self.book_id,
            locator,
            self.doc.estimated_page(locator),
            self.progress(),
        );
        self.dirty = false;
        self.dirty_since = None;
        changed
    }

    fn close_session(&mut self, store: &Store) -> bool {
        let now = now_ts();
        let seconds = (now - self.session_started).clamp(0, 4 * 3600);
        let end_page = self.current_page();
        let recorded = if seconds >= 5 {
            if store
                .add_session(
                    self.book_id,
                    self.session_started,
                    now,
                    self.session_start_page,
                    end_page,
                    seconds,
                )
                .is_ok()
            {
                self.total_read_seconds += seconds;
                true
            } else {
                false
            }
        } else {
            false
        };
        self.session_started = now;
        self.session_start_page = end_page;
        self.session_seconds = 0;
        recorded
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        settings: &Settings,
        families: &Families,
        palette: &Palette,
        store: &Store,
    ) {
        let ctx = ui.ctx().clone();
        let dt = ctx.input(|input| input.stable_dt).min(0.1);

        self.visible_images.clear();
        self.poll_image_jobs(&ctx);

        if self.notice.as_ref().map(|(_, t)| *t).unwrap_or(0.0) > 0.0 {
            if let Some((_, timer)) = &mut self.notice {
                *timer -= dt as f64;
                if *timer <= 0.0 {
                    self.notice = None;
                }
            }
            ctx.request_repaint();
        }

        // Switching modes should keep the current reading position instead of
        // resetting to the top of the chapter.
        if settings.reading_mode != self.mode {
            let locator = self.current_locator();
            self.mode = settings.reading_mode;
            self.pending_locator = Some(locator);
            self.pending_last_page = false;
            self.layout = None;
            self.page = 0;
            self.scroll_offset = 0.0;
            self.scroll_target = 0.0;
            self.selection = None;
            self.popup = None;
            self.wheel_accum = 0.0;
        }

        if self.page_anim > 0.0 {
            self.page_anim = (self.page_anim - dt * 6.0).max(0.0);
            ctx.request_repaint();
        }

        let available = ui.max_rect();
        if available.width() < 320.0 || available.height() < 260.0 {
            ui.centered_and_justified(|ui| {
                ui.label("Make the window a little larger to read.");
            });
            return;
        }

        self.color_limit = settings.color_history_limit();
        if self.doc.is_pdf() {
            self.show_pdf(ui, settings, palette, &ctx, available);
        } else {
            match self.mode {
                ReadingMode::Paged => {
                    self.show_paged(ui, settings, families, palette, &ctx, available);
                }
                ReadingMode::Scroll => {
                    self.show_scroll(ui, settings, families, palette, &ctx, available);
                }
            }
            self.retain_visible_images();
        }

        if let Some((text, _)) = &self.notice {
            let pos = Pos2::new(available.center().x, available.top() + 10.0);
            ui.painter().text(
                pos,
                Align2::CENTER_TOP,
                text,
                FontId::new(12.0, FontFamily::Proportional),
                palette.accent,
            );
        }

        self.highlight_popup(&ctx, palette, store);
        self.handle_keys(&ctx);
        if self.dirty {
            // Wake up again when the debounce window has passed so progress is
            // persisted while the user is idle.
            ctx.request_repaint_after(std::time::Duration::from_millis(700));
        }
        self.flush(store);
    }

    fn show_paged(
        &mut self,
        ui: &mut egui::Ui,
        settings: &Settings,
        families: &Families,
        palette: &Palette,
        ctx: &egui::Context,
        area: Rect,
    ) {
        let margin = (settings.page_padding * 0.55).clamp(16.0, 64.0);
        let content = Rect::from_min_max(
            Pos2::new(area.left() + margin, area.top() + 14.0),
            Pos2::new(area.right() - margin, area.bottom() - 16.0),
        );
        if content.width() < 220.0 || content.height() < 120.0 {
            return;
        }

        let columns = settings.reader_columns(content.width());
        self.columns = columns;
        let gap = if columns == 2 {
            (content.width() * 0.035).clamp(22.0, 60.0)
        } else {
            0.0
        };
        let spread_max = if columns == 2 { 1700.0 } else { 1000.0 };
        let spread_width = content.width().min(spread_max);
        let left = content.center().x - spread_width * 0.5;
        let column_width = if columns == 2 {
            (spread_width - gap) / 2.0
        } else {
            spread_width
        };
        self.viewport_height = content.height();

        self.ensure_layout(
            ctx,
            column_width,
            content.height(),
            settings,
            families,
            palette,
        );
        let Some(layout) = self.layout.clone() else {
            return;
        };
        let pages = layout.pages.len().max(1);
        if self.page >= pages {
            self.page = pages - 1;
        }
        if columns > 1 {
            // Keep a spread aligned so the previous/next step is predictable
            // even after jumping to a search hit or bookmark.
            self.page -= self.page % columns;
        }

        let slide = self.page_anim * self.page_anim * self.anim_dir * 16.0;
        let mut turn = 0;
        let mut clear = false;
        let mut right_column_used = false;

        for index in 0..columns {
            let page_index = self.page + index;
            let Some(span) = layout.pages.get(page_index).copied() else {
                break;
            };
            if index > 0 {
                right_column_used = true;
            }
            let column_left = left + index as f32 * (column_width + gap);
            let rect = Rect::from_min_size(
                Pos2::new(column_left, content.top()),
                Vec2::new(column_width, content.height()),
            );
            let page_top = layout
                .galley
                .rows
                .get(span.first_row)
                .map(|row| row.pos.y)
                .unwrap_or(0.0);
            let origin = Pos2::new(rect.left(), rect.top() - page_top + slide);
            // Clicks near the window edge should still turn the page, so the
            // interaction area reaches the reader edge instead of stopping at
            // the text column.
            let interaction = if columns == 1 {
                Rect::from_min_max(
                    Pos2::new(area.left(), rect.top()),
                    Pos2::new(area.right(), rect.bottom()),
                )
            } else if index == 0 {
                Rect::from_min_max(
                    Pos2::new(area.left(), rect.top()),
                    Pos2::new(content.center().x, rect.bottom()),
                )
            } else {
                Rect::from_min_max(
                    Pos2::new(content.center().x, rect.top()),
                    Pos2::new(area.right(), rect.bottom()),
                )
            };
            let response = ui.interact(
                interaction,
                ui.scope_id().with(("folio-page", page_index)),
                Sense::click_and_drag(),
            );
            self.handle_drag(ctx, &response, &layout, origin);
            if response.clicked()
                && let Some(pos) = response.interact_pointer_pos()
            {
                let relative = (pos.x - content.left()) / content.width().max(1.0);
                if relative < 0.24 {
                    turn = -1;
                } else if relative > 0.76 {
                    turn = 1;
                } else {
                    clear = true;
                }
            }

            let clip_rect = page_clip_rect(rect, &layout, origin, span, settings.page_preview);
            let clip = ui.painter().with_clip_rect(clip_rect);
            let rows = span.first_row..span.last_row;
            self.paint_selection(&clip, &layout, origin, rows.clone());
            self.paint_highlights(&clip, &layout, origin, rows.clone(), palette);
            self.paint_images(ctx, &clip, &layout, origin, rect, palette);
            clip.galley(origin, layout.galley.clone(), palette.text);
            if !response.dragged() {
                self.show_note_tooltip(ctx, ui, &layout, origin, rect);
            }
        }

        // The last page of a chapter can leave the right column empty. Clicking
        // that empty half should still advance to the next chapter.
        if columns > 1 && !right_column_used && layout.pages.get(self.page).is_some() {
            let zone = Rect::from_min_max(
                Pos2::new(content.center().x, content.top()),
                Pos2::new(area.right(), content.bottom()),
            );
            let response = ui.interact(
                zone,
                ui.scope_id().with("folio-next-column"),
                Sense::click(),
            );
            if response.clicked() {
                turn = 1;
            }
        }

        if clear {
            self.selection = None;
            self.popup = None;
        }

        // Wheel turns pages. The raw delta is accumulated so trackpads do not
        // skip several pages at once, and a short cooldown keeps it calm.
        let hovered = ctx
            .input(|input| input.pointer.hover_pos())
            .is_some_and(|pos| area.contains(pos));
        if hovered {
            let (delta, now) = ctx.input(|input| (input.smooth_scroll_delta.y, input.time));
            self.wheel_accum += delta;
            if self.wheel_accum.abs() >= 30.0 && now - self.last_wheel_turn > 0.10 {
                let direction = if self.wheel_accum < 0.0 { 1 } else { -1 };
                self.wheel_accum = 0.0;
                self.last_wheel_turn = now;
                if turn == 0 {
                    turn = direction;
                }
            }
        } else {
            self.wheel_accum = 0.0;
        }

        if turn != 0 {
            self.turn_page(turn);
            ctx.request_repaint();
        }
    }

    fn show_scroll(
        &mut self,
        ui: &mut egui::Ui,
        settings: &Settings,
        families: &Families,
        palette: &Palette,
        ctx: &egui::Context,
        area: Rect,
    ) {
        let margin = (settings.page_padding * 0.5).clamp(14.0, 56.0);
        let max_width = settings.page_width.clamp(420.0, 1000.0);
        let column_width = (area.width() - margin * 2.0).clamp(240.0, max_width);
        let left = area.center().x - column_width * 0.5;
        let text_rect = Rect::from_min_max(
            Pos2::new(left, area.top() + 14.0),
            Pos2::new(left + column_width, area.bottom() - 16.0),
        );
        self.viewport_height = text_rect.height();
        self.columns = 1;

        self.ensure_layout(
            ctx,
            column_width,
            text_rect.height(),
            settings,
            families,
            palette,
        );
        let Some(layout) = self.layout.clone() else {
            return;
        };

        let hovered = ctx
            .input(|input| input.pointer.hover_pos())
            .is_some_and(|pos| text_rect.contains(pos));
        if hovered {
            let delta = ctx.input(|input| input.smooth_scroll_delta.y);
            if delta != 0.0 {
                self.scroll_target =
                    (self.scroll_target - delta).clamp(0.0, self.max_scroll.max(0.0));
                self.last_activity = now_ts();
                self.dirty = true;
            }
        }
        self.step_scroll(ctx);

        let mut next_chapter_now = false;
        let scroll = egui::ScrollArea::vertical()
            .id_salt(("folio-reader-scroll", self.chapter))
            .scroll_source(egui::scroll_area::ScrollSource::NONE)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, false])
            .max_height(text_rect.height())
            .vertical_scroll_offset(self.scroll_offset);
        let output = ui
            .scope_builder(
                egui::UiBuilder::new()
                    .max_rect(text_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
                |ui| {
                    ui.set_clip_rect(text_rect);
                    scroll.show(ui, |ui| {
                        ui.set_width(column_width);
                        let size = Vec2::new(column_width, layout.galley.size().y.max(1.0));
                        let (rect, response) =
                            ui.allocate_exact_size(size, Sense::click_and_drag());
                        let origin = rect.min;
                        self.handle_drag(ctx, &response, &layout, origin);
                        if response.clicked() {
                            self.selection = None;
                            self.popup = None;
                        }

                        let clip = ui.painter().with_clip_rect(text_rect);
                        let rows = 0..layout.galley.rows.len();
                        self.paint_selection(&clip, &layout, origin, rows.clone());
                        self.paint_highlights(&clip, &layout, origin, rows.clone(), palette);
                        self.paint_images(ctx, &clip, &layout, origin, text_rect, palette);
                        clip.galley(origin, layout.galley.clone(), palette.text);
                        self.show_note_tooltip(ctx, ui, &layout, origin, text_rect);

                        ui.add_space(28.0);
                        ui.vertical_centered(|ui| {
                            if self.chapter + 1 < self.doc.chapters.len() {
                                let button = egui::Button::new(
                                    RichText::new("Next chapter  ›")
                                        .size(12.5)
                                        .color(palette.muted),
                                )
                                .frame(false);
                                if ui.add(button).clicked() {
                                    next_chapter_now = true;
                                }
                            } else {
                                ui.label(RichText::new("The end").size(12.0).color(palette.faint));
                            }
                        });
                        ui.add_space(22.0);
                    })
                },
            )
            .inner;

        self.max_scroll = (output.content_size.y - output.inner_rect.height()).max(0.0);
        self.scroll_target = self.scroll_target.clamp(0.0, self.max_scroll);
        self.scroll_offset = self.scroll_offset.clamp(0.0, self.max_scroll);

        if next_chapter_now {
            self.next_chapter();
            ctx.request_repaint();
        }
    }

    /// PDF page view: one rasterized page at a time, with fit-page zoom and
    /// panning when the page is larger than the window.
    fn show_pdf(
        &mut self,
        ui: &mut egui::Ui,
        settings: &Settings,
        palette: &Palette,
        ctx: &egui::Context,
        area: Rect,
    ) {
        self.poll_pdf_jobs(ctx);
        let Some(info) = self.doc.pdf.clone() else {
            return;
        };
        let page = self.chapter.min(info.page_count.saturating_sub(1));
        self.chapter = page;
        self.pending_locator = Some(Locator::new(page, 0, 0));
        self.columns = 1;
        self.viewport_height = area.height();

        let margin = (settings.page_padding * 0.35).clamp(10.0, 36.0);
        let viewport = Rect::from_min_max(
            Pos2::new(area.left() + margin, area.top() + margin * 0.6),
            Pos2::new(area.right() - margin, area.bottom() - margin * 0.7),
        );
        if viewport.width() < 80.0 || viewport.height() < 80.0 {
            return;
        }

        let (page_width, page_height) = info.page_size(page);
        let fit_scale = (viewport.width() / page_width)
            .min(viewport.height() / page_height)
            .max(0.0001);
        let pointer_scale = ctx.pixels_per_point();

        // Dragging pans a zoomed page. It is clamped after input handling so a
        // drag cannot push the page completely out of view.
        let response = ui.interact(
            area,
            ui.scope_id().with(("folio-pdf-page", page)),
            Sense::click_and_drag(),
        );
        if response.dragged() {
            let delta = response.drag_delta();
            if let Some(state) = &mut self.pdf {
                state.pan += delta;
            }
            self.last_activity = now_ts();
        }

        let mut turn = 0;
        let hovered = ctx
            .input(|input| input.pointer.hover_pos())
            .is_some_and(|pos| area.contains(pos));
        if hovered {
            // egui turns Ctrl/⌘ + wheel into a zoom factor and zeroes the scroll
            // delta, so this is the only reliable way to see the gesture.
            let (dx, dy, zoom_delta, now) = ctx.input(|input| {
                (
                    input.smooth_scroll_delta.x,
                    input.smooth_scroll_delta.y,
                    input.zoom_delta(),
                    input.time,
                )
            });
            if (zoom_delta - 1.0).abs() > 0.0001 {
                self.zoom_pdf_by(zoom_delta);
                self.wheel_accum = 0.0;
                self.last_wheel_turn = now;
            } else {
                let zoom = self
                    .pdf
                    .as_ref()
                    .map(|state| state.zoom)
                    .unwrap_or(PDF_ZOOM_MIN);
                let display = Vec2::new(
                    page_width * fit_scale * zoom,
                    page_height * fit_scale * zoom,
                );
                let overflow_x = (display.x - viewport.width()).max(0.0);
                let overflow_y = (display.y - viewport.height()).max(0.0);
                if overflow_x > 0.5 || overflow_y > 0.5 {
                    if dx != 0.0 || dy != 0.0 {
                        if let Some(state) = &mut self.pdf {
                            state.pan += Vec2::new(dx, dy);
                        }
                        self.last_activity = now_ts();
                    }
                    self.wheel_accum = 0.0;
                } else {
                    self.wheel_accum += dy;
                    if self.wheel_accum.abs() >= 30.0 && now - self.last_wheel_turn > 0.10 {
                        turn = if self.wheel_accum < 0.0 { 1 } else { -1 };
                        self.wheel_accum = 0.0;
                        self.last_wheel_turn = now;
                    }
                }
            }
        } else {
            self.wheel_accum = 0.0;
        }

        if turn == 0
            && response.clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            let relative = (pos.x - area.left()) / area.width().max(1.0);
            if relative < 0.22 {
                turn = -1;
            } else if relative > 0.78 {
                turn = 1;
            }
        }

        // Read the state again because wheel zooming or panning may have
        // changed it, then clamp the page so its edges cannot leave a gap.
        let (zoom, pan) = self
            .pdf
            .as_ref()
            .map(|state| (state.zoom, state.pan))
            .unwrap_or((PDF_ZOOM_MIN, Vec2::ZERO));
        let display_scale = fit_scale * zoom;
        let display_size = Vec2::new(page_width * display_scale, page_height * display_scale);
        let limit = Vec2::new(
            ((display_size.x - viewport.width()) * 0.5).max(0.0),
            ((display_size.y - viewport.height()) * 0.5).max(0.0),
        );
        let pan = Vec2::new(
            pan.x.clamp(-limit.x, limit.x),
            pan.y.clamp(-limit.y, limit.y),
        );
        if let Some(state) = &mut self.pdf {
            state.pan = pan;
        }

        let (target_width, target_height) =
            pdf_render_target(page_width, page_height, display_scale, pointer_scale);
        self.request_pdf_render(ctx, page, target_width, target_height);

        let texture = self
            .pdf
            .as_ref()
            .and_then(|state| state.textures.get(&page))
            .map(|texture| texture.texture.id());
        let loading = self
            .pdf
            .as_ref()
            .is_some_and(|state| matches!(state.source, PdfSource::Loading(_)));
        let source_error = self.pdf.as_ref().and_then(|state| match &state.source {
            PdfSource::Failed(error) => Some(error.clone()),
            _ => None,
        });
        let render_error = self.pdf.as_ref().and_then(|state| state.error.clone());
        let rendering = self.pdf.as_ref().is_some_and(|state| state.job.is_some());

        let painter = ui.painter().with_clip_rect(viewport);
        let page_rect = Rect::from_center_size(viewport.center() + pan, display_size);
        painter.rect_filled(page_rect.expand(2.0), 3.0, palette.shadow);
        painter.rect_filled(page_rect, 2.0, Color32::WHITE);
        if let Some(id) = texture {
            painter.image(
                id,
                page_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            let fallback = if loading {
                "Loading PDF…"
            } else if rendering {
                "Rendering page…"
            } else {
                "Preparing page…"
            };
            let message = source_error
                .as_deref()
                .or(render_error.as_deref())
                .unwrap_or(fallback);
            painter.text(
                viewport.center(),
                Align2::CENTER_CENTER,
                crate::util::truncate(message, 70),
                FontId::new(12.5, FontFamily::Proportional),
                palette.muted,
            );
        }

        if turn != 0 {
            self.turn_page(turn);
            ctx.request_repaint();
        }
    }

    /// Upload finished PDF renders and keep only a few page textures around.
    fn poll_pdf_jobs(&mut self, ctx: &egui::Context) {
        let current = self.chapter;
        let Some(state) = &mut self.pdf else {
            return;
        };

        let mut loaded = None;
        if let PdfSource::Loading(receiver) = &state.source {
            match receiver.try_recv() {
                Ok(result) => loaded = Some(result),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    loaded = Some(Err("Could not open this PDF".to_string()));
                }
            }
        }
        if let Some(result) = loaded {
            match result {
                Ok(pdf) => state.source = PdfSource::Ready(pdf),
                Err(error) => {
                    state.error = Some(error.clone());
                    state.source = PdfSource::Failed(error);
                }
            }
        }

        state
            .retired_jobs
            .retain(|receiver| matches!(receiver.try_recv(), Err(TryRecvError::Empty)));

        let mut finished = None;
        if let Some(job) = &state.job {
            match job.receiver.try_recv() {
                Ok(rendered) => {
                    finished = Some((
                        job.page,
                        job.target_width,
                        rendered,
                        job.cancel.load(Ordering::Relaxed),
                    ));
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    finished = Some((
                        job.page,
                        job.target_width,
                        None,
                        job.cancel.load(Ordering::Relaxed),
                    ));
                }
            }
        }
        if let Some((page, target_width, rendered, cancelled)) = finished {
            state.job = None;
            if !cancelled {
                match rendered {
                    Some(rendered) => {
                        if rendered.width > 0 && rendered.height > 0 {
                            let image = egui::ColorImage::from_rgba_premultiplied(
                                [rendered.width, rendered.height],
                                &rendered.pixels,
                            );
                            let texture = ctx.load_texture(
                                format!(
                                    "folio-pdf-{}-{page}-{}x{}",
                                    self.book_id, rendered.width, rendered.height
                                ),
                                image,
                                egui::TextureOptions::LINEAR,
                            );
                            state.textures.insert(
                                page,
                                PdfTexture {
                                    pixel_width: rendered.width as u32,
                                    texture,
                                },
                            );
                            state.error = None;
                            state.error_page = None;
                        }
                    }
                    None => {
                        if page == current {
                            state.error = Some("Could not render this page".to_string());
                        }
                        state.error_page = Some((page, target_width));
                    }
                }
            }
        }

        state.textures.retain(|page, _| page.abs_diff(current) <= 1);
        while state.textures.len() > PDF_MAX_TEXTURES {
            if let Some((&far, _)) = state
                .textures
                .iter()
                .max_by_key(|(page, _)| (*page).abs_diff(current))
            {
                state.textures.remove(&far);
            }
        }

        if matches!(state.source, PdfSource::Loading(_))
            || state.job.is_some()
            || !state.retired_jobs.is_empty()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
        }
    }

    /// Start a render for the visible page unless an adequate texture or job
    /// already exists. Old jobs are retired first so they can finish without
    /// competing with the new page for CPU.
    fn request_pdf_render(
        &mut self,
        ctx: &egui::Context,
        page: usize,
        target_width: u32,
        target_height: u32,
    ) {
        let Some(state) = &mut self.pdf else {
            return;
        };
        if state.error_page == Some((page, target_width)) {
            return;
        }
        let pdf = match &state.source {
            PdfSource::Ready(pdf) => Arc::clone(pdf),
            _ => return,
        };
        if state
            .textures
            .get(&page)
            .is_some_and(|texture| pdf_render_is_usable(texture.pixel_width, target_width))
        {
            return;
        }
        if let Some(job) = &state.job
            && job.page == page
            && pdf_render_is_usable(job.target_width, target_width)
        {
            return;
        }

        if let Some(job) = state.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
            state.retired_jobs.push(job.receiver);
        }
        // Let earlier renders finish first instead of piling up threads during
        // fast page turns or repeated zoom steps.
        if !state.retired_jobs.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, receiver) = mpsc::channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("folio-pdf-render".into())
            .spawn(move || {
                let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    pdfdoc::render_page(&pdf, page, target_width, target_height, &worker_cancel)
                }))
                .ok()
                .flatten();
                let _ = sender.send(rendered);
                repaint.request_repaint();
            })
            .is_ok();
        if spawned {
            state.job = Some(PdfRenderJob {
                page,
                target_width,
                receiver,
                cancel,
            });
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        } else {
            let message = "Could not start the page renderer".to_string();
            state.error = Some(message);
            state.error_page = Some((page, target_width));
        }
    }

    /// Scale the current PDF zoom by `factor`, clamping to the allowed range and
    /// keeping the pan proportional so the visible part of the page stays put.
    fn zoom_pdf_by(&mut self, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let Some(state) = &mut self.pdf else {
            return;
        };
        let zoom = (state.zoom * factor).clamp(PDF_ZOOM_MIN, PDF_ZOOM_MAX);
        if (zoom - state.zoom).abs() > 0.001 {
            let ratio = zoom / state.zoom;
            state.pan *= ratio;
            state.zoom = zoom;
            state.error = None;
            state.error_page = None;
            self.last_activity = now_ts();
        }
    }

    fn adjust_pdf_zoom(&mut self, direction: f32) {
        let factor = if direction > 0.0 { 1.15 } else { 1.0 / 1.15 };
        self.zoom_pdf_by(factor);
    }

    pub fn pdf_zoom_in(&mut self) {
        self.adjust_pdf_zoom(1.0);
    }

    pub fn pdf_zoom_out(&mut self) {
        self.adjust_pdf_zoom(-1.0);
    }

    pub fn pdf_fit_page(&mut self) {
        if let Some(state) = &mut self.pdf {
            state.zoom = PDF_ZOOM_MIN;
            state.pan = Vec2::ZERO;
            state.error = None;
            state.error_page = None;
        }
    }

    pub fn pdf_zoom_percent(&self) -> Option<f32> {
        if !self.doc.is_pdf() {
            return None;
        }
        self.pdf.as_ref().map(|state| state.zoom * 100.0)
    }

    /// Ease the rendered offset toward the requested target. This is what makes
    /// wheel and keyboard scrolling feel soft instead of stepping.
    fn step_scroll(&mut self, ctx: &egui::Context) {
        let diff = self.scroll_target - self.scroll_offset;
        if diff.abs() > 0.25 {
            let dt = ctx.input(|input| input.stable_dt).min(0.1);
            let factor = 1.0 - (-dt * 16.0).exp();
            self.scroll_offset += diff * factor;
            self.dirty = true;
            self.last_activity = now_ts();
            ctx.request_repaint();
        } else {
            self.scroll_offset = self.scroll_target;
        }
    }

    fn handle_drag(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        layout: &Layout,
        origin: Pos2,
    ) {
        if !ctx.input(|input| input.events.is_empty()) {
            self.last_activity = now_ts();
        }

        let pointer = response.interact_pointer_pos();
        if response.drag_started()
            && let Some(pos) = pointer
        {
            let char = self.char_at_pos(layout, origin, pos);
            self.selection = Some(Selection {
                start: char,
                end: char,
            });
            self.popup = None;
        }
        if response.dragged()
            && let Some(pos) = pointer
        {
            let end = self.char_at_pos(layout, origin, pos);
            if let Some(selection) = &mut self.selection {
                selection.end = end;
            }
        }
        if response.drag_stopped() {
            let has_selection = self
                .selection
                .map(|selection| !selection.is_empty())
                .unwrap_or(false);
            if has_selection {
                self.popup = response
                    .interact_pointer_pos()
                    .or_else(|| ctx.input(|input| input.pointer.hover_pos()));
                self.pending_note.clear();
            } else {
                self.selection = None;
            }
        }
    }

    fn ensure_layout(
        &mut self,
        ctx: &egui::Context,
        width: f32,
        height: f32,
        settings: &Settings,
        families: &Families,
        palette: &Palette,
    ) {
        let font_key = font_key(families, settings);
        let palette_key = palette_key(palette);
        let reusable = self.layout.as_ref().is_some_and(|layout| {
            layout.chapter == self.chapter
                && (layout.width - width).abs() < 0.5
                && (layout.height - height).abs() < 0.5
                && (layout.font_size - settings.body_size()).abs() < 0.01
                && (layout.line_spacing - settings.line_spacing).abs() < 0.001
                && layout.font_key == font_key
                && layout.palette_key == palette_key
        });
        if reusable {
            return;
        }

        // Remember the reading position before the galley is replaced. A
        // window resize or a mode switch must not lose the reader's place.
        let anchor = self.current_locator();

        // Read image header dimensions before borrowing the chapter: the
        // dimensions cache lives on `self` and needs a mutable borrow.
        let image_keys: Vec<String> = self
            .doc
            .chapters
            .get(self.chapter)
            .map(|chapter| {
                chapter
                    .blocks
                    .iter()
                    .filter_map(|block| match &block.kind {
                        BlockKind::Image(key) => Some(key.clone()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let image_dims: Vec<Option<(u32, u32)>> =
            image_keys.iter().map(|key| self.image_dims(key)).collect();
        let mut image_dims = image_dims.into_iter();

        // Lay the chapter out straight from the document; no clone and no
        // throwaway layout string are needed.
        let chapter = self.doc.chapters.get(self.chapter);
        let title = chapter
            .map(|chapter| chapter.title.clone())
            .unwrap_or_default();
        let ranges = chapter
            .map(|chapter| crate::model::chapter_block_ranges(chapter, "\n\n"))
            .unwrap_or_default();
        let show_title = !title.is_empty()
            && !chapter.is_some_and(|chapter| {
                chapter.blocks.first().is_some_and(|block| {
                    matches!(block.kind, BlockKind::Heading(1..=3))
                        && block.text().trim().eq_ignore_ascii_case(title.trim())
                })
            });

        let mut job = LayoutJob::default();
        job.wrap.max_width = width;
        job.wrap.break_anywhere = false;

        let body = settings.body_size();
        let spacing = settings.line_spacing.clamp(1.0, 3.0);
        let image_max_height = (height * 0.62).max(body * 2.0);
        let pixels_per_point = ctx.pixels_per_point();
        let mut prefix = 0usize;
        if show_title {
            let format = TextFormat {
                font_id: FontId::new(body * 1.55, families.bold.clone()),
                color: palette.text,
                line_height: Some(body * 1.55 * 1.24),
                ..Default::default()
            };
            let text = format!("{title}\n\n");
            job.append(&text, 0.0, format);
            prefix = text.chars().count();
        }

        let mut image_sizes: Vec<(usize, String, Vec2)> = Vec::new();
        if let Some(chapter) = chapter {
            for (index, block) in chapter.blocks.iter().enumerate() {
                // With a title the layout prefix already ends in "\n\n", so the
                // first block starts exactly at `prefix`; adding another separator
                // here would shift every block-0 offset by two characters.
                if index > 0 {
                    let sep = TextFormat {
                        font_id: FontId::new(body, families.regular.clone()),
                        color: palette.text,
                        line_height: Some(body * spacing),
                        ..Default::default()
                    };
                    job.append("\n\n", 0.0, sep);
                }
                let image_size = if let BlockKind::Image(_key) = &block.kind {
                    // Read the size from the image header only. Decoding happens
                    // in the background for images that are actually on screen.
                    image_dims
                        .next()
                        .flatten()
                        .map(|dims| fit_image(dims, pixels_per_point, width, image_max_height))
                } else {
                    None
                };
                let placed = append_block(
                    &mut job, block, body, spacing, families, palette, image_size,
                );
                if let (Some(size), BlockKind::Image(key)) = (placed, &block.kind) {
                    image_sizes.push((index, key.clone(), size));
                }
            }
        }

        let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
        let pages = paginate(&galley, height);
        let links = chapter.map(collect_links).unwrap_or_default();
        let images = image_sizes
            .into_iter()
            .filter_map(|(index, key, size)| {
                let range = ranges.get(index)?;
                let row = row_of_char(&galley, prefix + range.start)?;
                Some(ImagePlacement {
                    key,
                    row,
                    width: size.x,
                    height: size.y,
                })
            })
            .collect();
        let layout = Layout {
            galley,
            pages,
            ranges,
            links,
            images,
            prefix,
            width,
            height,
            font_size: settings.body_size(),
            line_spacing: settings.line_spacing,
            font_key,
            palette_key,
            chapter: self.chapter,
        };

        // Keys referenced by the new chapter are the only ones worth keeping.
        let used: HashSet<&str> = chapter
            .map(|chapter| {
                chapter
                    .blocks
                    .iter()
                    .filter_map(|block| match &block.kind {
                        BlockKind::Image(key) => Some(key.as_str()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let target_char = if let Some(locator) = self.pending_locator.take() {
            char_of(&layout, locator)
        } else if self.pending_last_page {
            layout.pages.last().map(|page| page.start_char).unwrap_or(0)
        } else {
            char_of(&layout, anchor)
        };

        self.page = page_of_char(&layout, target_char);
        let target_locator = self.locator_from_char(&layout, target_char);
        self.scroll_target = scroll_for_locator(&layout, target_locator);
        self.scroll_offset = self.scroll_target;
        self.layout = Some(Arc::new(layout));
        self.pending_last_page = false;

        // Keep decoded illustrations for the open chapter only, so a book with
        // hundreds of figures cannot exhaust GPU memory as it is read through.
        self.image_textures
            .retain(|key, _| used.contains(key.as_str()));
        // Cancel any decode that belongs to the previous chapter; its result
        // would only be evicted later anyway.
        self.image_jobs.retain(|key, job| {
            let keep = used.contains(key.as_str());
            if !keep {
                job.cancel.store(true, Ordering::Relaxed);
            }
            keep
        });

        if self.session_start_page == 1 {
            self.session_start_page = self.doc.estimated_page(target_locator);
        }
    }

    /// Pixel dimensions read from the image header, without decoding pixels.
    /// The result is cached, including failures, so layout stays cheap.
    fn image_dims(&mut self, key: &str) -> Option<(u32, u32)> {
        if let Some(cached) = self.image_dims.get(key) {
            return *cached;
        }
        let dims = self.doc.images.get(key).and_then(|bytes| {
            image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .ok()?
                .into_dimensions()
                .ok()
        });
        self.image_dims.insert(key.to_string(), dims);
        dims
    }

    /// Start a background decode for an illustration that is about to be
    /// painted. At most [`MAX_IMAGE_JOBS`] run at once; the rest wait until the
    /// visible page changes.
    fn request_image(&mut self, ctx: &egui::Context, key: &str, target: Vec2) {
        if self.image_textures.contains_key(key) || self.image_jobs.contains_key(key) {
            return;
        }
        if self.image_jobs.len() >= MAX_IMAGE_JOBS {
            return;
        }
        let Some(bytes) = self.doc.images.get(key).cloned() else {
            self.image_textures.insert(key.to_string(), None);
            return;
        };
        let target_edge = ((target.x.max(target.y) * ctx.pixels_per_point()).ceil() as u32)
            .clamp(64, IMAGE_TEXTURE_MAX_EDGE);
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let decoded = decode_inline_image_cancellable(&bytes, target_edge, &worker_cancel);
            let _ = sender.send(decoded);
            repaint.request_repaint();
        });
        self.image_jobs
            .insert(key.to_string(), ImageJob { receiver, cancel });
        ctx.request_repaint_after(std::time::Duration::from_millis(40));
    }

    /// Upload finished background decodes. Textures are created on the UI
    /// thread, where the egui context lives.
    fn poll_image_jobs(&mut self, ctx: &egui::Context) {
        let mut finished = Vec::new();
        for (key, job) in &self.image_jobs {
            match job.receiver.try_recv() {
                Ok(decoded) => finished.push((key.clone(), decoded)),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => finished.push((key.clone(), None)),
            }
        }
        for (key, decoded) in finished {
            self.image_jobs.remove(&key);
            let Some(decoded) = decoded else {
                self.image_textures.insert(key, None);
                continue;
            };
            if decoded.width == 0 || decoded.height == 0 {
                self.image_textures.insert(key, None);
                continue;
            }
            let color = egui::ColorImage::from_rgba_unmultiplied(
                [decoded.width, decoded.height],
                &decoded.pixels,
            );
            let texture = ctx.load_texture(
                format!("folio-inline-{}-{key}", self.book_id),
                color,
                egui::TextureOptions::LINEAR,
            );
            self.image_textures.insert(key, Some(texture));
        }
        if !self.image_jobs.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
        }
    }

    /// Drop textures that are no longer on screen. Original bytes stay in the
    /// document, so scrolling back re-decodes the image in the background.
    fn retain_visible_images(&mut self) {
        if self.layout.is_none() {
            return;
        }
        self.image_textures
            .retain(|key, _| self.visible_images.contains(key));
    }

    fn char_at_pos(&self, layout: &Layout, origin: Pos2, pos: Pos2) -> usize {
        let local = Vec2::new(pos.x - origin.x, pos.y - origin.y);
        let cursor: CCursor = layout.galley.cursor_from_pos(local);
        let content_len = layout
            .galley
            .text()
            .chars()
            .count()
            .saturating_sub(layout.prefix);
        cursor
            .index
            .0
            .saturating_sub(layout.prefix)
            .min(content_len)
    }

    fn paint_selection(
        &self,
        painter: &egui::Painter,
        layout: &Layout,
        origin: Pos2,
        rows: Range<usize>,
    ) {
        if let Some(selection) = self.selection
            && !selection.is_empty()
        {
            let (start, end) = selection.ordered();
            let color = Color32::from_rgba_unmultiplied(90, 120, 200, 48);
            paint_char_range(
                painter,
                layout,
                origin,
                rows,
                layout.prefix + start..layout.prefix + end,
                color,
            );
        }
    }

    fn paint_highlights(
        &self,
        painter: &egui::Painter,
        layout: &Layout,
        origin: Pos2,
        rows: Range<usize>,
        palette: &Palette,
    ) {
        for highlight in &self.highlights {
            if highlight.chapter != self.chapter {
                continue;
            }
            let Some(range) = layout.ranges.get(highlight.block) else {
                continue;
            };
            let start = layout.prefix + range.start + highlight.start.min(range.len());
            let end = layout.prefix + range.start + highlight.end.min(range.len());
            if start >= end {
                continue;
            }
            let base = hex_to_color(&highlight.color).unwrap_or(palette.highlight);
            let fill = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), 110);
            paint_char_range(painter, layout, origin, rows.clone(), start..end, fill);
        }
    }

    /// Paint inline illustrations that intersect the visible area. Images are
    /// decoded lazily: a placeholder is drawn until the texture is ready.
    fn paint_images(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        layout: &Layout,
        origin: Pos2,
        viewport: Rect,
        palette: &Palette,
    ) {
        for image in &layout.images {
            let Some(placed) = layout.galley.rows.get(image.row) else {
                continue;
            };
            let x = origin.x + ((layout.width - image.width) * 0.5).max(0.0);
            let centered = ((placed.row.size.y - image.height) * 0.5).max(0.0);
            let rect = Rect::from_min_size(
                Pos2::new(x, origin.y + placed.pos.y + centered),
                Vec2::new(image.width, image.height),
            );
            if !rect.intersects(viewport) {
                continue;
            }
            self.visible_images.insert(image.key.clone());
            let texture = self
                .image_textures
                .get(&image.key)
                .and_then(|texture| texture.as_ref())
                .map(|texture| texture.id());
            if let Some(id) = texture {
                painter.image(
                    id,
                    rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else if !self.image_textures.contains_key(&image.key) {
                let fill = crate::util::mix(palette.surface, palette.text, 0.05);
                painter.rect_filled(rect, 4.0, fill);
                self.request_image(ctx, &image.key, Vec2::new(image.width, image.height));
            }
        }
    }

    /// Show the referenced note when the pointer rests on a `[1]`-style link.
    fn show_note_tooltip(
        &self,
        ctx: &egui::Context,
        ui: &egui::Ui,
        layout: &Layout,
        origin: Pos2,
        area: Rect,
    ) {
        if self
            .selection
            .map(|selection| !selection.is_empty())
            .unwrap_or(false)
        {
            return;
        }
        let Some(pos) = ctx.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        if !area.contains(pos) {
            return;
        }
        let char = self.char_at_pos(layout, origin, pos);
        let Some(link) = layout.link_at(char) else {
            return;
        };
        let id = link.href.trim().trim_start_matches('#');
        let Some(note) = self.doc.notes.get(id) else {
            return;
        };
        let tooltip_id = ui
            .scope_id()
            .with(("folio-note-tooltip", link.start, link.end));
        egui::Tooltip::always_open(
            ctx.clone(),
            ui.layer_id(),
            tooltip_id,
            egui::PopupAnchor::Pointer,
        )
        .at_pointer()
        .gap(10.0)
        .width(340.0)
        .show(|ui| {
            ui.label(
                RichText::new("Note")
                    .size(9.5)
                    .strong()
                    .color(ui.visuals().weak_text_color()),
            );
            ui.label(RichText::new(note).size(12.0));
        });
    }

    fn highlight_popup(&mut self, ctx: &egui::Context, palette: &Palette, store: &Store) {
        let Some(pos) = self.popup else {
            return;
        };
        if self
            .selection
            .map(|selection| selection.is_empty())
            .unwrap_or(true)
        {
            self.popup = None;
            return;
        }
        let mut close = false;
        let mut chosen: Option<String> = None;
        let area = egui::Area::new(Id::unique("folio-highlight-popup"))
            .order(Order::Foreground)
            .fixed_pos(pos + Vec2::new(8.0, 8.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(palette.surface)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(12)
                    .inner_margin(10)
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 4],
                        blur: 16,
                        spread: 0,
                        color: palette.shadow,
                    })
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Base colours")
                                .size(10.0)
                                .color(palette.faint),
                        );
                        ui.horizontal_wrapped(|ui| {
                            for color in crate::theme::default_colors() {
                                if color_swatch(ui, &color, palette) {
                                    chosen = Some(color);
                                }
                            }
                        });
                        if !self.colors.is_empty() {
                            ui.add_space(3.0);
                            ui.label(
                                RichText::new("Your colours")
                                    .size(10.0)
                                    .color(palette.faint),
                            );
                            // Separate, scrollable panel for the persisted
                            // custom-colour history. Base colours stay above.
                            egui::ScrollArea::vertical()
                                .id_salt("folio-popup-colors")
                                .max_height(64.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        for color in &self.colors {
                                            if color_swatch(ui, color, palette) {
                                                chosen = Some(color.clone());
                                            }
                                        }
                                    });
                                });
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Custom colour")
                                .size(10.0)
                                .color(palette.faint),
                        );
                        ui.horizontal(|ui| {
                            if ui.color_edit_button_srgb(&mut self.popup_rgb).changed() {
                                self.popup_hex = format!(
                                    "#{:02X}{:02X}{:02X}",
                                    self.popup_rgb[0], self.popup_rgb[1], self.popup_rgb[2]
                                );
                            }
                            let response = ui.add(
                                egui::TextEdit::singleline(&mut self.popup_hex)
                                    .desired_width(82.0)
                                    .hint_text("#RRGGBB"),
                            );
                            if response.changed()
                                && let Some(color) = hex_to_color(&self.popup_hex)
                            {
                                self.popup_rgb = [color.r(), color.g(), color.b()];
                            }
                            if ui.button("Use").clicked()
                                && let Some(color) = hex_to_color(&self.popup_hex)
                            {
                                chosen = Some(crate::util::color_to_hex(color));
                            }
                        });
                        if let Some(preview) = hex_to_color(&self.popup_hex) {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Normal text").color(palette.text));
                                ui.label(
                                    RichText::new("Coloured text")
                                        .color(palette.text)
                                        .background_color(mix(preview, palette.surface, 0.48)),
                                );
                            });
                        }
                        ui.add_space(4.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.pending_note)
                                .hint_text("Add a note (optional)")
                                .desired_width(220.0),
                        );
                        ui.horizontal(|ui| {
                            if ui.button("Highlight").clicked() {
                                chosen = Some(
                                    crate::theme::default_colors()
                                        .first()
                                        .cloned()
                                        .unwrap_or_else(|| "#F6D365".into()),
                                );
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
            });
        let area_rect = area.response.rect;

        if let Some(color) = chosen {
            self.commit_highlight(&color, store);
            self.selection = None;
            self.popup = None;
            self.pending_note.clear();
        } else if close || ctx.input(|input| input.key_pressed(Key::Escape)) {
            self.selection = None;
            self.popup = None;
        } else if ctx.input(|input| input.pointer.any_click()) {
            // Clicking outside the popup dismisses it.
            let pointer = ctx.input(|input| input.pointer.interact_pos());
            let inside = pointer.map(|p| area_rect.contains(p)).unwrap_or(false);
            if !inside {
                self.selection = None;
                self.popup = None;
            }
        }
    }

    fn commit_highlight(&mut self, color: &str, store: &Store) {
        let Some(selection) = self.selection else {
            return;
        };
        let (start, end) = selection.ordered();
        let (Some(layout), Some(chapter)) =
            (self.layout.as_ref(), self.doc.chapters.get(self.chapter))
        else {
            return;
        };
        let mut items = Vec::new();
        for (bi, range) in layout.ranges.iter().enumerate() {
            let s = start.max(range.start);
            let e = end.min(range.end);
            if s >= e {
                continue;
            }
            let block = &chapter.blocks[bi];
            let text: String = block
                .text()
                .chars()
                .skip(s - range.start)
                .take(e - s)
                .collect();
            if text.trim().is_empty() {
                continue;
            }
            items.push(NewHighlight {
                chapter: self.chapter,
                block: bi,
                start: s - range.start,
                end: e - range.start,
                text,
                color: color.to_string(),
            });
        }
        if items.is_empty() {
            return;
        }
        if store.add_highlights(self.book_id, &items).is_ok() {
            let _ = store.record_color(color, self.color_limit);
            if let Ok(colors) = store.recent_colors(self.color_limit) {
                self.colors = colors;
            }
            if !self.pending_note.trim().is_empty()
                && let Ok(list) = store.list_highlights(self.book_id)
                && let Some(last) = list.last()
            {
                let _ = store.update_highlight_note(last.id, self.pending_note.trim());
            }
            self.reload_annotations(store);
            self.set_notice("Highlight saved");
        } else {
            self.set_notice("Could not save the highlight");
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (down_small, up_small, down_page, up_page, next, previous) = ctx.input(|input| {
            let shift = input.modifiers.shift;
            (
                input.key_pressed(Key::ArrowDown) || input.key_pressed(Key::ArrowRight),
                input.key_pressed(Key::ArrowUp) || input.key_pressed(Key::ArrowLeft),
                input.key_pressed(Key::PageDown) || (input.key_pressed(Key::Space) && !shift),
                input.key_pressed(Key::PageUp) || (input.key_pressed(Key::Space) && shift),
                input.modifiers.command && input.key_pressed(Key::ArrowRight),
                input.modifiers.command && input.key_pressed(Key::ArrowLeft),
            )
        });
        let mut acted = false;
        if next {
            self.next_chapter();
            acted = true;
        } else if previous {
            self.previous_chapter();
            acted = true;
        } else if self.doc.is_pdf() {
            if down_page || down_small {
                self.turn_page(1);
                acted = true;
            } else if up_page || up_small {
                self.turn_page(-1);
                acted = true;
            }
        } else {
            match self.mode {
                ReadingMode::Paged => {
                    if down_page || down_small {
                        self.turn_page(1);
                        acted = true;
                    } else if up_page || up_small {
                        self.turn_page(-1);
                        acted = true;
                    }
                }
                ReadingMode::Scroll => {
                    let page_amount = self.viewport_height.max(120.0) * 0.86;
                    if down_page {
                        self.scroll_by(page_amount);
                        acted = true;
                    } else if up_page {
                        self.scroll_by(-page_amount);
                        acted = true;
                    } else if down_small {
                        self.scroll_by(64.0);
                        acted = true;
                    } else if up_small {
                        self.scroll_by(-64.0);
                        acted = true;
                    }
                }
            }
        }
        if acted {
            ctx.request_repaint();
        }
    }

    /// Turn one spread in the paged view, crossing chapter boundaries the way
    /// a paper book does.
    fn turn_page(&mut self, direction: i32) {
        if direction == 0 {
            return;
        }
        let pages = self
            .layout
            .as_ref()
            .map(|layout| layout.pages.len().max(1))
            .unwrap_or(1);
        let columns = self.columns.max(1);

        if direction > 0 {
            if self.page + columns < pages {
                self.page += columns;
            } else if self.chapter + 1 < self.doc.chapters.len() {
                self.go_to(Locator::new(self.chapter + 1, 0, 0));
                return;
            } else {
                self.set_notice(if self.doc.is_pdf() {
                    "You have reached the last page"
                } else {
                    "You have reached the end"
                });
                self.page_anim = 0.0;
                return;
            }
        } else if self.page >= columns {
            self.page -= columns;
        } else if self.chapter > 0 {
            self.previous_chapter_end();
            return;
        } else {
            self.set_notice(if self.doc.is_pdf() {
                "This is the first page"
            } else {
                "This is the first chapter"
            });
            self.page_anim = 0.0;
            return;
        }

        self.page_anim = 1.0;
        self.anim_dir = direction as f32;
        self.selection = None;
        self.popup = None;
        self.dirty = true;
        self.last_activity = now_ts();
    }

    /// Move the scroll target; [`Self::step_scroll`] eases toward it.
    fn scroll_by(&mut self, delta: f32) {
        self.scroll_target = (self.scroll_target + delta).clamp(0.0, self.max_scroll.max(0.0));
        self.selection = None;
        self.popup = None;
        self.dirty = true;
        self.last_activity = now_ts();
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // Decode threads outlive the receiver, so tell them to stop before the
        // reader (and its document) goes away.
        for job in self.image_jobs.values() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(pdf) = &self.pdf
            && let Some(job) = &pdf.job
        {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn font_key(families: &Families, settings: &Settings) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    families.display_name.hash(&mut hasher);
    families.serif.hash(&mut hasher);
    settings.font_size.to_bits().hash(&mut hasher);
    settings.font.key().hash(&mut hasher);
    hasher.finish()
}

fn palette_key(palette: &Palette) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for color in [
        palette.surface,
        palette.text,
        palette.muted,
        palette.accent,
        palette.highlight,
        palette.border,
    ] {
        color.to_array().hash(&mut hasher);
    }
    hasher.finish()
}

fn append_block(
    job: &mut LayoutJob,
    block: &Block,
    body: f32,
    spacing: f32,
    families: &Families,
    palette: &Palette,
    image_size: Option<Vec2>,
) -> Option<Vec2> {
    if matches!(block.kind, BlockKind::Image(_)) {
        // Reserve one transparent glyph; the decoded texture is painted over
        // the resulting row by `paint_images`.
        let size = image_size.unwrap_or_else(|| Vec2::new(0.0, body * spacing));
        let format = TextFormat {
            font_id: FontId::new(body, families.regular.clone()),
            color: Color32::TRANSPARENT,
            line_height: Some(size.y.max(body * spacing)),
            ..Default::default()
        };
        job.append("\u{00A0}", 0.0, format);
        return image_size;
    }
    let (size, bold, muted, indent) = match &block.kind {
        BlockKind::Heading(level) => {
            let scale = match level {
                1 => 1.55,
                2 => 1.3,
                3 => 1.14,
                _ => 1.05,
            };
            (body * scale, true, false, "")
        }
        BlockKind::Quote => (body * 0.98, false, true, "  "),
        BlockKind::ListItem(_) => (body, false, false, ""),
        BlockKind::Preformatted => (body * 0.9, false, true, ""),
        _ => (body, false, false, ""),
    };
    if !indent.is_empty() {
        let format = TextFormat {
            font_id: FontId::new(size, families.italic.clone()),
            color: if muted { palette.muted } else { palette.text },
            line_height: Some(size * spacing),
            ..Default::default()
        };
        job.append(indent, 0.0, format);
    }
    if let BlockKind::ListItem(Some(marker)) = &block.kind {
        let format = TextFormat {
            font_id: FontId::new(size, families.regular.clone()),
            color: palette.accent,
            line_height: Some(size * spacing),
            ..Default::default()
        };
        job.append(marker, 0.0, format.clone());
        job.append("  ", 0.0, format);
    }
    if matches!(block.kind, BlockKind::Rule) {
        let format = TextFormat {
            font_id: FontId::new(body, families.regular.clone()),
            color: palette.faint,
            line_height: Some(body * spacing),
            ..Default::default()
        };
        job.append("·  ·  ·", 0.0, format);
        return None;
    }
    for inline in &block.inlines {
        let style = &inline.style;
        let format = inline_format(
            style,
            size,
            spacing,
            families,
            palette,
            bold,
            muted,
            matches!(block.kind, BlockKind::Preformatted),
        );
        job.append(&inline.text, 0.0, format);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn inline_format(
    style: &InlineStyle,
    size: f32,
    spacing: f32,
    families: &Families,
    palette: &Palette,
    force_bold: bool,
    muted: bool,
    preformatted: bool,
) -> TextFormat {
    let bold = style.bold || force_bold;
    let family = if style.code || preformatted {
        FontFamily::Monospace
    } else {
        families.for_style(bold, style.italic)
    };
    let color = if muted {
        palette.muted
    } else if style.link.is_some() {
        palette.accent
    } else {
        palette.text
    };
    TextFormat {
        font_id: FontId::new(size, family),
        color,
        line_height: Some(size * spacing),
        background: if style.code || preformatted {
            mix(palette.surface, palette.text, 0.07)
        } else {
            Color32::TRANSPARENT
        },
        underline: if style.link.is_some() {
            Stroke::new(1.0, palette.accent)
        } else {
            Stroke::NONE
        },
        ..Default::default()
    }
}

/// Fit an image inside the given box, preserving its aspect ratio. Images are
/// never scaled above their natural size, so small ornaments stay crisp instead
/// of being stretched and blurred.
/// Pixel size for a page render, bounded by both the longest edge and a total
/// pixel budget so a large zoom cannot exhaust memory.
fn pdf_render_target(
    page_width: f32,
    page_height: f32,
    display_scale: f32,
    pixels_per_point: f32,
) -> (u32, u32) {
    let page_width = page_width.max(0.01);
    let page_height = page_height.max(0.01);
    let max_edge_scale = PDF_RENDER_MAX_EDGE as f32 / page_width.max(page_height);
    let max_pixel_scale = (PDF_RENDER_MAX_PIXELS as f32 / (page_width * page_height)).sqrt();
    let scale = (display_scale * pixels_per_point)
        .min(max_edge_scale)
        .min(max_pixel_scale)
        .max(0.0001);
    // Round the pixel size down: rounding up could push the pair just over the
    // pixel budget, and a sub-pixel difference is invisible.
    let width = ((page_width * scale) as u32).clamp(1, PDF_RENDER_MAX_EDGE);
    let height = ((page_height * scale) as u32).clamp(1, PDF_RENDER_MAX_EDGE);
    (width, height)
}

/// A texture is good enough when it is close to the requested pixel width and
/// not more than twice as large as necessary.
fn pdf_render_is_usable(texture_width: u32, target_width: u32) -> bool {
    let target = target_width.max(1);
    let minimum = ((target as f32) * 0.9).floor() as u32;
    texture_width >= minimum.max(1) && texture_width <= target.saturating_mul(2)
}

fn fit_image(pixels: (u32, u32), pixels_per_point: f32, max_width: f32, max_height: f32) -> Vec2 {
    let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
        pixels_per_point
    } else {
        1.0
    };
    let width = (pixels.0.max(1) as f32 / ppp).max(1.0);
    let height = (pixels.1.max(1) as f32 / ppp).max(1.0);
    let scale = (max_width.max(1.0) / width)
        .min(max_height.max(1.0) / height)
        .min(1.0);
    Vec2::new((width * scale).max(1.0), (height * scale).max(1.0))
}

/// Decode an image on a worker thread, scaling it down to `target_edge` when it
/// is larger than the space it will occupy on screen.
#[cfg(test)]
fn decode_inline_image(bytes: &[u8], target_edge: u32) -> Option<DecodedImage> {
    decode_inline_image_cancellable(bytes, target_edge, &AtomicBool::new(false))
}

fn decode_inline_image_cancellable(
    bytes: &[u8],
    target_edge: u32,
    cancelled: &AtomicBool,
) -> Option<DecodedImage> {
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let image = crate::util::decode_image_bounded(
        bytes,
        IMAGE_DECODE_MAX_EDGE,
        IMAGE_DECODE_MAX_EDGE,
        IMAGE_DECODE_MAX_BYTES,
    )?;
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let target_edge = target_edge.max(1);
    let image = if image.width().max(image.height()) > target_edge {
        image.thumbnail(target_edge, target_edge)
    } else {
        image
    };
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let rgba = image.into_rgba8();
    let (width, height) = (rgba.width() as usize, rgba.height() as usize);
    if width == 0 || height == 0 {
        return None;
    }
    Some(DecodedImage {
        width,
        height,
        pixels: rgba.into_raw(),
    })
}

/// Collect hyperlink runs in the same content-character space as the galley,
/// accounting for the decorations that `append_block` adds around some blocks.
fn collect_links(chapter: &crate::model::Chapter) -> Vec<LinkSpan> {
    let mut links = Vec::new();
    let mut content = 0usize;
    for (index, block) in chapter.blocks.iter().enumerate() {
        if index > 0 {
            content += "\n\n".chars().count();
        }
        content += block_decoration_len(&block.kind);
        for inline in &block.inlines {
            let len = inline.text.chars().count();
            if len > 0
                && let Some(href) = &inline.style.link
                && !href.trim().is_empty()
            {
                links.push(LinkSpan {
                    start: content,
                    end: content + len,
                    href: href.clone(),
                });
            }
            content += len;
        }
    }
    links
}

/// Number of non-model characters a block contributes before its inline text.
fn block_decoration_len(kind: &BlockKind) -> usize {
    match kind {
        BlockKind::Quote => 2,
        BlockKind::ListItem(Some(marker)) => marker.chars().count() + 2,
        BlockKind::Rule => "·  ·  ·".chars().count(),
        BlockKind::Image(_) => 1,
        _ => 0,
    }
}

/// Index of the galley row containing an absolute character offset.
fn row_of_char(galley: &Galley, char: usize) -> Option<usize> {
    let mut start = 0usize;
    for (index, placed) in galley.rows.iter().enumerate() {
        let end = start + placed.char_count_including_newline().0;
        if char >= start && char < end {
            return Some(index);
        }
        start = end;
    }
    None
}

/// Clip a page so the first line of the next page only peeks through when the
/// user enabled the preview setting.
fn page_clip_rect(
    rect: Rect,
    layout: &Layout,
    origin: Pos2,
    span: PageSpan,
    preview: bool,
) -> Rect {
    if preview {
        return rect;
    }
    let Some(last) = span
        .last_row
        .checked_sub(1)
        .and_then(|index| layout.galley.rows.get(index))
    else {
        return rect;
    };
    let bottom = (origin.y + last.pos.y + last.row.size.y).clamp(rect.top(), rect.bottom());
    Rect::from_min_max(rect.min, Pos2::new(rect.right(), bottom))
}

/// Group galley rows into pages that fit the given viewport height.
fn paginate(galley: &Galley, height: f32) -> Vec<PageSpan> {
    let mut pages = Vec::new();
    let height = height.max(40.0);
    let mut first_row = 0usize;
    let mut first_char = 0usize;
    let mut page_top = galley.rows.first().map(|row| row.pos.y).unwrap_or(0.0);
    let mut chars = 0usize;
    for (index, placed) in galley.rows.iter().enumerate() {
        let top = placed.pos.y - page_top;
        let bottom = top + placed.row.size.y;
        if index > first_row && bottom > height {
            pages.push(PageSpan {
                first_row,
                last_row: index,
                start_char: first_char,
                end_char: chars,
            });
            first_row = index;
            first_char = chars;
            page_top = placed.pos.y;
        }
        chars += placed.char_count_including_newline().0;
    }
    pages.push(PageSpan {
        first_row,
        last_row: galley.rows.len(),
        start_char: first_char,
        end_char: chars.max(first_char),
    });
    pages
}

fn page_of_char(layout: &Layout, char: usize) -> usize {
    layout
        .pages
        .iter()
        .position(|page| char < page.end_char.max(page.start_char + 1))
        .unwrap_or(layout.pages.len().saturating_sub(1))
}

/// Character offset (including the layout prefix) of the first row visible at
/// the given scroll offset.
fn char_at_scroll(layout: &Layout, scroll: f32) -> usize {
    let mut chars = 0usize;
    for placed in &layout.galley.rows {
        if placed.pos.y + placed.row.size.y > scroll + 0.5 {
            return chars;
        }
        chars += placed.char_count_including_newline().0;
    }
    chars
}

/// Vertical scroll offset that brings a locator to the top of the viewport.
fn scroll_for_locator(layout: &Layout, locator: Locator) -> f32 {
    let target = char_of(layout, locator);
    let mut chars = 0usize;
    for placed in &layout.galley.rows {
        let next = chars + placed.char_count_including_newline().0;
        if target < next {
            return placed.pos.y;
        }
        chars = next;
    }
    layout
        .galley
        .rows
        .last()
        .map(|row| row.pos.y)
        .unwrap_or(0.0)
}

fn char_of(layout: &Layout, locator: Locator) -> usize {
    let Some(range) = layout.ranges.get(locator.block) else {
        return layout.prefix;
    };
    let offset = locator.offset.min(range.len());
    layout.prefix + range.start + offset
}

impl Reader {
    fn locator_from_char(&self, layout: &Layout, char: usize) -> Locator {
        let content = char.saturating_sub(layout.prefix);
        if layout.ranges.is_empty() {
            return Locator::new(self.chapter, 0, 0);
        }
        for (index, range) in layout.ranges.iter().enumerate() {
            if content < range.start {
                return Locator::new(self.chapter, index, 0);
            }
            if content <= range.end {
                return Locator::new(self.chapter, index, content - range.start);
            }
        }
        let last = layout.ranges.len() - 1;
        let end = layout.ranges[last].end;
        Locator::new(
            self.chapter,
            last,
            end.saturating_sub(layout.ranges[last].start),
        )
    }
}

fn paint_char_range(
    painter: &egui::Painter,
    layout: &Layout,
    origin: Pos2,
    rows: Range<usize>,
    range: Range<usize>,
    color: Color32,
) {
    let mut row_start = 0usize;
    for (index, placed) in layout.galley.rows.iter().enumerate() {
        let count = placed.row.glyphs.len();
        let row_end = row_start + count;
        if index >= rows.start && index < rows.end && range.start < row_end && range.end > row_start
        {
            let start = range.start.max(row_start) - row_start;
            let end = range.end.min(row_end) - row_start;
            if start < end {
                let x0 = placed.row.glyphs[start].pos.x;
                let x1 = placed
                    .row
                    .glyphs
                    .get(end)
                    .map(|glyph| glyph.pos.x)
                    .unwrap_or(placed.row.size.x);
                let rect = Rect::from_min_max(
                    Pos2::new(origin.x + placed.pos.x + x0, origin.y + placed.pos.y),
                    Pos2::new(
                        origin.x + placed.pos.x + x1,
                        origin.y + placed.pos.y + placed.row.size.y,
                    ),
                );
                painter.rect_filled(rect, 2.0, color);
            }
        }
        row_start = row_end + usize::from(placed.ends_with_newline);
        if index >= rows.end || row_start >= range.end {
            break;
        }
    }
}

fn color_swatch(ui: &mut egui::Ui, color: &str, palette: &Palette) -> bool {
    let fill = hex_to_color(color).unwrap_or(palette.highlight);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::click());
    ui.painter().circle_filled(rect.center(), 10.0, fill);
    if response.hovered() {
        ui.painter()
            .circle_stroke(rect.center(), 11.5, Stroke::new(1.5, palette.accent));
    }
    response.clicked()
}

fn snippet(text: &str, offset: usize, query_len: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = offset.saturating_sub(32);
    let end = (offset + query_len + 64).min(chars.len());
    let mut out: String = chars[start..end].iter().collect();
    if start > 0 {
        out.insert_str(0, "… ");
    }
    if end < chars.len() {
        out.push_str(" …");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn search_finds_offsets() {
        let doc = Document {
            chapters: vec![crate::model::Chapter {
                title: "One".into(),
                blocks: vec![Block::paragraph(
                    "The quick brown fox jumps over the lazy dog.",
                )],
            }],
            ..Default::default()
        };
        let mut reader = Reader::new(doc, 1, Locator::default(), vec![], vec![], vec![], 20, 0);
        reader.search.query = "brown".into();
        reader.run_search();
        assert_eq!(reader.search.results.len(), 1);
        assert_eq!(reader.search.results[0].offset, 10);
    }

    #[test]
    fn close_reports_only_persisted_session_changes() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let doc = Document {
            chapters: vec![crate::model::Chapter {
                title: "One".into(),
                blocks: vec![Block::paragraph("A short chapter.")],
            }],
            source_path: "C:/books/session.txt".into(),
            ..Default::default()
        };
        let book_id = store.upsert_book(&doc).unwrap();
        let mut reader = Reader::new(
            doc,
            book_id,
            Locator::default(),
            vec![],
            vec![],
            vec![],
            20,
            0,
        );
        reader.session_started = now_ts() - 10;

        assert!(reader.close(&store));
        assert_eq!(store.session_count().unwrap(), 1);
        assert!(!reader.close(&store));
    }

    #[test]
    fn progress_writes_are_debounced_until_idle() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let doc = Document {
            chapters: vec![crate::model::Chapter {
                title: "One".into(),
                blocks: vec![Block::paragraph("abcdef")],
            }],
            source_path: "C:/books/debounce.txt".into(),
            ..Default::default()
        };
        let book_id = store.upsert_book(&doc).unwrap();
        let mut reader = Reader::new(
            doc,
            book_id,
            Locator::default(),
            vec![],
            vec![],
            vec![],
            20,
            0,
        );

        reader.dirty = true;
        reader.dirty_since = Some(now_ts());
        reader.flush(&store);
        assert!(
            store
                .list_books()
                .unwrap()
                .into_iter()
                .find(|book| book.id == book_id)
                .unwrap()
                .progress
                .is_none(),
            "a fresh scroll should wait for the idle window"
        );

        reader.dirty = true;
        reader.dirty_since = Some(now_ts() - 2);
        reader.flush(&store);
        assert!(
            store
                .list_books()
                .unwrap()
                .into_iter()
                .find(|book| book.id == book_id)
                .unwrap()
                .progress
                .is_some()
        );
    }

    fn sample_layout() -> Layout {
        let ctx = egui::Context::default();
        let body = "word ".repeat(900);
        let job = LayoutJob::simple(body, FontId::proportional(14.0), Color32::BLACK, 300.0);
        let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
        let pages = paginate(&galley, 120.0);
        Layout {
            galley,
            pages,
            ranges: std::iter::once(0usize..1usize).collect(),
            links: Vec::new(),
            images: Vec::new(),
            prefix: 0,
            width: 300.0,
            height: 120.0,
            font_size: 14.0,
            line_spacing: 1.4,
            font_key: 0,
            palette_key: 0,
            chapter: 0,
        }
    }

    #[test]
    fn pagination_covers_every_row_exactly_once() {
        let layout = sample_layout();
        assert!(layout.pages.len() > 1, "text should span several pages");
        assert_eq!(layout.pages.first().unwrap().first_row, 0);
        assert_eq!(
            layout.pages.last().unwrap().last_row,
            layout.galley.rows.len()
        );

        let mut previous_row = 0;
        let mut previous_char = 0;
        for page in &layout.pages {
            assert_eq!(page.first_row, previous_row);
            assert_eq!(page.start_char, previous_char);
            assert!(page.last_row >= page.first_row);
            assert!(page.end_char >= page.start_char);
            previous_row = page.last_row;
            previous_char = page.end_char;
        }
    }

    #[test]
    fn page_lookup_matches_each_page_start() {
        let layout = sample_layout();
        let last = layout.pages.len() - 1;
        for (index, page) in layout.pages.iter().enumerate() {
            assert_eq!(
                page_of_char(&layout, page.start_char),
                index.min(last),
                "page {index} should be found from its first character"
            );
        }
        assert_eq!(page_of_char(&layout, usize::MAX), last);
    }

    #[test]
    fn scroll_position_maps_to_characters() {
        let layout = sample_layout();
        assert_eq!(char_at_scroll(&layout, 0.0), 0);
        let end = char_at_scroll(&layout, f32::MAX);
        assert_eq!(
            end,
            layout
                .galley
                .rows
                .iter()
                .map(|row| row.char_count_including_newline().0)
                .sum::<usize>()
        );
    }

    #[test]
    fn edge_clicks_turn_pages_and_cross_chapter_ends() {
        let ctx = egui::Context::default();
        let palette = crate::theme::Palette::preset(crate::theme::ThemePreset::Paper);
        let families = crate::fonts::Families::default();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let doc = Document {
            chapters: vec![
                crate::model::Chapter {
                    title: "Short".into(),
                    blocks: vec![Block::paragraph("Short first chapter.")],
                },
                crate::model::Chapter {
                    title: "Long".into(),
                    blocks: (0..80)
                        .map(|index| {
                            Block::paragraph(format!(
                                "Paragraph {index} has enough words to wrap across several lines."
                            ))
                        })
                        .collect(),
                },
            ],
            source_path: "C:/books/edges.txt".into(),
            ..Default::default()
        };
        let book_id = store.upsert_book(&doc).unwrap();
        let mut reader = Reader::new(
            doc,
            book_id,
            Locator::default(),
            vec![],
            vec![],
            vec![],
            20,
            0,
        );
        let settings = Settings::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1_280.0, 900.0));

        let frame = |reader: &mut Reader, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let output = ctx.run_ui(raw, |ui| {
                reader.show(ui, &settings, &families, &palette, &store);
            });
            output.drop_without_applying_deltas();
        };
        let click = |reader: &mut Reader, x: f32| {
            let pos = Pos2::new(x, screen.center().y);
            frame(reader, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(
                    reader,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::default(),
                        },
                    ],
                );
            }
        };

        frame(&mut reader, Vec::new());
        assert_eq!(reader.columns, 2);
        assert_eq!(reader.layout.as_ref().unwrap().pages.len(), 1);

        // The first chapter has one page, so the right column is empty. A click
        // at the very edge must still move on to the next chapter.
        click(&mut reader, screen.right() - 2.0);
        assert_eq!(reader.chapter, 1);

        // A long chapter has a right page; the edge click advances within it.
        click(&mut reader, screen.right() - 2.0);
        assert_eq!(reader.chapter, 1);
        assert!(reader.page >= 2, "the spread should advance");

        // The left edge steps back and then crosses to the previous chapter.
        click(&mut reader, screen.left() + 2.0);
        assert_eq!(reader.page, 0);
        click(&mut reader, screen.left() + 2.0);
        assert_eq!(reader.chapter, 0);
    }

    #[test]
    fn both_reading_modes_render_and_keep_position() {
        let ctx = egui::Context::default();
        let palette = crate::theme::Palette::preset(crate::theme::ThemePreset::Paper);
        let families = crate::fonts::Families::default();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let doc = Document {
            chapters: vec![
                crate::model::Chapter {
                    title: "One".into(),
                    blocks: (0..80)
                        .map(|index| {
                            Block::paragraph(format!(
                                "Paragraph {index} has enough words to wrap across several lines."
                            ))
                        })
                        .collect(),
                },
                crate::model::Chapter {
                    title: "Two".into(),
                    blocks: vec![Block::paragraph("Short second chapter.")],
                },
            ],
            source_path: "C:/books/render.txt".into(),
            ..Default::default()
        };
        let book_id = store.upsert_book(&doc).unwrap();
        let mut reader = Reader::new(
            doc,
            book_id,
            Locator::default(),
            vec![],
            vec![],
            vec![],
            20,
            0,
        );
        let mut settings = Settings::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1_280.0, 900.0))),
            ..Default::default()
        };

        let frame = |reader: &mut Reader, settings: &Settings| {
            let output = ctx.run_ui(raw.clone(), |ui| {
                reader.show(ui, settings, &families, &palette, &store);
            });
            output.drop_without_applying_deltas();
        };

        frame(&mut reader, &settings);
        let pages = reader.layout.as_ref().unwrap().pages.len();
        assert!(pages > 1, "the long chapter should be paginated");
        assert_eq!(reader.columns, 2, "a wide window shows a spread");
        assert!(reader.page < pages);

        settings.reading_mode = ReadingMode::Scroll;
        frame(&mut reader, &settings);
        assert_eq!(reader.mode, ReadingMode::Scroll);

        reader.scroll_by(2_400.0);
        for _ in 0..24 {
            frame(&mut reader, &settings);
        }
        assert!(
            reader.scroll_offset > 1_500.0,
            "scrolling should ease toward the target"
        );
        let scrolled = reader.current_locator();
        assert_eq!(scrolled.chapter, 0);
        assert!(
            scrolled.block > 0,
            "the scrolled position should move past the first paragraph"
        );

        settings.reading_mode = ReadingMode::Paged;
        frame(&mut reader, &settings);
        assert_eq!(reader.mode, ReadingMode::Paged);
        assert!(reader.layout.is_some());
        assert!(
            reader.page > 0,
            "the page view should keep the scrolled position"
        );
    }

    #[test]
    fn image_blocks_render_without_decodable_data() {
        let ctx = egui::Context::default();
        let palette = crate::theme::Palette::preset(crate::theme::ThemePreset::Paper);
        let families = crate::fonts::Families::default();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let doc = Document {
            chapters: vec![crate::model::Chapter {
                title: "Pictures".into(),
                blocks: vec![
                    Block::paragraph("Before the picture."),
                    Block {
                        kind: BlockKind::Image("missing".into()),
                        inlines: Vec::new(),
                    },
                    Block::paragraph("After the picture."),
                ],
            }],
            ..Default::default()
        };
        let book_id = store.upsert_book(&doc).unwrap();
        let mut reader = Reader::new(
            doc,
            book_id,
            Locator::default(),
            vec![],
            vec![],
            vec![],
            20,
            0,
        );
        let settings = Settings::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1_000.0, 800.0))),
            ..Default::default()
        };
        let output = ctx.run_ui(raw, |ui| {
            reader.show(ui, &settings, &families, &palette, &store);
        });
        output.drop_without_applying_deltas();

        let layout = reader.layout.as_ref().unwrap();
        assert_eq!(layout.ranges[1].len(), 1, "an image takes one layout slot");
        assert!(
            layout.images.is_empty(),
            "a missing binary should not reserve a painted image"
        );
    }

    #[test]
    fn decodable_images_reserve_and_paint_space() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(100, 100, image::Rgba([220, 40, 40, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();

        let ctx = egui::Context::default();
        let palette = crate::theme::Palette::preset(crate::theme::ThemePreset::Paper);
        let families = crate::fonts::Families::default();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let doc = Document {
            chapters: vec![crate::model::Chapter {
                title: "Pictures".into(),
                blocks: vec![
                    Block::paragraph("Before the picture."),
                    Block {
                        kind: BlockKind::Image("pic".into()),
                        inlines: Vec::new(),
                    },
                    Block::paragraph("After the picture."),
                ],
            }],
            images: std::iter::once(("pic".to_string(), png.into())).collect(),
            ..Default::default()
        };
        let book_id = store.upsert_book(&doc).unwrap();
        let mut reader = Reader::new(
            doc,
            book_id,
            Locator::default(),
            vec![],
            vec![],
            vec![],
            20,
            0,
        );
        let settings = Settings::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1_000.0, 800.0))),
            ..Default::default()
        };
        let output = ctx.run_ui(raw, |ui| {
            reader.show(ui, &settings, &families, &palette, &store);
        });
        output.drop_without_applying_deltas();

        let ppp = ctx.pixels_per_point();
        {
            let layout = reader.layout.as_ref().unwrap();
            assert_eq!(layout.images.len(), 1, "the image gets a placement");
            assert!(
                layout.images[0].height > settings.body_size() * 2.0,
                "the placeholder row should be much taller than a text line"
            );
            assert!(
                (layout.images[0].width - 100.0 / ppp).abs() < 0.5,
                "a small image keeps its natural size"
            );
        }

        // Decoding happens in the background; pump frames until it lands.
        let mut loaded = false;
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1_000.0, 800.0))),
                ..Default::default()
            };
            let output = ctx.run_ui(raw, |ui| {
                reader.show(ui, &settings, &families, &palette, &store);
            });
            output.drop_without_applying_deltas();
            if reader
                .image_textures
                .get("pic")
                .and_then(|texture| texture.as_ref())
                .is_some()
            {
                loaded = true;
                break;
            }
        }
        assert!(loaded, "the background decode should upload a texture");
    }

    #[test]
    fn fit_image_keeps_small_images_at_natural_size() {
        assert_eq!(
            fit_image((12, 18), 1.0, 800.0, 600.0),
            Vec2::new(12.0, 18.0),
            "small images must not be stretched"
        );
        assert_eq!(
            fit_image((12, 18), 2.0, 800.0, 600.0),
            Vec2::new(6.0, 9.0),
            "on HiDPI, natural size means one image pixel per screen pixel"
        );
        let downscaled = fit_image((1600, 800), 1.0, 800.0, 600.0);
        assert!((downscaled.x - 800.0).abs() < 0.01);
        assert!((downscaled.y - 400.0).abs() < 0.01);
    }

    #[test]
    fn background_decode_scales_images_to_their_target_edge() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(400, 200, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();

        let scaled = decode_inline_image(&png, 200).expect("decode");
        assert_eq!((scaled.width, scaled.height), (200, 100));
        assert_eq!(scaled.pixels.len(), 200 * 100 * 4);

        let natural = decode_inline_image(&png, 1_000).expect("decode");
        assert_eq!((natural.width, natural.height), (400, 200));
    }

    #[test]
    fn cancelled_background_decode_returns_nothing() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(40, 20, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();

        let cancelled = AtomicBool::new(true);
        assert!(decode_inline_image_cancellable(&png, 200, &cancelled).is_none());
    }

    #[test]
    fn links_use_content_offsets() {
        let chapter = crate::model::Chapter {
            title: String::new(),
            blocks: vec![
                Block::paragraph("See "),
                Block {
                    kind: BlockKind::Paragraph,
                    inlines: vec![crate::model::Inline {
                        text: "note".into(),
                        style: InlineStyle {
                            link: Some("#n1".into()),
                            ..Default::default()
                        },
                    }],
                },
            ],
        };
        let (_, ranges) = crate::model::chapter_layout_text(&chapter, "\n\n");
        let links = collect_links(&chapter);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].href, "#n1");
        assert_eq!(links[0].start, ranges[1].start);
        assert_eq!(links[0].end, ranges[1].end);
    }

    #[test]
    fn preview_setting_controls_bottom_clip() {
        let layout = sample_layout();
        let span = layout.pages[1];
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 120.0));
        let page_top = layout.galley.rows[span.first_row].pos.y;
        let origin = Pos2::new(0.0, -page_top);

        assert_eq!(page_clip_rect(rect, &layout, origin, span, true), rect);

        let clean = page_clip_rect(rect, &layout, origin, span, false);
        assert_eq!(clean.top(), rect.top());
        assert!(
            clean.bottom() <= rect.bottom(),
            "the clip can only remove the next-page sliver"
        );
        assert!(
            clean.bottom() > rect.top(),
            "the current page should stay visible"
        );
    }

    fn pdf_document(pages: usize) -> Document {
        Document {
            format: crate::model::Format::Pdf,
            title: "Scan".into(),
            chapters: (0..pages)
                .map(|_| crate::model::Chapter::default())
                .collect(),
            pdf: Some(crate::model::PdfInfo {
                page_count: pages,
                page_sizes: vec![(200.0, 300.0); pages],
            }),
            source_path: Path::new("C:/books/scan.pdf").to_path_buf(),
            ..Default::default()
        }
    }

    #[test]
    fn pdf_navigation_uses_real_page_numbers() {
        let mut reader = Reader::new(
            pdf_document(4),
            1,
            Locator::default(),
            vec![],
            vec![],
            vec![],
            20,
            0,
        );
        assert_eq!(reader.current_page(), 1);
        assert_eq!(reader.total_pages(), 4);

        reader.turn_page(1);
        assert_eq!(reader.chapter, 1);
        assert_eq!(reader.current_page(), 2);
        assert!((reader.progress() - 0.5).abs() < 1e-6);

        reader.go_to_page(4);
        assert_eq!(reader.chapter, 3);
        assert_eq!(reader.current_page(), 4);
        assert!((reader.progress() - 1.0).abs() < 1e-6);

        reader.turn_page(1);
        assert_eq!(reader.chapter, 3);
        assert!(
            reader
                .notice
                .as_ref()
                .is_some_and(|(text, _)| text.contains("last page"))
        );

        reader.go_to_page(1);
        reader.turn_page(-1);
        assert_eq!(reader.chapter, 0);
        assert!(
            reader
                .notice
                .as_ref()
                .is_some_and(|(text, _)| text.contains("first page"))
        );
    }

    #[test]
    fn pdf_ctrl_wheel_zooms_the_page() {
        let ctx = egui::Context::default();
        let palette = crate::theme::Palette::preset(crate::theme::ThemePreset::Paper);
        let families = crate::fonts::Families::default();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut reader = Reader::new(
            pdf_document(2),
            1,
            Locator::default(),
            vec![],
            vec![],
            vec![],
            20,
            0,
        );
        let settings = Settings::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 700.0));
        let center = screen.center();
        let frame = |reader: &mut Reader, events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let output = ctx.run_ui(raw, |ui| {
                reader.show(ui, &settings, &families, &palette, &store);
            });
            output.drop_without_applying_deltas();
        };

        frame(&mut reader, vec![egui::Event::PointerMoved(center)]);
        let before = reader.pdf_zoom_percent().unwrap();
        frame(
            &mut reader,
            vec![
                egui::Event::PointerMoved(center),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(0.0, 5.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::COMMAND,
                },
            ],
        );
        let after = reader.pdf_zoom_percent().unwrap();
        assert!(
            after > before,
            "Ctrl+wheel should zoom in ({before}% -> {after}%)"
        );
        // The gesture must not also turn the page.
        assert_eq!(reader.chapter, 0);
    }

    #[test]
    fn pdf_render_targets_stay_within_bounds() {
        let (width, height) = pdf_render_target(595.0, 842.0, 100.0, 4.0);
        assert!(width <= PDF_RENDER_MAX_EDGE);
        assert!(height <= PDF_RENDER_MAX_EDGE);
        assert!(u64::from(width) * u64::from(height) <= PDF_RENDER_MAX_PIXELS);

        let (width, height) = pdf_render_target(20_000.0, 30_000.0, 1.0, 2.0);
        assert!(width <= PDF_RENDER_MAX_EDGE);
        assert!(height <= PDF_RENDER_MAX_EDGE);
        assert!(u64::from(width) * u64::from(height) <= PDF_RENDER_MAX_PIXELS);
    }

    #[test]
    fn pdf_page_loads_and_renders_in_the_reader() {
        let path = std::env::temp_dir().join(format!(
            "folio-pdf-test-{}-{:?}.pdf",
            std::process::id(),
            std::thread::current().id()
        ));
        let bytes = pdfdoc::test_pdf(&["0.1 0.1 0.1 rg 0 0 200 300 re f"]);
        std::fs::write(&path, &bytes).unwrap();
        let doc = pdfdoc::parse(bytes, &path).unwrap();

        let ctx = egui::Context::default();
        let palette = crate::theme::Palette::preset(crate::theme::ThemePreset::Paper);
        let families = crate::fonts::Families::default();
        let store = Store::open(Path::new(":memory:")).unwrap();
        let mut reader = Reader::new(doc, 1, Locator::default(), vec![], vec![], vec![], 20, 0);
        let settings = Settings::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 700.0))),
            ..Default::default()
        };

        let mut rendered = false;
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let output = ctx.run_ui(raw.clone(), |ui| {
                reader.show(ui, &settings, &families, &palette, &store);
            });
            output.drop_without_applying_deltas();
            if reader
                .pdf
                .as_ref()
                .is_some_and(|state| state.textures.contains_key(&0))
            {
                rendered = true;
                break;
            }
        }
        let _ = std::fs::remove_file(&path);
        assert!(rendered, "the PDF page should render to a texture");
    }
}
