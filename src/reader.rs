//! Pagination, page rendering, text selection, highlights and search.

use std::ops::Range;
use std::sync::Arc;

use egui::text::{CCursor, Galley, LayoutJob, TextFormat};
use egui::{Align2, Color32, FontFamily, FontId, Id, Key, Order, Pos2, Rect, Sense, Stroke, Vec2};

use crate::fonts::Families;
use crate::model::{Block, BlockKind, CHARS_PER_PAGE_ESTIMATE, Document, InlineStyle, Locator};
use crate::store::{Bookmark, Highlight, NewHighlight, Store};
use crate::theme::{Palette, Settings};
use crate::util::{format_duration, hex_to_color, mix, now_ts, truncate};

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

#[derive(Clone)]
struct Layout {
    galley: Arc<Galley>,
    pages: Vec<PageSpan>,
    ranges: Vec<Range<usize>>,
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

pub struct Reader {
    pub doc: Document,
    pub book_id: i64,
    pub chapter: usize,
    pub page: usize,
    layout: Option<Arc<Layout>>,
    pub search: SearchState,
    pub highlights: Vec<Highlight>,
    pub bookmarks: Vec<Bookmark>,
    pub colors: Vec<String>,
    pub pending_note: String,
    pub notice: Option<(String, f64)>,
    pub total_read_seconds: i64,
    pub session_started: i64,
    pub session_start_page: i64,
    pub session_seconds: i64,

    pending_locator: Option<Locator>,
    go_end: bool,
    selection: Option<Selection>,
    popup: Option<Pos2>,
    anim: f32,
    anim_dir: f32,
    dirty: bool,
    last_saved_page: i64,
    last_activity: i64,
}

impl Reader {
    pub fn new(
        doc: Document,
        book_id: i64,
        locator: Locator,
        highlights: Vec<Highlight>,
        bookmarks: Vec<Bookmark>,
        colors: Vec<String>,
        total_read_seconds: i64,
    ) -> Self {
        let chapter = locator.chapter.min(doc.chapters.len().saturating_sub(1));
        Self {
            doc,
            book_id,
            chapter,
            page: 0,
            layout: None,
            search: SearchState::default(),
            highlights,
            bookmarks,
            colors,
            pending_note: String::new(),
            notice: None,
            total_read_seconds,
            session_started: now_ts(),
            session_start_page: 1,
            session_seconds: 0,
            pending_locator: Some(locator),
            go_end: false,
            selection: None,
            popup: None,
            anim: 0.0,
            anim_dir: 1.0,
            dirty: false,
            last_saved_page: 0,
            last_activity: now_ts(),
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
            let char = layout
                .pages
                .get(self.page)
                .map(|p| p.start_char)
                .unwrap_or(0);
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
        let locator = self.current_locator();
        let total = self.doc.total_chars().max(1) as f32;
        let start = self.doc.chapter_start_chars(locator.chapter) as f32;
        let offset = if let Some(layout) = &self.layout {
            layout
                .pages
                .get(self.page)
                .map(|p| p.start_char.saturating_sub(layout.prefix))
                .unwrap_or(0)
        } else {
            0
        } as f32;
        ((start + offset) / total).clamp(0.0, 1.0)
    }

    pub fn go_to(&mut self, locator: Locator) {
        let chapter = locator
            .chapter
            .min(self.doc.chapters.len().saturating_sub(1));
        self.chapter = chapter;
        self.pending_locator = Some(locator);
        self.go_end = false;
        self.layout = None;
        self.page = 0;
        self.selection = None;
        self.popup = None;
        self.anim = 1.0;
        self.dirty = true;
        self.last_activity = now_ts();
    }

    pub fn go_to_page(&mut self, page: i64) {
        let chars = (page.max(1) as f64 - 1.0) * CHARS_PER_PAGE_ESTIMATE;
        let locator = self.doc.find_chapter_by_offset(chars as usize);
        self.go_to(locator);
    }

    pub fn next_chapter(&mut self) {
        if self.chapter + 1 < self.doc.chapters.len() {
            self.go_to(Locator::new(self.chapter + 1, 0, 0));
        }
    }

    pub fn previous_chapter(&mut self) {
        if self.chapter > 0 {
            self.go_to(Locator::new(self.chapter - 1, 0, 0));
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
                        chapter_title: if chapter.title.is_empty() {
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
        if let Ok(colors) = store.recent_colors()
            && !colors.is_empty()
        {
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
    pub fn flush(&mut self, store: &Store) {
        let idle = now_ts() - self.last_activity;
        if idle > 900 && self.session_seconds > 60 {
            self.close_session(store);
        }
        if self.dirty {
            let locator = self.current_locator();
            let page = self.doc.estimated_page(locator);
            if page != self.last_saved_page || self.dirty {
                let _ = store.save_progress(self.book_id, locator, page, self.progress());
                self.last_saved_page = page;
            }
            self.session_seconds = (now_ts() - self.session_started).max(0);
            self.dirty = false;
        }
    }

    pub fn close(&mut self, store: &Store) {
        self.close_session(store);
        let locator = self.current_locator();
        let _ = store.save_progress(
            self.book_id,
            locator,
            self.doc.estimated_page(locator),
            self.progress(),
        );
    }

    fn close_session(&mut self, store: &Store) {
        let now = now_ts();
        let seconds = (now - self.session_started).clamp(0, 4 * 3600);
        let end_page = self.current_page();
        if seconds >= 5 {
            let _ = store.add_session(
                self.book_id,
                self.session_started,
                now,
                self.session_start_page,
                end_page,
                seconds,
            );
            self.total_read_seconds += seconds;
        }
        self.session_started = now;
        self.session_start_page = end_page;
        self.session_seconds = 0;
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
        if self.anim > 0.0 {
            self.anim = (self.anim - dt * 5.5).max(0.0);
            ctx.request_repaint();
        }

        if self.notice.as_ref().map(|(_, t)| *t).unwrap_or(0.0) > 0.0 {
            if let Some((_, timer)) = &mut self.notice {
                *timer -= dt as f64;
                if *timer <= 0.0 {
                    self.notice = None;
                }
            }
            ctx.request_repaint();
        }

        let available = ui.available_size();
        if available.x < 260.0 || available.y < 220.0 {
            ui.centered_and_justified(|ui| {
                ui.label("Make the window a little larger to read.");
            });
            return;
        }

        let card_width = settings
            .page_width
            .clamp(320.0, 1100.0)
            .min(available.x - 36.0)
            .max(280.0);
        let card_height = (available.y - 18.0).max(220.0);
        let padding = settings.page_padding.clamp(18.0, 96.0);

        ui.vertical_centered(|ui| {
            let (card_rect, _) =
                ui.allocate_exact_size(Vec2::new(card_width, card_height), Sense::hover());
            let painter = ui.painter();

            let shadow = egui::epaint::Shadow {
                offset: [0, 5],
                blur: 26,
                spread: 0,
                color: palette.shadow,
            };
            painter.add(egui::Shape::Rect(shadow.as_shape(card_rect, 18)));
            painter.rect_filled(card_rect, 18, palette.surface);

            let content = card_rect.shrink(padding);
            if content.width() < 80.0 || content.height() < 120.0 {
                return;
            }

            let header_height = 30.0;
            let footer_height = 46.0;
            let text_rect = Rect::from_min_max(
                Pos2::new(content.left(), content.top() + header_height),
                Pos2::new(content.right(), content.bottom() - footer_height),
            );

            self.ensure_layout(
                &ctx,
                text_rect.width().max(120.0),
                text_rect.height().max(80.0),
                settings,
                families,
                palette,
            );

            let Some(layout) = self.layout.clone() else {
                return;
            };
            let pages = layout.pages.len().max(1);
            self.page = self.page.min(pages - 1);
            let page_span = layout.pages[self.page];
            let page_top = layout
                .galley
                .rows
                .get(page_span.first_row)
                .map(|row| row.pos.y)
                .unwrap_or(0.0);
            let slide = if settings.animate_pages {
                self.anim * self.anim_dir * 30.0
            } else {
                0.0
            };
            let origin = Pos2::new(text_rect.left() + slide, text_rect.top() - page_top);

            // Text interaction is handled before painting so highlights and
            // selection use the same coordinate mapping.
            let response = ui.interact(
                text_rect,
                ui.scope_id().with("folio-page-text"),
                Sense::click_and_drag(),
            );
            self.handle_input(&ctx, &response, &layout, origin, text_rect, palette);

            let clip = painter.with_clip_rect(text_rect);
            self.paint_selection(&clip, &layout, origin, page_span, page_top);
            self.paint_highlights(&clip, &layout, origin, page_span, page_top, palette);
            clip.galley(origin, layout.galley.clone(), palette.text);

            // Header
            let title = self.chapter_title(self.chapter).to_string();
            if !title.is_empty() {
                painter.text(
                    Pos2::new(content.left(), content.top()),
                    Align2::LEFT_TOP,
                    truncate(&title, 64),
                    FontId::new(12.5, FontFamily::Proportional),
                    palette.muted,
                );
            }
            let page_number = self.doc.estimated_page(self.current_locator());
            painter.text(
                Pos2::new(content.right(), content.top()),
                Align2::RIGHT_TOP,
                format!("{page_number} / {}", self.total_pages()),
                FontId::new(12.5, FontFamily::Proportional),
                palette.faint,
            );

            self.paint_footer(&ctx, ui, content, footer_height, palette);

            if let Some((text, _)) = &self.notice {
                ui.painter().text(
                    Pos2::new(card_rect.center().x, card_rect.top() + 14.0),
                    Align2::CENTER_TOP,
                    text,
                    FontId::new(13.0, FontFamily::Proportional),
                    palette.accent,
                );
            }
        });

        self.highlight_popup(&ctx, palette, store);
        self.handle_keys(&ctx);
        self.flush(store);
    }

    fn paint_footer(
        &mut self,
        ctx: &egui::Context,
        ui: &egui::Ui,
        content: Rect,
        footer_height: f32,
        palette: &Palette,
    ) {
        let painter = ui.painter();
        let y = content.bottom() - footer_height * 0.5;
        let left =
            Rect::from_center_size(Pos2::new(content.left() + 16.0, y), Vec2::new(34.0, 34.0));
        let right =
            Rect::from_center_size(Pos2::new(content.right() - 16.0, y), Vec2::new(34.0, 34.0));
        let hover = ctx.input(|input| input.pointer.hover_pos());
        for (rect, glyph, direction) in [(left, "‹", -1.0), (right, "›", 1.0)] {
            let hovered = hover.map(|pos| rect.contains(pos)).unwrap_or(false);
            if hovered {
                painter.rect_filled(rect, 10, mix(palette.surface, palette.accent, 0.14));
            }
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                glyph,
                FontId::new(24.0, FontFamily::Proportional),
                if hovered {
                    palette.accent
                } else {
                    palette.muted
                },
            );
            if ui
                .interact(
                    rect,
                    ui.scope_id().with(("folio-nav", direction > 0.0)),
                    Sense::click(),
                )
                .clicked()
            {
                if direction < 0.0 {
                    self.turn_page(-1);
                } else {
                    self.turn_page(1);
                }
            }
        }

        let percent = self.progress();
        let bar_width = (content.width() - 190.0).clamp(60.0, 320.0);
        let bar = Rect::from_center_size(
            Pos2::new(content.center().x, y + 6.0),
            Vec2::new(bar_width, 3.0),
        );
        painter.rect_filled(bar, 2, mix(palette.surface, palette.text, 0.12));
        painter.rect_filled(
            Rect::from_min_size(bar.min, Vec2::new(bar_width * percent, 3.0)),
            2,
            palette.accent,
        );
        painter.text(
            Pos2::new(content.center().x, y - 11.0),
            Align2::CENTER_CENTER,
            format!(
                "{}  ·  chapter {} of {}",
                format_duration(self.total_read_seconds + self.session_seconds),
                self.chapter + 1,
                self.doc.chapters.len().max(1)
            ),
            FontId::new(11.5, FontFamily::Proportional),
            palette.faint,
        );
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

        let chapter = self
            .doc
            .chapters
            .get(self.chapter)
            .cloned()
            .unwrap_or_default();
        let title = chapter.title.clone();
        let (_, ranges) = crate::model::chapter_layout_text(&chapter, "\n\n");
        let show_title = !title.is_empty()
            && !chapter.blocks.first().is_some_and(|block| {
                matches!(block.kind, BlockKind::Heading(1..=3))
                    && block.text().trim().eq_ignore_ascii_case(title.trim())
            });

        let mut job = LayoutJob::default();
        job.wrap.max_width = width;
        job.wrap.break_anywhere = false;

        let body = settings.body_size();
        let spacing = settings.line_spacing.clamp(1.0, 3.0);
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

        let title_block = show_title;
        for (index, block) in chapter.blocks.iter().enumerate() {
            if index > 0 || title_block {
                let sep = TextFormat {
                    font_id: FontId::new(body, families.regular.clone()),
                    color: palette.text,
                    line_height: Some(body * spacing),
                    ..Default::default()
                };
                job.append("\n\n", 0.0, sep);
            }
            append_block(&mut job, block, body, spacing, families, palette);
        }

        let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
        let pages = paginate(&galley, height);
        self.layout = Some(Arc::new(Layout {
            galley,
            pages,
            ranges,
            prefix,
            width,
            height,
            font_size: settings.body_size(),
            line_spacing: settings.line_spacing,
            font_key,
            palette_key,
            chapter: self.chapter,
        }));

        let pages_len = self
            .layout
            .as_ref()
            .map(|layout| layout.pages.len())
            .unwrap_or(1);
        if let Some(locator) = self.pending_locator.take() {
            let layout = self.layout.as_ref().expect("layout just built");
            let char = char_of(layout, locator);
            self.page = page_of_char(layout, char);
        } else if self.go_end {
            self.page = pages_len.saturating_sub(1);
            self.go_end = false;
        } else {
            self.page = self.page.min(pages_len.saturating_sub(1));
        }
        if self.session_start_page == 1 {
            self.session_start_page = self.doc.estimated_page(self.current_locator());
        }
    }

    fn handle_input(
        &mut self,
        ctx: &egui::Context,
        response: &egui::Response,
        layout: &Layout,
        origin: Pos2,
        text_rect: Rect,
        _palette: &Palette,
    ) {
        if !ctx.input(|input| input.events.is_empty()) {
            self.last_activity = now_ts();
        }

        let scroll = if response.hovered() {
            ctx.input(|input| input.smooth_scroll_delta.y)
        } else {
            let over_card = ctx
                .input(|input| input.pointer.hover_pos())
                .map(|pos| text_rect.contains(pos))
                .unwrap_or(false);
            if over_card {
                ctx.input(|input| input.smooth_scroll_delta.y)
            } else {
                0.0
            }
        };
        if scroll.abs() > 24.0 {
            let steps = (scroll.abs() / 60.0).floor().max(1.0) as i32;
            let direction = if scroll < 0.0 { 1 } else { -1 };
            for _ in 0..steps.min(4) {
                self.turn_page(direction);
            }
            self.selection = None;
            self.popup = None;
            return;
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
        if response.clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            let relative = (pos.x - text_rect.left()) / text_rect.width();
            if relative < 0.14 {
                self.turn_page(-1);
            } else if relative > 0.86 {
                self.turn_page(1);
            } else {
                self.selection = None;
                self.popup = None;
            }
        }
    }

    fn char_at_pos(&self, layout: &Layout, origin: Pos2, pos: Pos2) -> usize {
        let local = Vec2::new(pos.x - origin.x, pos.y - origin.y);
        let cursor: CCursor = layout.galley.cursor_from_pos(local);
        let content_len = layout.ranges.last().map(|range| range.end).unwrap_or(0);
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
        page: PageSpan,
        _page_top: f32,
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
                page,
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
        page: PageSpan,
        _page_top: f32,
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
            paint_char_range(painter, layout, origin, page, start..end, fill);
        }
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
        egui::Area::new(Id::unique("folio-highlight-popup"))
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
                        ui.horizontal(|ui| {
                            for color in &self.colors {
                                let fill = hex_to_color(color).unwrap_or(palette.highlight);
                                let (rect, response) =
                                    ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::click());
                                ui.painter().circle_filled(rect.center(), 10.0, fill);
                                if response.hovered() {
                                    ui.painter().circle_stroke(
                                        rect.center(),
                                        11.5,
                                        Stroke::new(1.5, palette.accent),
                                    );
                                }
                                if response.clicked() {
                                    chosen = Some(color.clone());
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.pending_note)
                                .hint_text("Add a note (optional)")
                                .desired_width(220.0),
                        );
                        ui.horizontal(|ui| {
                            if ui.button("Highlight").clicked() {
                                chosen = Some(
                                    self.colors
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
            let inside = ctx
                .input(|input| input.pointer.interact_pos())
                .map(|pointer| {
                    self.popup
                        .map(|pos| {
                            Rect::from_min_size(pos, Vec2::new(280.0, 120.0)).contains(pointer)
                        })
                        .unwrap_or(false)
                })
                .unwrap_or(false);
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
            let _ = store.record_color(color);
            if let Ok(colors) = store.recent_colors()
                && !colors.is_empty()
            {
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
        let input = ctx.input(|input| {
            (
                input.key_pressed(Key::ArrowRight)
                    || input.key_pressed(Key::PageDown)
                    || input.key_pressed(Key::ArrowDown)
                    || (input.key_pressed(Key::Space) && !input.modifiers.shift),
                input.key_pressed(Key::ArrowLeft)
                    || input.key_pressed(Key::PageUp)
                    || input.key_pressed(Key::ArrowUp)
                    || (input.key_pressed(Key::Space) && input.modifiers.shift),
                input.modifiers.command && input.key_pressed(Key::ArrowRight),
                input.modifiers.command && input.key_pressed(Key::ArrowLeft),
            )
        });
        if input.2 {
            self.next_chapter();
        } else if input.3 {
            self.previous_chapter();
        } else if input.0 {
            self.turn_page(1);
        } else if input.1 {
            self.turn_page(-1);
        }
    }

    fn turn_page(&mut self, direction: i32) {
        self.anim = 1.0;
        self.anim_dir = direction as f32;
        self.selection = None;
        self.popup = None;
        self.last_activity = now_ts();
        let pages = self
            .layout
            .as_ref()
            .map(|layout| layout.pages.len())
            .unwrap_or(1);
        if direction > 0 {
            if self.page + 1 < pages {
                self.page += 1;
            } else if self.chapter + 1 < self.doc.chapters.len() {
                self.chapter += 1;
                self.page = 0;
                self.layout = None;
                self.pending_locator = Some(Locator::new(self.chapter, 0, 0));
                self.go_end = false;
            } else {
                self.set_notice("You have reached the end");
            }
        } else if self.page > 0 {
            self.page -= 1;
        } else if self.chapter > 0 {
            self.chapter -= 1;
            self.layout = None;
            self.pending_locator = None;
            self.go_end = true;
        }
        self.dirty = true;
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
) {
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
        return;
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

fn char_of(layout: &Layout, locator: Locator) -> usize {
    let Some(range) = layout.ranges.get(locator.block) else {
        return layout.prefix;
    };
    let offset = locator.offset.min(range.len());
    layout.prefix + range.start + offset
}

fn page_of_char(layout: &Layout, char: usize) -> usize {
    layout
        .pages
        .iter()
        .position(|page| char < page.end_char.max(page.start_char + 1))
        .unwrap_or(layout.pages.len().saturating_sub(1))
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
    page: PageSpan,
    range: Range<usize>,
    color: Color32,
) {
    let mut row_start = 0usize;
    for (index, placed) in layout.galley.rows.iter().enumerate() {
        let count = placed.row.glyphs.len();
        let row_end = row_start + count;
        if index >= page.first_row
            && index < page.last_row
            && range.start < row_end
            && range.end > row_start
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
        if row_start >= range.end && index >= page.last_row {
            break;
        }
    }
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
        let reader = Reader::new(doc, 1, Locator::default(), vec![], vec![], vec![], 0);
        let mut reader = reader;
        reader.search.query = "brown".into();
        reader.run_search();
        assert_eq!(reader.search.results.len(), 1);
        assert_eq!(reader.search.results[0].offset, 10);
    }
}
