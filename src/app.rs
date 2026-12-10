//! Application shell: library, reading view, history, statistics and settings.

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::NaiveDate;
use eframe::CreationContext;
use egui::{
    Align2, Color32, CursorIcon, FontId, Frame, Id, Key, Layout, Margin, Order, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2,
};

use crate::doc;
use crate::fonts::{self, Families};
use crate::import::{self, Importer};
use crate::model::{Document, Locator};
use crate::reader::{Reader, SearchHit};
use crate::store::{BookRecord, Bookmark, HistoryEntry, Stats, Store};
use crate::theme::{self, FontChoice, Palette, Settings, SortMode, ThemePreset};
use crate::util::{
    format_bytes, format_duration, format_duration_long, hex_to_color, initials, mix, truncate,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Library,
    History,
    Stats,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarTab {
    Contents,
    Bookmarks,
    Highlights,
}

struct Toast {
    text: String,
    created: f64,
}

struct BookmarkDraft {
    locator: Locator,
    page: i64,
    label: String,
    note: String,
}

enum CardAction {
    None,
    Open,
    Remove,
}

pub struct FolioApp {
    settings: Settings,
    applied: Settings,
    families: Families,
    store: Store,
    books: Vec<BookRecord>,
    covers: HashMap<i64, Option<TextureHandle>>,
    importer: Importer,
    reader: Option<Reader>,
    view: View,
    sidebar_tab: SidebarTab,
    library_search: String,
    history: Vec<HistoryEntry>,
    history_dirty: bool,
    history_search: String,
    stats: Stats,
    stats_dirty: bool,
    cache_bytes: u64,
    settings_error: Option<String>,
    bookmark_draft: Option<BookmarkDraft>,
    confirm_remove: Option<(i64, String)>,
    highlight_search: String,
    highlight_color: Option<String>,
    note_target: Option<i64>,
    note_buffer: String,
    toasts: Vec<Toast>,
    time: f64,
}

impl FolioApp {
    pub fn new(cc: &CreationContext<'_>, initial: Vec<PathBuf>) -> Self {
        let settings = Settings::load();
        let families = fonts::install(&cc.egui_ctx, settings.font);
        settings.apply(&cc.egui_ctx, &families);

        let mut errors = Vec::new();
        let store = match Store::open(&Store::database_path()) {
            Ok(store) => store,
            Err(error) => {
                errors.push(format!("Library database unavailable: {error}"));
                Store::open(std::path::Path::new(":memory:"))
                    .expect("in-memory SQLite should always open")
            }
        };

        let mut app = Self {
            applied: settings.clone(),
            settings,
            families,
            store,
            books: Vec::new(),
            covers: HashMap::new(),
            importer: Importer::new(),
            reader: None,
            view: View::Library,
            sidebar_tab: SidebarTab::Contents,
            library_search: String::new(),
            history: Vec::new(),
            history_dirty: true,
            history_search: String::new(),
            stats: Stats::default(),
            stats_dirty: true,
            cache_bytes: 0,
            settings_error: None,
            bookmark_draft: None,
            confirm_remove: None,
            highlight_search: String::new(),
            highlight_color: None,
            note_target: None,
            note_buffer: String::new(),
            toasts: Vec::new(),
            time: 0.0,
        };
        app.reload_books();
        if !initial.is_empty() {
            app.importer.submit(initial, true);
        }
        for error in errors {
            app.toast(error);
        }
        app
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast {
            text: text.into(),
            created: self.time,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    fn reload_books(&mut self) {
        self.books = self.store.list_books().unwrap_or_default();
        self.sort_books();
        let alive: std::collections::HashSet<i64> = self.books.iter().map(|b| b.id).collect();
        self.covers.retain(|id, _| alive.contains(id));
    }

    fn sort_books(&mut self) {
        match self.settings.sort {
            SortMode::RecentlyRead => self
                .books
                .sort_by_key(|book| std::cmp::Reverse(book.last_activity())),
            SortMode::RecentlyAdded => self
                .books
                .sort_by_key(|book| std::cmp::Reverse(book.added_at)),
            SortMode::Title => self.books.sort_by_key(|book| book.title.to_lowercase()),
            SortMode::Author => self.books.sort_by(|a, b| {
                a.author
                    .to_lowercase()
                    .cmp(&b.author.to_lowercase())
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            }),
        }
    }

    fn apply_settings(&mut self, ctx: &egui::Context) {
        if self.applied == self.settings {
            return;
        }
        if self.applied.font != self.settings.font {
            self.families = fonts::install(ctx, self.settings.font);
        }
        if self.applied.sort != self.settings.sort {
            self.sort_books();
        }
        self.settings.apply(ctx, &self.families);
        self.settings.save();
        self.applied = self.settings.clone();
    }

    fn poll_imports(&mut self) {
        let results = self.importer.poll();
        let mut open_id = None;
        for result in results {
            match result.result {
                Ok(document) => {
                    let path = result.path.clone();
                    match self.store.upsert_book(&document) {
                        Ok(id) => {
                            if result.open_when_done {
                                open_id = Some((document, id));
                            }
                            self.reload_books();
                            self.toast(format!("Imported {}", file_name(&path)));
                        }
                        Err(error) => {
                            self.toast(format!("Could not save {}: {error}", file_name(&path)))
                        }
                    }
                }
                Err(error) => self.toast(format!("{}: {error}", file_name(&result.path))),
            }
        }
        if let Some((document, id)) = open_id {
            self.reload_books();
            self.start_reading(document, id);
        }
        if self.importer.pending > 0 {
            // Keep the spinner moving while parsing runs in the background.
            self.time += 0.0;
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            let paths: Vec<PathBuf> = dropped
                .into_iter()
                .filter(|path| import::path_is_book(path))
                .collect();
            if paths.is_empty() {
                self.toast("Those files are not supported");
            } else {
                self.importer.submit(paths, true);
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (open, search, bookmark, settings, escape) = ctx.input(|input| {
            (
                input.modifiers.command && input.key_pressed(Key::O),
                input.modifiers.command && input.key_pressed(Key::F),
                input.modifiers.command && input.key_pressed(Key::B),
                input.modifiers.command && input.key_pressed(Key::Comma),
                input.key_pressed(Key::Escape),
            )
        });
        if open {
            let paths = import::pick_files();
            if !paths.is_empty() {
                self.importer.submit(paths, true);
            }
        }
        if settings {
            self.set_view(View::Settings);
        }
        if let Some(reader) = &mut self.reader {
            if search {
                reader.search.open = true;
                reader.search.focus = true;
            }
            if bookmark {
                self.open_bookmark_draft();
            }
        }
        if escape {
            self.bookmark_draft = None;
            self.confirm_remove = None;
            if let Some(reader) = &mut self.reader {
                reader.search.open = false;
                reader.popup_clear();
            }
        }
    }

    fn set_view(&mut self, view: View) {
        self.view = view;
        match view {
            View::History => self.history_dirty = true,
            View::Stats => self.stats_dirty = true,
            View::Settings => self.cache_bytes = doc::cache_size(),
            View::Library => {}
        }
    }

    fn ensure_view_data(&mut self) {
        if self.view == View::History && self.history_dirty {
            self.history = self.store.history(250).unwrap_or_default();
            self.history_dirty = false;
        }
        if self.view == View::Stats && self.stats_dirty {
            self.stats = self.store.stats(30).unwrap_or_default();
            self.stats_dirty = false;
        }
    }

    fn start_reading(&mut self, document: Document, book_id: i64) {
        if let Some(mut previous) = self.reader.take() {
            previous.close(&self.store);
        }
        let Some(book) = self.books.iter().find(|book| book.id == book_id).cloned() else {
            self.toast("This book is no longer in the library");
            return;
        };
        let locator = book
            .progress
            .as_ref()
            .map(|progress| progress.locator())
            .unwrap_or_default();
        let highlights = self.store.list_highlights(book_id).unwrap_or_default();
        let bookmarks = self.store.list_bookmarks(book_id).unwrap_or_default();
        let mut colors = self.store.recent_colors().unwrap_or_default();
        if colors.is_empty() {
            colors = self.settings.recent_colors.clone();
        }
        let total_seconds = self.store.total_read_seconds(book_id).unwrap_or(0);
        let _ = self.store.mark_opened(book_id);

        self.settings.last_book = Some(book.path.clone());
        self.applied = self.settings.clone();
        self.settings.save();
        let mut reader = Reader::new(
            document,
            book_id,
            locator,
            highlights,
            bookmarks,
            colors,
            total_seconds,
        );
        reader.page = 0;
        self.reader = Some(reader);
        self.sidebar_tab = SidebarTab::Contents;
        self.settings.sidebar_open = true;
        self.note_target = None;
    }

    fn open_book(&mut self, book_id: i64) {
        let Some(book) = self.books.iter().find(|book| book.id == book_id).cloned() else {
            return;
        };
        match doc::load_document(&book.path) {
            Ok(document) => {
                let id = match self.store.upsert_book(&document) {
                    Ok(id) => id,
                    Err(error) => {
                        self.toast(format!("Could not update the library: {error}"));
                        book_id
                    }
                };
                self.reload_books();
                self.start_reading(document, id);
            }
            Err(error) => self.toast(format!("Could not open {}: {error}", book.title)),
        }
    }

    fn back_to_library(&mut self) {
        if let Some(mut reader) = self.reader.take() {
            reader.close(&self.store);
        }
        self.reload_books();
        self.view = View::Library;
        self.history_dirty = true;
        self.stats_dirty = true;
        self.note_target = None;
    }

    fn open_bookmark_draft(&mut self) {
        let Some(reader) = &self.reader else {
            return;
        };
        let locator = reader.current_locator();
        let page = reader.doc.estimated_page(locator);
        let title = if reader.chapter_title(reader.chapter).is_empty() {
            format!("Page {page}")
        } else {
            format!("{} · page {page}", reader.chapter_title(reader.chapter))
        };
        self.bookmark_draft = Some(BookmarkDraft {
            locator,
            page,
            label: title,
            note: String::new(),
        });
    }

    fn ensure_covers(&mut self, ctx: &egui::Context) {
        for book in &self.books {
            if self.covers.contains_key(&book.id) {
                continue;
            }
            let texture = book.cover.as_ref().and_then(|bytes| {
                let image = image::load_from_memory(bytes).ok()?.into_rgba8();
                let size = [image.width() as usize, image.height() as usize];
                let color_image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
                Some(ctx.load_texture(
                    format!("folio-cover-{}", book.id),
                    color_image,
                    TextureOptions::LINEAR,
                ))
            });
            self.covers.insert(book.id, texture);
        }
    }

    // ---------------------------------------------------------------- UI shell

    fn show_top_bar(&mut self, ui: &mut egui::Ui, palette: Palette) {
        let frame = Frame::new()
            .fill(palette.bg)
            .inner_margin(Margin::symmetric(22, 12));
        egui::Panel::top("folio-top").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| {
                if self.reader.is_some() {
                    self.reading_top_bar(ui, palette);
                } else {
                    self.library_top_bar(ui, palette);
                }
            });
        });
    }

    fn library_top_bar(&mut self, ui: &mut egui::Ui, palette: Palette) {
        ui.label(
            RichText::new("Folio")
                .size(23.0)
                .strong()
                .color(palette.text),
        );
        ui.add_space(18.0);
        for (view, label) in [
            (View::Library, "Library"),
            (View::History, "History"),
            (View::Stats, "Statistics"),
            (View::Settings, "Settings"),
        ] {
            if ui
                .selectable_label(self.view == view, RichText::new(label).size(13.5))
                .clicked()
            {
                self.set_view(view);
            }
        }
        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Import books").clicked() {
                let paths = import::pick_files();
                if !paths.is_empty() {
                    self.importer.submit(paths, true);
                }
            }
            if self.importer.pending > 0 {
                ui.spinner();
                ui.label(
                    RichText::new(format!("Importing {}", self.importer.pending))
                        .size(12.0)
                        .color(palette.muted),
                );
            }
            ui.add_space(8.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.library_search)
                    .hint_text("Search your library")
                    .desired_width(190.0),
            );
        });
    }

    fn reading_top_bar(&mut self, ui: &mut egui::Ui, palette: Palette) {
        if ui
            .button(RichText::new("‹  Library").size(13.0))
            .on_hover_text("Back to library (saves your position)")
            .clicked()
        {
            self.back_to_library();
            return;
        }
        let Some(reader) = &self.reader else {
            return;
        };
        let title = truncate(&reader.doc.title, 42);
        let author = truncate(&reader.doc.author, 34);
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.label(RichText::new(title).size(14.5).strong());
            ui.label(RichText::new(author).size(11.5).color(palette.muted));
        });

        ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("Settings").clicked() {
                self.set_view(View::Settings);
            }
            if ui.button("Bookmark").clicked() {
                self.open_bookmark_draft();
            }
            if ui.button("Search").clicked()
                && let Some(reader) = &mut self.reader
            {
                reader.search.open = true;
                reader.search.focus = true;
            }
            let sidebar = self.settings.sidebar_open;
            if ui
                .selectable_label(sidebar, "Contents")
                .on_hover_text("Toggle the table of contents")
                .clicked()
            {
                self.settings.sidebar_open = !sidebar;
            }
            ui.add_space(8.0);
            if ui.small_button("A+").clicked() {
                self.settings.font_size = (self.settings.font_size + 1.0).min(36.0);
            }
            if ui.small_button("A−").clicked() {
                self.settings.font_size = (self.settings.font_size - 1.0).max(12.0);
            }
            if self.importer.pending > 0 {
                ui.spinner();
            }
        });
    }

    fn show_reader(&mut self, ui: &mut egui::Ui, palette: Palette) {
        if self.settings.sidebar_open {
            egui::Panel::left("folio-reader-side")
                .default_size(286.0)
                .resizable(true)
                .frame(
                    Frame::new()
                        .fill(palette.bg)
                        .inner_margin(Margin::symmetric(16, 8)),
                )
                .show(ui, |ui| self.reader_sidebar(ui, palette));
        }
        egui::CentralPanel::default()
            .frame(Frame::new().fill(palette.bg).inner_margin(Margin::same(8)))
            .show(ui, |ui| {
                if let Some(reader) = &mut self.reader {
                    reader.show(ui, &self.settings, &self.families, &palette, &self.store);
                }
            });
    }

    fn reader_sidebar(&mut self, ui: &mut egui::Ui, palette: Palette) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (tab, label) in [
                (SidebarTab::Contents, "Contents"),
                (SidebarTab::Bookmarks, "Marks"),
                (SidebarTab::Highlights, "Notes"),
            ] {
                if ui
                    .selectable_label(self.sidebar_tab == tab, RichText::new(label).size(12.5))
                    .clicked()
                {
                    self.sidebar_tab = tab;
                }
            }
        });
        ui.add_space(6.0);
        ui.separator();

        match self.sidebar_tab {
            SidebarTab::Contents => {
                let chapters: Vec<(usize, String, bool)> = reader
                    .doc
                    .chapters
                    .iter()
                    .enumerate()
                    .map(|(index, chapter)| {
                        (
                            index,
                            if chapter.title.trim().is_empty() {
                                format!("Chapter {}", index + 1)
                            } else {
                                chapter.title.clone()
                            },
                            index == reader.chapter,
                        )
                    })
                    .collect();
                let mut goto = None;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (index, title, current) in &chapters {
                            let response = ui.selectable_label(
                                *current,
                                RichText::new(truncate(title, 46)).size(13.0),
                            );
                            if response.clicked() {
                                goto = Some(*index);
                            }
                        }
                    });
                if let Some(index) = goto {
                    reader.go_to(Locator::new(index, 0, 0));
                }
            }
            SidebarTab::Bookmarks => {
                let bookmarks = reader.bookmarks.clone();
                let mut goto = None;
                let mut remove = None;
                let mut add = false;
                ui.horizontal(|ui| {
                    if ui.button("Add bookmark").clicked() {
                        add = true;
                    }
                    ui.label(
                        RichText::new(format!("{} saved", bookmarks.len()))
                            .size(11.0)
                            .color(palette.faint),
                    );
                });
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if bookmarks.is_empty() {
                            ui.label(
                                RichText::new("Bookmarks you add will appear here.")
                                    .size(12.0)
                                    .color(palette.muted),
                            );
                        }
                        for bookmark in &bookmarks {
                            Frame::new()
                                .fill(palette.surface)
                                .corner_radius(10)
                                .inner_margin(10)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        if ui
                                            .selectable_label(
                                                false,
                                                RichText::new(format!(
                                                    "Page {} · {}",
                                                    bookmark.page,
                                                    truncate(&bookmark.label, 28)
                                                ))
                                                .size(12.5),
                                            )
                                            .clicked()
                                        {
                                            goto = Some(bookmark.clone());
                                        }
                                        ui.with_layout(
                                            Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.small_button("✕").clicked() {
                                                    remove = Some(bookmark.id);
                                                }
                                            },
                                        );
                                    });
                                    if !bookmark.note.trim().is_empty() {
                                        ui.label(
                                            RichText::new(&bookmark.note)
                                                .size(11.5)
                                                .color(palette.muted),
                                        );
                                    }
                                });
                            ui.add_space(4.0);
                        }
                    });
                if add {
                    let locator = reader.current_locator();
                    let page = reader.doc.estimated_page(locator);
                    let chapter = reader.chapter_title(reader.chapter);
                    let label = if chapter.is_empty() {
                        format!("Page {page}")
                    } else {
                        format!("{chapter} · page {page}")
                    };
                    self.bookmark_draft = Some(BookmarkDraft {
                        locator,
                        page,
                        label,
                        note: String::new(),
                    });
                }
                if let Some(bookmark) = goto {
                    reader.go_to(bookmark.locator());
                }
                if let Some(id) = remove {
                    let _ = self.store.delete_bookmark(id);
                    reader.reload_annotations(&self.store);
                }
            }
            SidebarTab::Highlights => {
                let highlights = reader.highlights.clone();
                let mut goto = None;
                let mut remove = None;
                let mut colors: Vec<String> = highlights
                    .iter()
                    .map(|highlight| highlight.color.clone())
                    .collect();
                colors.sort();
                colors.dedup();
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(self.highlight_color.is_none(), "All")
                        .clicked()
                    {
                        self.highlight_color = None;
                    }
                    for color in &colors {
                        let selected = self.highlight_color.as_deref() == Some(color.as_str());
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                        let fill = hex_to_color(color).unwrap_or(palette.highlight);
                        ui.painter().circle_filled(rect.center(), 8.0, fill);
                        if selected {
                            ui.painter().circle_stroke(
                                rect.center(),
                                9.5,
                                Stroke::new(1.5, palette.accent),
                            );
                        }
                        if response.clicked() {
                            self.highlight_color = Some(color.clone());
                        }
                    }
                });
                ui.add(
                    egui::TextEdit::singleline(&mut self.highlight_search)
                        .hint_text("Filter notes and text")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(4.0);
                let filter = self.highlight_search.to_lowercase();
                let color_filter = self.highlight_color.clone();
                let mut note_save = None;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut shown = 0usize;
                        for highlight in &highlights {
                            if let Some(color) = &color_filter
                                && &highlight.color != color
                            {
                                continue;
                            }
                            if !filter.is_empty()
                                && !highlight.text.to_lowercase().contains(&filter)
                                && !highlight.note.to_lowercase().contains(&filter)
                            {
                                continue;
                            }
                            shown += 1;
                            Frame::new()
                                .fill(palette.surface)
                                .corner_radius(10)
                                .inner_margin(10)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        let (rect, _) = ui
                                            .allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                                        ui.painter().circle_filled(
                                            rect.center(),
                                            6.0,
                                            hex_to_color(&highlight.color)
                                                .unwrap_or(palette.highlight),
                                        );
                                        if ui
                                            .selectable_label(
                                                false,
                                                RichText::new(format!(
                                                    "P{} · {}",
                                                    reader.doc.estimated_page(Locator::new(
                                                        highlight.chapter,
                                                        highlight.block,
                                                        highlight.start
                                                    )),
                                                    truncate(&highlight.text, 26)
                                                ))
                                                .size(12.0),
                                            )
                                            .clicked()
                                        {
                                            goto = Some(highlight.clone());
                                        }
                                        ui.with_layout(
                                            Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.small_button("✕").clicked() {
                                                    remove = Some(highlight.id);
                                                }
                                            },
                                        );
                                    });
                                    if self.note_target == Some(highlight.id) {
                                        ui.add(
                                            egui::TextEdit::multiline(&mut self.note_buffer)
                                                .desired_rows(2)
                                                .desired_width(f32::INFINITY),
                                        );
                                        ui.horizontal(|ui| {
                                            if ui.button("Save note").clicked() {
                                                note_save =
                                                    Some((highlight.id, self.note_buffer.clone()));
                                            }
                                            if ui.button("Cancel").clicked() {
                                                self.note_target = None;
                                            }
                                        });
                                    } else if !highlight.note.trim().is_empty() {
                                        ui.label(
                                            RichText::new(&highlight.note)
                                                .size(11.5)
                                                .color(palette.muted),
                                        );
                                        if ui.small_button("Edit note").clicked() {
                                            self.note_target = Some(highlight.id);
                                            self.note_buffer = highlight.note.clone();
                                        }
                                    } else if ui.small_button("Add note").clicked() {
                                        self.note_target = Some(highlight.id);
                                        self.note_buffer.clear();
                                    }
                                });
                            ui.add_space(4.0);
                        }
                        if shown == 0 {
                            ui.label(
                                RichText::new("Select text while reading to create a highlight.")
                                    .size(12.0)
                                    .color(palette.muted),
                            );
                        }
                    });
                if let Some(highlight) = goto {
                    reader.go_to(Locator::new(
                        highlight.chapter,
                        highlight.block,
                        highlight.start,
                    ));
                }
                if let Some(id) = remove {
                    let _ = self.store.delete_highlight(id);
                    if self.note_target == Some(id) {
                        self.note_target = None;
                    }
                    reader.reload_annotations(&self.store);
                }
                if let Some((id, note)) = note_save {
                    let _ = self.store.update_highlight_note(id, note.trim());
                    self.note_target = None;
                    reader.reload_annotations(&self.store);
                }
            }
        }
    }

    // ------------------------------------------------------------------ views

    fn show_library(&mut self, ui: &mut egui::Ui, palette: Palette) {
        self.ensure_covers(ui.ctx());
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg)
                    .inner_margin(Margin::symmetric(28, 16)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Your library")
                                        .size(28.0)
                                        .strong()
                                        .color(palette.text),
                                );
                                let finished = self
                                    .books
                                    .iter()
                                    .filter(|book| book.percent() >= 0.99)
                                    .count();
                                ui.label(
                                    RichText::new(format!(
                                        "{} books · {} in progress · {} finished",
                                        self.books.len(),
                                        self.books
                                            .iter()
                                            .filter(|book| {
                                                book.percent() > 0.0 && book.percent() < 0.99
                                            })
                                            .count(),
                                        finished
                                    ))
                                    .size(12.5)
                                    .color(palette.muted),
                                );
                            });
                            ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                                egui::ComboBox::from_id_salt("library-sort")
                                    .selected_text(
                                        RichText::new(self.settings.sort.label()).size(12.0),
                                    )
                                    .width(150.0)
                                    .show_ui(ui, |ui| {
                                        for mode in SortMode::ALL {
                                            ui.selectable_value(
                                                &mut self.settings.sort,
                                                mode,
                                                mode.label(),
                                            );
                                        }
                                    });
                                ui.label(RichText::new("Sort").size(11.5).color(palette.faint));
                            });
                        });
                        ui.add_space(14.0);

                        if self.books.is_empty() {
                            self.library_empty_state(ui, palette);
                        } else {
                            if let Some(book) = self.continue_reading() {
                                self.continue_card(ui, &book, palette);
                                ui.add_space(18.0);
                            }
                            let filter = self.library_search.to_lowercase();
                            let card_width = 178.0;
                            let books: Vec<BookRecord> = self
                                .books
                                .iter()
                                .filter(|book| {
                                    filter.is_empty()
                                        || book.title.to_lowercase().contains(&filter)
                                        || book.author.to_lowercase().contains(&filter)
                                })
                                .cloned()
                                .collect();
                            let mut open = None;
                            let mut remove = None;
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(18.0, 22.0);
                                for book in &books {
                                    let cover =
                                        self.covers.get(&book.id).and_then(|cover| cover.as_ref());
                                    match book_card(ui, book, cover, &palette, card_width) {
                                        CardAction::Open => open = Some(book.id),
                                        CardAction::Remove => {
                                            remove = Some((book.id, book.title.clone()))
                                        }
                                        CardAction::None => {}
                                    }
                                }
                            });
                            if books.is_empty() {
                                ui.add_space(24.0);
                                ui.label(
                                    RichText::new("No books match that search.")
                                        .size(13.0)
                                        .color(palette.muted),
                                );
                            }
                            if let Some(id) = open {
                                self.open_book(id);
                            }
                            if let Some((id, title)) = remove {
                                self.confirm_remove = Some((id, title));
                            }
                        }
                    });
            });
    }

    fn continue_reading(&self) -> Option<BookRecord> {
        let path = self.settings.last_book.as_ref()?;
        self.books
            .iter()
            .find(|book| &book.path == path)
            .cloned()
            .or_else(|| {
                self.books
                    .iter()
                    .filter(|book| book.progress.is_some())
                    .max_by_key(|book| book.last_activity())
                    .cloned()
            })
    }

    fn continue_card(&mut self, ui: &mut egui::Ui, book: &BookRecord, palette: Palette) {
        let mut open = false;
        Frame::new()
            .fill(mix(palette.surface, palette.accent, 0.08))
            .stroke(Stroke::new(1.0, palette.border))
            .corner_radius(16)
            .inner_margin(18)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("CONTINUE READING")
                                .size(10.5)
                                .strong()
                                .color(palette.accent),
                        );
                        ui.label(RichText::new(&book.title).size(18.0).strong());
                        ui.label(
                            RichText::new(format!(
                                "{} · page {} of {}",
                                truncate(&book.author, 36),
                                book.page(),
                                book.page_estimate.max(book.page())
                            ))
                            .size(12.0)
                            .color(palette.muted),
                        );
                        let percent = book.percent();
                        ui.add_space(6.0);
                        progress_bar(ui, percent, palette, 360.0);
                    });
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Continue").clicked() {
                            open = true;
                        }
                    });
                });
            });
        if open {
            self.open_book(book.id);
        }
    }

    fn library_empty_state(&mut self, ui: &mut egui::Ui, palette: Palette) {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new("A quiet place to read")
                    .size(24.0)
                    .strong()
                    .color(palette.text),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Drop EPUB, PDF, FB2, TXT, Markdown or HTML files anywhere in this window.",
                )
                .size(13.0)
                .color(palette.muted),
            );
            ui.add_space(16.0);
            if ui.button("Choose books…").clicked() {
                let paths = import::pick_files();
                if !paths.is_empty() {
                    self.importer.submit(paths, true);
                }
            }
            ui.add_space(24.0);
            ui.label(
                RichText::new("Everything stays on this device.")
                    .size(11.5)
                    .color(palette.faint),
            );
        });
    }

    fn show_history(&mut self, ui: &mut egui::Ui, palette: Palette) {
        self.history_dirty = true;
        self.ensure_view_data();
        let entries = self.history.clone();
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg)
                    .inner_margin(Margin::symmetric(28, 16)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Reading history")
                                .size(28.0)
                                .strong()
                                .color(palette.text),
                        );
                        ui.label(
                            RichText::new("Sessions grouped by book and the pages you covered")
                                .size(12.5)
                                .color(palette.muted),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.history_search)
                                .hint_text("Filter by book")
                                .desired_width(190.0),
                        );
                    });
                });
                ui.add_space(12.0);
                let filter = self.history_search.to_lowercase();
                let mut open = None;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if entries.is_empty() {
                            ui.add_space(40.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("No reading sessions yet.")
                                        .size(14.0)
                                        .color(palette.muted),
                                );
                                ui.label(
                                    RichText::new(
                                        "Open a book and the time you read will appear here.",
                                    )
                                    .size(12.0)
                                    .color(palette.faint),
                                );
                            });
                        }
                        let mut current_day = String::new();
                        for entry in &entries {
                            if !filter.is_empty()
                                && !entry.title.to_lowercase().contains(&filter)
                                && !entry.author.to_lowercase().contains(&filter)
                            {
                                continue;
                            }
                            if entry.day != current_day {
                                current_day = entry.day.clone();
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new(day_label(&entry.day))
                                        .size(12.0)
                                        .strong()
                                        .color(palette.muted),
                                );
                                ui.add_space(4.0);
                            }
                            Frame::new()
                                .fill(palette.surface)
                                .corner_radius(12)
                                .inner_margin(12)
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        cover_thumb(
                                            ui,
                                            entry.cover.as_deref(),
                                            &entry.title,
                                            palette,
                                        );
                                        ui.add_space(6.0);
                                        ui.vertical(|ui| {
                                            if ui
                                                .selectable_label(
                                                    false,
                                                    RichText::new(truncate(&entry.title, 52))
                                                        .size(14.0)
                                                        .strong(),
                                                )
                                                .clicked()
                                            {
                                                open = Some(entry.book_id);
                                            }
                                            ui.label(
                                                RichText::new(truncate(&entry.author, 40))
                                                    .size(11.5)
                                                    .color(palette.muted),
                                            );
                                            let pages = if entry.start_page == entry.end_page {
                                                format!("Page {}", entry.start_page)
                                            } else {
                                                format!(
                                                    "Pages {}–{}",
                                                    entry.start_page, entry.end_page
                                                )
                                            };
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} · {}",
                                                    pages,
                                                    format_duration(entry.seconds)
                                                ))
                                                .size(11.5)
                                                .color(palette.accent),
                                            );
                                        });
                                    });
                                });
                            ui.add_space(6.0);
                        }
                    });
                if let Some(id) = open {
                    self.open_book(id);
                }
            });
    }

    fn show_stats(&mut self, ui: &mut egui::Ui, palette: Palette) {
        self.stats_dirty = true;
        self.ensure_view_data();
        let stats = self.stats.clone();
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.bg)
                    .inner_margin(Margin::symmetric(28, 16)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Statistics")
                                .size(28.0)
                                .strong()
                                .color(palette.text),
                        );
                        ui.label(
                            RichText::new("A quiet record of the time you spend reading")
                                .size(12.5)
                                .color(palette.muted),
                        );
                        ui.add_space(16.0);

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(14.0, 14.0);
                            metric_card(
                                ui,
                                "Total reading time",
                                &format_duration_long(stats.total_seconds),
                                &format!("{} sessions", stats.session_count),
                                palette,
                            );
                            metric_card(
                                ui,
                                "Pages traveled",
                                &format!("{}", stats.pages_read),
                                "Across all sessions",
                                palette,
                            );
                            metric_card(
                                ui,
                                "Books opened",
                                &format!("{}", stats.books_touched),
                                "At least one session each",
                                palette,
                            );
                            metric_card(
                                ui,
                                "Current streak",
                                &format!("{} days", stats.streak),
                                &format!("{} active days total", stats.days_active),
                                palette,
                            );
                        });

                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Last 30 days")
                                        .size(13.5)
                                        .strong()
                                        .color(palette.text),
                                );
                                ui.label(
                                    RichText::new(match &stats.best_day {
                                        Some((day, seconds)) => format!(
                                            "Best day: {} · {}",
                                            day_label(day),
                                            format_duration(*seconds)
                                        ),
                                        None => "No activity recorded yet".to_string(),
                                    })
                                    .size(11.5)
                                    .color(palette.muted),
                                );
                            });
                        });
                        ui.add_space(8.0);
                        Frame::new()
                            .fill(palette.surface)
                            .corner_radius(16)
                            .inner_margin(18)
                            .show(ui, |ui| {
                                daily_chart(ui, &stats.daily, palette);
                            });

                        ui.add_space(16.0);
                        ui.label(
                            RichText::new("Most read")
                                .size(13.5)
                                .strong()
                                .color(palette.text),
                        );
                        ui.add_space(6.0);
                        Frame::new()
                            .fill(palette.surface)
                            .corner_radius(16)
                            .inner_margin(14)
                            .show(ui, |ui| {
                                if stats.top_books.is_empty() {
                                    ui.label(
                                        RichText::new("Start reading to build this list.")
                                            .size(12.0)
                                            .color(palette.muted),
                                    );
                                }
                                let max = stats
                                    .top_books
                                    .iter()
                                    .map(|(_, _, seconds)| *seconds)
                                    .max()
                                    .unwrap_or(1);
                                for (index, (title, author, seconds)) in
                                    stats.top_books.iter().enumerate()
                                {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("{}", index + 1))
                                                .size(11.0)
                                                .color(palette.faint),
                                        );
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(truncate(title, 46))
                                                    .size(13.0)
                                                    .strong(),
                                            );
                                            ui.label(
                                                RichText::new(truncate(author, 40))
                                                    .size(11.0)
                                                    .color(palette.muted),
                                            );
                                            progress_bar(
                                                ui,
                                                *seconds as f32 / max.max(1) as f32,
                                                palette,
                                                280.0,
                                            );
                                        });
                                        ui.with_layout(
                                            Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(format_duration(*seconds))
                                                        .size(11.5)
                                                        .color(palette.muted),
                                                );
                                            },
                                        );
                                    });
                                    ui.add_space(6.0);
                                }
                            });
                    });
            });
    }

    fn show_settings(&mut self, ui: &mut egui::Ui, palette: Palette) {
        let mut font_changed = false;
        egui::CentralPanel::default()
            .frame(Frame::new().fill(palette.bg).inner_margin(Margin::symmetric(28, 16)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Settings")
                                .size(28.0)
                                .strong()
                                .color(palette.text),
                        );
                        ui.label(
                            RichText::new("Make Folio feel like your own reading room")
                                .size(12.5)
                                .color(palette.muted),
                        );
                        ui.add_space(16.0);

                        section(ui, "Theme", palette, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(14.0, 10.0);
                                for preset in ThemePreset::ALL {
                                    let preview = if preset == ThemePreset::Custom {
                                        Palette::from_custom(&self.settings.custom)
                                    } else {
                                        Palette::preset(preset)
                                    };
                                    let selected = self.settings.theme == preset;
                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(66.0, 66.0),
                                        Sense::click(),
                                    );
                                    let painter = ui.painter();
                                    painter.rect_filled(rect, 12, preview.bg);
                                    painter.rect_filled(
                                        rect.shrink(9.0),
                                        7,
                                        preview.surface,
                                    );
                                    painter.circle_filled(rect.center(), 7.0, preview.accent);
                                    if selected {
                                        painter.rect_stroke(
                                            rect,
                                            12,
                                            Stroke::new(2.0, palette.accent),
                                            StrokeKind::Inside,
                                        );
                                    } else if response.hovered() {
                                        painter.rect_stroke(
                                            rect,
                                            12,
                                            Stroke::new(1.0, palette.border),
                                            StrokeKind::Inside,
                                        );
                                    }
                                    if response.clicked() {
                                        self.settings.theme = preset;
                                    }
                                    ui.vertical(|ui| {
                                        ui.set_width(66.0);
                                        ui.label(
                                            RichText::new(preset.label())
                                                .size(11.0)
                                                .color(if selected {
                                                    palette.text
                                                } else {
                                                    palette.muted
                                                }),
                                        );
                                    });
                                }
                            });

                            if self.settings.theme == ThemePreset::Custom {
                                ui.add_space(10.0);
                                let mut changed = false;
                                let custom = &mut self.settings.custom;
                                changed |= color_row(ui, "Background", &mut custom.background);
                                changed |= color_row(ui, "Page", &mut custom.surface);
                                changed |= color_row(ui, "Text", &mut custom.text);
                                changed |= color_row(ui, "Accent", &mut custom.accent);
                                changed |= color_row(ui, "Highlight", &mut custom.highlight);
                                if changed {
                                    self.settings_error = None;
                                }
                            }
                        });

                        ui.add_space(12.0);
                        section(ui, "Typography", palette, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Typeface");
                                egui::ComboBox::from_id_salt("font-choice")
                                    .selected_text(self.settings.font.label())
                                    .width(180.0)
                                    .show_ui(ui, |ui| {
                                        for choice in FontChoice::ALL {
                                            if ui
                                                .selectable_value(
                                                    &mut self.settings.font,
                                                    choice,
                                                    choice.label(),
                                                )
                                                .clicked()
                                            {
                                                font_changed = true;
                                            }
                                        }
                                    });
                                ui.label(
                                    RichText::new(if self.families.serif {
                                        "Reader serif loaded"
                                    } else {
                                        "Using the built-in font"
                                    })
                                    .size(11.0)
                                    .color(palette.faint),
                                );
                            });
                            ui.add(
                                egui::Slider::new(&mut self.settings.font_size, 12.0..=34.0)
                                    .text("Text size")
                                    .suffix(" pt"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.settings.line_spacing, 1.1..=2.4)
                                    .text("Line spacing")
                                    .fixed_decimals(2),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.settings.page_width, 420.0..=980.0)
                                    .text("Page width")
                                    .suffix(" pt"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.settings.page_padding, 20.0..=80.0)
                                    .text("Page margins")
                                    .suffix(" pt"),
                            );
                            ui.checkbox(&mut self.settings.animate_pages, "Animate page turns");
                            ui.add_space(8.0);
                            Frame::new()
                                .fill(palette.bg)
                                .stroke(Stroke::new(1.0, palette.border))
                                .corner_radius(12)
                                .inner_margin(16)
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(
                                            "The quiet room, the turning page — a reader should disappear.",
                                        )
                                        .font(FontId::new(
                                            self.settings.body_size(),
                                            self.families.regular.clone(),
                                        ))
                                        .color(palette.text),
                                    );
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(
                                            "Bold, italic and links all use the same typeface.",
                                        )
                                        .font(FontId::new(
                                            self.settings.body_size() * 0.85,
                                            self.families.italic.clone(),
                                        ))
                                        .color(palette.muted),
                                    );
                                });
                        });

                        ui.add_space(12.0);
                        section(ui, "Data", palette, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Parsed cache: {}",
                                        format_bytes(self.cache_bytes)
                                    ))
                                    .size(12.0)
                                    .color(palette.muted),
                                );
                                if ui.button("Clear cache").clicked() {
                                    match doc::clear_cache() {
                                        Ok(()) => {
                                            self.cache_bytes = 0;
                                            self.toast("Parsed cache cleared");
                                        }
                                        Err(error) => {
                                            self.toast(format!("Could not clear cache: {error}"))
                                        }
                                    }
                                }
                                if ui.button("Open data folder").clicked() {
                                    open_folder(&crate::util::data_dir());
                                }
                            });
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "Library database: {}",
                                    Store::database_path().display()
                                ))
                                .size(11.0)
                                .color(palette.faint),
                            );
                            ui.label(
                                RichText::new("Books are never uploaded anywhere.")
                                    .size(11.0)
                                    .color(palette.faint),
                            );
                        });

                        ui.add_space(12.0);
                        section(ui, "About", palette, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Folio 0.1.0")
                                        .size(13.0)
                                        .strong()
                                        .color(palette.text),
                                );
                                ui.label(
                                    RichText::new("EPUB · PDF · FB2 · TXT · Markdown · HTML")
                                        .size(11.5)
                                        .color(palette.muted),
                                );
                            });
                            ui.label(
                                RichText::new(
                                    "Built with Rust, egui and wgpu. Your reading data is stored locally.",
                                )
                                .size(11.5)
                                .color(palette.faint),
                            );
                        });
                        ui.add_space(30.0);
                    });
            });
        if font_changed {
            let ctx = ui.ctx().clone();
            self.families = fonts::install(&ctx, self.settings.font);
        }
    }

    // ---------------------------------------------------------------- dialogs

    fn show_dialogs(&mut self, ctx: &egui::Context, palette: Palette) {
        self.search_dialog(ctx, palette);
        self.bookmark_dialog(ctx, palette);
        self.remove_dialog(ctx, palette);
    }

    fn search_dialog(&mut self, ctx: &egui::Context, palette: Palette) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        if !reader.search.open {
            return;
        }
        let mut open = true;
        let mut window_open = true;
        let mut hit: Option<SearchHit> = None;
        let mut run_search = false;
        egui::Window::new("Find in book")
            .open(&mut window_open)
            .collapsible(false)
            .resizable(true)
            .default_size([560.0, 440.0])
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                Frame::new()
                    .fill(palette.surface)
                    .corner_radius(16)
                    .inner_margin(16)
                    .stroke(Stroke::new(1.0, palette.border)),
            )
            .show(ctx, |ui| {
                let response = ui.add(
                    egui::TextEdit::singleline(&mut reader.search.query)
                        .hint_text("Search this book…")
                        .desired_width(f32::INFINITY),
                );
                if reader.search.focus {
                    response.request_focus();
                    reader.search.focus = false;
                }
                if response.changed() {
                    run_search = true;
                }
                if response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter)) {
                    run_search = true;
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("{} matches", reader.search.results.len()))
                        .size(11.0)
                        .color(palette.faint),
                );
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height(330.0)
                    .show(ui, |ui| {
                        if reader.search.results.is_empty() {
                            ui.label(
                                RichText::new("Type at least two characters to search.")
                                    .size(12.0)
                                    .color(palette.muted),
                            );
                        }
                        for result in &reader.search.results {
                            let label = format!(
                                "{}\n{}",
                                truncate(&result.chapter_title, 60),
                                result.snippet
                            );
                            let response =
                                ui.selectable_label(false, RichText::new(label).size(12.0));
                            if response.clicked() {
                                hit = Some(result.clone());
                            }
                        }
                    });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Find").clicked() {
                        run_search = true;
                    }
                    if ui.button("Close").clicked() {
                        open = false;
                    }
                });
            });
        if run_search {
            reader.run_search();
        }
        if let Some(hit) = hit {
            reader.go_to_hit(&hit);
            open = false;
        }
        reader.search.open = open && window_open;
    }

    fn bookmark_dialog(&mut self, ctx: &egui::Context, palette: Palette) {
        let Some(draft) = &mut self.bookmark_draft else {
            return;
        };
        let mut window_open = true;
        let mut save = false;
        let mut cancel = false;
        egui::Window::new("Add bookmark")
            .open(&mut window_open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                Frame::new()
                    .fill(palette.surface)
                    .corner_radius(16)
                    .inner_margin(18)
                    .stroke(Stroke::new(1.0, palette.border)),
            )
            .show(ctx, |ui| {
                ui.set_width(360.0);
                ui.label(
                    RichText::new(format!("Page {}", draft.page))
                        .size(11.5)
                        .color(palette.faint),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut draft.label)
                        .hint_text("Title")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::TextEdit::multiline(&mut draft.note)
                        .hint_text("Description (optional)")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Save bookmark").clicked() {
                        save = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if save {
            let book_id = self.reader.as_ref().map(|reader| reader.book_id);
            if let Some(book_id) = book_id {
                let _ = self.store.add_bookmark(
                    book_id,
                    draft.locator,
                    draft.page,
                    draft.label.trim(),
                    draft.note.trim(),
                );
                if let Some(reader) = &mut self.reader {
                    reader.reload_annotations(&self.store);
                    reader.set_notice("Bookmark saved");
                }
                self.toast("Bookmark saved");
            }
            self.bookmark_draft = None;
        } else if cancel || !window_open {
            self.bookmark_draft = None;
        }
    }

    fn remove_dialog(&mut self, ctx: &egui::Context, palette: Palette) {
        let Some((id, title)) = self.confirm_remove.clone() else {
            return;
        };
        let mut open = true;
        let mut window_open = true;
        let mut remove = false;
        egui::Window::new("Remove book")
            .open(&mut window_open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                Frame::new()
                    .fill(palette.surface)
                    .corner_radius(16)
                    .inner_margin(18)
                    .stroke(Stroke::new(1.0, palette.border)),
            )
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("Remove “{}” from your library?", truncate(&title, 60)))
                        .size(13.0),
                );
                ui.label(
                    RichText::new(
                        "Progress, bookmarks and highlights for this book will be deleted. The original file is untouched.",
                    )
                    .size(11.5)
                    .color(palette.muted),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Remove").clicked() {
                        remove = true;
                    }
                    if ui.button("Cancel").clicked() {
                        open = false;
                    }
                });
            });
        if remove {
            let _ = self.store.remove_book(id);
            self.reload_books();
            self.toast("Book removed");
            self.confirm_remove = None;
        } else if !open || !window_open {
            self.confirm_remove = None;
        }
    }

    fn draw_toasts(&mut self, ctx: &egui::Context, palette: Palette) {
        if self.toasts.is_empty() {
            return;
        }
        egui::Area::new(Id::unique("folio-toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-22.0, -22.0))
            .show(ctx, |ui| {
                for toast in &self.toasts {
                    Frame::new()
                        .fill(palette.surface)
                        .stroke(Stroke::new(1.0, palette.border))
                        .corner_radius(12)
                        .inner_margin(12)
                        .shadow(egui::epaint::Shadow {
                            offset: [0, 4],
                            blur: 18,
                            spread: 0,
                            color: palette.shadow,
                        })
                        .show(ui, |ui| {
                            ui.label(RichText::new(&toast.text).size(12.5));
                        });
                    ui.add_space(6.0);
                }
            });
        self.toasts.retain(|toast| self.time - toast.created < 4.2);
        if !self.toasts.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    fn draw_drop_overlay(&mut self, ctx: &egui::Context, palette: Palette) {
        let hovering = ctx.input(|input| !input.raw.hovered_files.is_empty());
        if !hovering {
            return;
        }
        let painter = ctx.layer_painter(egui::LayerId::new(
            Order::Foreground,
            Id::unique("folio-drop"),
        ));
        let rect = ctx.content_rect();
        painter.rect_filled(rect, 0, Color32::from_black_alpha(110));
        let inner = rect.shrink(40.0);
        painter.rect(
            inner,
            20,
            palette.surface,
            Stroke::new(2.0, palette.accent),
            StrokeKind::Inside,
        );
        painter.text(
            inner.center(),
            Align2::CENTER_CENTER,
            "Drop books to add them to Folio",
            FontId::new(22.0, egui::FontFamily::Proportional),
            palette.text,
        );
        painter.text(
            inner.center() + Vec2::new(0.0, 32.0),
            Align2::CENTER_CENTER,
            "EPUB · PDF · FB2 · TXT · Markdown · HTML",
            FontId::new(12.0, egui::FontFamily::Proportional),
            palette.muted,
        );
    }
}

impl eframe::App for FolioApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.time = ctx.input(|input| input.time);
        self.poll_imports();
        self.handle_dropped_files(&ctx);
        self.apply_settings(&ctx);
        self.handle_shortcuts(&ctx);

        let palette = self.settings.palette();
        ui.painter().rect_filled(ui.max_rect(), 0, palette.bg);

        self.show_top_bar(ui, palette);
        if self.reader.is_some() {
            self.show_reader(ui, palette);
        } else {
            match self.view {
                View::Library => self.show_library(ui, palette),
                View::History => self.show_history(ui, palette),
                View::Stats => self.show_stats(ui, palette),
                View::Settings => self.show_settings(ui, palette),
            }
        }
        self.show_dialogs(&ctx, palette);
        self.draw_toasts(&ctx, palette);
        self.draw_drop_overlay(&ctx, palette);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn save(&mut self, _storage: &mut dyn eframe::Storage) {
        self.settings.save();
    }

    fn on_exit(&mut self) {
        if let Some(mut reader) = self.reader.take() {
            reader.close(&self.store);
        }
        self.settings.save();
    }
}

// ---------------------------------------------------------------- components

fn section(ui: &mut egui::Ui, title: &str, palette: Palette, add: impl FnOnce(&mut egui::Ui)) {
    ui.label(RichText::new(title).size(13.5).strong().color(palette.text));
    ui.add_space(6.0);
    Frame::new()
        .fill(palette.surface)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(16)
        .inner_margin(18)
        .show(ui, |ui| {
            ui.set_width(ui.available_width().min(760.0));
            add(ui);
        });
    ui.add_space(8.0);
}

fn color_row(ui: &mut egui::Ui, label: &str, hex: &mut String) -> bool {
    let mut rgb = hex_to_color(hex)
        .map(|color| [color.r(), color.g(), color.b()])
        .unwrap_or([255, 255, 255]);
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add_sized(
            [110.0, 20.0],
            egui::Label::new(RichText::new(label).size(12.0)),
        );
        if ui.color_edit_button_srgb(&mut rgb).changed() {
            *hex = format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
            changed = true;
        }
        ui.monospace(RichText::new(hex.to_uppercase()).size(11.0));
    });
    changed
}

fn metric_card(ui: &mut egui::Ui, label: &str, value: &str, detail: &str, palette: Palette) {
    Frame::new()
        .fill(palette.surface)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(16)
        .inner_margin(16)
        .show(ui, |ui| {
            ui.set_width(170.0);
            ui.label(
                RichText::new(label.to_uppercase())
                    .size(9.5)
                    .strong()
                    .color(palette.faint),
            );
            ui.label(RichText::new(value).size(22.0).strong().color(palette.text));
            ui.label(RichText::new(detail).size(10.5).color(palette.muted));
        });
}

fn book_card(
    ui: &mut egui::Ui,
    book: &BookRecord,
    cover: Option<&TextureHandle>,
    palette: &Palette,
    width: f32,
) -> CardAction {
    let mut action = CardAction::None;
    let frame = Frame::new()
        .fill(palette.surface)
        .corner_radius(16)
        .inner_margin(10)
        .shadow(egui::epaint::Shadow {
            offset: [0, 3],
            blur: 16,
            spread: 0,
            color: palette.shadow,
        });
    let inner = frame.show(ui, |ui| {
        ui.set_width(width);
        let cover_height = width * 1.35;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, cover_height), Sense::hover());
        paint_cover(ui, rect, book, cover, palette);
        ui.add_space(9.0);
        let title = ui.add(
            egui::Label::new(
                RichText::new(truncate(&book.title, 44))
                    .size(13.5)
                    .strong()
                    .color(palette.text),
            )
            .wrap(),
        );
        title.on_hover_text(&book.title);
        ui.label(
            RichText::new(truncate(&book.author, 38))
                .size(11.0)
                .color(palette.muted),
        );
        ui.add_space(6.0);
        progress_bar(ui, book.percent(), *palette, width - 20.0);
        ui.add_space(2.0);
        let caption = if book.percent() > 0.0 {
            format!("{:.0}% · page {}", book.percent() * 100.0, book.page())
        } else {
            format!(
                "{} · {}",
                book.format,
                format_bytes(book.total_chars as u64)
            )
        };
        ui.label(RichText::new(caption).size(10.0).color(palette.faint));
    });
    let response = ui
        .interact(
            inner.response.rect,
            ui.scope_id().with(("folio-book", book.id)),
            Sense::click(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    response.context_menu(|ui| {
        if ui.button("Open").clicked() {
            action = CardAction::Open;
            ui.close();
        }
        if ui.button("Remove from library").clicked() {
            action = CardAction::Remove;
            ui.close();
        }
    });
    if response.hovered() {
        ui.painter().rect_stroke(
            inner.response.rect,
            16,
            Stroke::new(1.0, mix(palette.border, palette.accent, 0.55)),
            StrokeKind::Inside,
        );
    }
    if response.clicked() {
        action = CardAction::Open;
    }
    action
}

fn paint_cover(
    ui: &egui::Ui,
    rect: Rect,
    book: &BookRecord,
    cover: Option<&TextureHandle>,
    palette: &Palette,
) {
    let painter = ui.painter();
    if let Some(texture) = cover {
        let size = texture.resolution_vec2();
        let scale = (rect.width() / size.x)
            .max(rect.height() / size.y)
            .max(0.001);
        let image_rect = Rect::from_center_size(rect.center(), size * scale);
        let clipped = painter.with_clip_rect(rect);
        clipped.image(
            texture.id(),
            image_rect,
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        painter.rect_stroke(
            rect,
            12,
            Stroke::new(1.0, Color32::from_black_alpha(28)),
            StrokeKind::Inside,
        );
    } else {
        painter.rect_filled(rect, 12, mix(palette.surface, palette.accent, 0.22));
        let stripe = Rect::from_min_size(
            Pos2::new(rect.left(), rect.top() + rect.height() * 0.18),
            Vec2::new(6.0, rect.height() * 0.64),
        );
        painter.rect_filled(stripe, 3, mix(palette.accent, palette.text, 0.1));
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            initials(&book.title),
            FontId::new(rect.width() * 0.28, egui::FontFamily::Proportional),
            mix(palette.text, palette.surface, 0.15),
        );
        painter.text(
            Pos2::new(rect.center().x, rect.bottom() - 18.0),
            Align2::CENTER_CENTER,
            book.format.clone(),
            FontId::new(9.0, egui::FontFamily::Proportional),
            palette.faint,
        );
    }
}

fn cover_thumb(ui: &mut egui::Ui, cover: Option<&[u8]>, title: &str, palette: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(38.0, 52.0), Sense::hover());
    let painter = ui.painter();
    if let Some(bytes) = cover
        && let Ok(image) = image::load_from_memory(bytes)
    {
        let image = image.to_rgba8();
        let size = [image.width() as usize, image.height() as usize];
        let color_image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
        let texture = ui.ctx().load_texture(
            format!(
                "folio-thumb-{}",
                crate::doc::cache_key(std::path::Path::new(title), 0, 0,)
            ),
            color_image,
            TextureOptions::LINEAR,
        );
        {
            let image_size = texture.resolution_vec2();
            let scale = (rect.width() / image_size.x)
                .max(rect.height() / image_size.y)
                .max(0.001);
            painter.with_clip_rect(rect).image(
                texture.id(),
                Rect::from_center_size(rect.center(), image_size * scale),
                Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            return;
        }
    }
    painter.rect_filled(rect, 6, mix(palette.surface, palette.accent, 0.25));
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        initials(title),
        FontId::new(13.0, egui::FontFamily::Proportional),
        palette.text,
    );
}

fn progress_bar(ui: &mut egui::Ui, percent: f32, palette: Palette, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 4.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 2, mix(palette.surface, palette.text, 0.1));
    let percent = percent.clamp(0.0, 1.0);
    if percent > 0.0 {
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(rect.width() * percent, rect.height())),
            2,
            palette.accent,
        );
    }
}

fn daily_chart(ui: &mut egui::Ui, daily: &[(String, i64)], palette: Palette) {
    let desired = Vec2::new(ui.available_width().min(900.0), 170.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter();
    if daily.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "No activity yet",
            FontId::new(12.0, egui::FontFamily::Proportional),
            palette.muted,
        );
        return;
    }
    let max = daily
        .iter()
        .map(|(_, seconds)| *seconds)
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let label_height = 20.0;
    let chart = Rect::from_min_max(
        rect.min + Vec2::new(0.0, 8.0),
        Pos2::new(rect.right(), rect.bottom() - label_height),
    );
    let count = daily.len().max(1) as f32;
    let gap = 4.0;
    let bar_width = ((chart.width() - gap * (count - 1.0)) / count).max(2.0);
    for (index, (day, seconds)) in daily.iter().enumerate() {
        let height = (chart.height() * (*seconds as f32 / max)).max(2.0);
        let x = chart.left() + index as f32 * (bar_width + gap);
        let bar = Rect::from_min_max(
            Pos2::new(x, chart.bottom() - height),
            Pos2::new(x + bar_width, chart.bottom()),
        );
        let active = *seconds > 0;
        painter.rect_filled(
            bar,
            3.0,
            if active {
                palette.accent
            } else {
                mix(palette.surface, palette.text, 0.08)
            },
        );
        if index % 5 == 0 || index + 1 == daily.len() {
            let label = day.get(5..).unwrap_or(day);
            painter.text(
                Pos2::new(bar.center().x, chart.bottom() + 4.0),
                Align2::CENTER_TOP,
                label,
                FontId::new(9.0, egui::FontFamily::Proportional),
                palette.faint,
            );
        }
    }
}

fn day_label(day: &str) -> String {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .map(|date| date.format("%A, %b %-d").to_string())
        .unwrap_or_else(|_| day.to_string())
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("book")
        .to_string()
}

fn open_folder(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer").arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

// Silence unused-import warnings for items kept for future features.
#[allow(dead_code)]
fn _keep(_: Bookmark, _: theme::SortMode) {}
