//! Application shell: library, reading view, history, statistics and settings.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use chrono::NaiveDate;
use eframe::CreationContext;
use egui::{
    Align2, Color32, CursorIcon, FontId, Frame, Id, Key, Layout, Margin, Order, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2,
};

use crate::annotations;
use crate::doc;
use crate::fonts::{self, Families};
use crate::import::{self, Importer};
use crate::model::{Document, Locator};
use crate::reader::{Reader, SearchHit};
use crate::store::{BookRecord, HistoryEntry, Stats, Store};
use crate::theme::{
    self, Columns, FontChoice, Palette, ReadingMode, Settings, SortMode, ThemePreset,
};
use crate::util::{format_bytes, format_duration, hex_to_color, initials, mix, truncate};

/// Longest edge used when decoding a cover into a GPU texture. The database
/// keeps a 640x960 normalized cover, but the library only ever displays small
/// cards, so uploading a downscaled copy saves a lot of idle VRAM/RAM.
const COVER_TEXTURE_MAX: u32 = 320;
const THUMB_TEXTURE_MAX: u32 = 96;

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
    /// Errors stay on screen longer and can be dismissed with a click.
    error: bool,
}

impl Toast {
    fn lifetime(&self) -> f64 {
        if self.error { 12.0 } else { 4.2 }
    }
}

struct BookmarkDraft {
    locator: Locator,
    page: i64,
    label: String,
    note: String,
}

/// A parsed annotations file waiting for the user to confirm that it belongs
/// to a different book than the one currently open.
struct PendingImport {
    file: annotations::AnnotationFile,
    file_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnnotationAction {
    ExportJson,
    ExportMarkdown,
    Import,
}

/// A book parse that is running on a background thread.
struct OpenJob {
    book_id: i64,
    title: String,
    receiver: Receiver<Result<Document, String>>,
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
    thumbs: HashMap<i64, Option<TextureHandle>>,
    importer: Importer,
    open_job: Option<OpenJob>,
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
    pending_import: Option<PendingImport>,
    confirm_remove: Option<(i64, String)>,
    highlight_search: String,
    highlight_color: Option<String>,
    note_target: Option<i64>,
    note_buffer: String,
    user_colors: Vec<String>,
    custom_rgb: [u8; 3],
    custom_hex: String,
    toasts: Vec<Toast>,
    time: f64,
}

impl FolioApp {
    pub fn new(cc: &CreationContext<'_>, initial: Vec<PathBuf>) -> Self {
        let settings = Settings::load();
        let families = fonts::install(&cc.egui_ctx, settings.font, settings.custom_font.as_deref());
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
            thumbs: HashMap::new(),
            importer: Importer::new(),
            open_job: None,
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
            pending_import: None,
            confirm_remove: None,
            highlight_search: String::new(),
            highlight_color: None,
            note_target: None,
            note_buffer: String::new(),
            user_colors: Vec::new(),
            custom_rgb: [246, 211, 101],
            custom_hex: "#F6D365".into(),
            toasts: Vec::new(),
            time: 0.0,
        };
        app.ensure_user_colors();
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
            error: false,
        });
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    fn toast_error(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast {
            text: text.into(),
            created: self.time,
            error: true,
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
        self.thumbs.retain(|id, _| alive.contains(id));
    }

    fn ensure_user_colors(&mut self) {
        self.user_colors = self
            .store
            .recent_colors(self.settings.color_history_limit())
            .unwrap_or_default();
    }

    /// Load and cache the full-size card cover for one book.
    fn ensure_cover(&mut self, ctx: &egui::Context, book_id: i64) {
        if self.covers.contains_key(&book_id) {
            return;
        }
        let texture = self
            .store
            .book_cover(book_id)
            .ok()
            .flatten()
            .and_then(|bytes| {
                decode_texture(
                    ctx,
                    format!("folio-cover-{book_id}"),
                    &bytes,
                    COVER_TEXTURE_MAX,
                )
            });
        self.covers.insert(book_id, texture);
    }

    /// Load and cache a small cover for the history list.
    fn ensure_thumb(&mut self, ctx: &egui::Context, book_id: i64) {
        if self.thumbs.contains_key(&book_id) {
            return;
        }
        let texture = self
            .store
            .book_cover(book_id)
            .ok()
            .flatten()
            .and_then(|bytes| {
                decode_texture(
                    ctx,
                    format!("folio-thumb-{book_id}"),
                    &bytes,
                    THUMB_TEXTURE_MAX,
                )
            });
        self.thumbs.insert(book_id, texture);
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
        let color_limit_changed =
            self.applied.color_history_limit() != self.settings.color_history_limit();
        if self.applied.font != self.settings.font
            || self.applied.custom_font != self.settings.custom_font
        {
            self.families = fonts::install(
                ctx,
                self.settings.font,
                self.settings.custom_font.as_deref(),
            );
        }
        if self.applied.sort != self.settings.sort {
            self.sort_books();
        }
        self.settings.apply(ctx, &self.families);
        self.settings.save();
        self.applied = self.settings.clone();
        if color_limit_changed {
            let _ = self.store.prune_colors(self.settings.color_history_limit());
            self.ensure_user_colors();
            if let Some(reader) = &mut self.reader {
                reader.color_limit = self.settings.color_history_limit();
                reader.colors = self.user_colors.clone();
            }
        }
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
                            self.covers.remove(&id);
                            self.thumbs.remove(&id);
                            self.history_dirty = true;
                            self.stats_dirty = true;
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
            self.pending_import = None;
            self.confirm_remove = None;
            if let Some(reader) = &mut self.reader {
                reader.search.open = false;
                reader.popup_clear();
            }
        }
    }

    fn set_view(&mut self, view: View) {
        // The reader is a full-screen mode rather than a `View`. Leave it (and
        // persist progress) before showing a library-level screen such as
        // Settings, otherwise the click appears to do nothing.
        if self.reader.is_some() && view != View::Library {
            self.back_to_library();
        }
        if self.view == view {
            return;
        }
        self.view = view;
        match view {
            View::History | View::Stats | View::Library => {}
            View::Settings => {
                self.cache_bytes = doc::cache_size();
                self.ensure_user_colors();
            }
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
        if let Some(mut previous) = self.reader.take()
            && previous.close(&self.store)
        {
            self.history_dirty = true;
            self.stats_dirty = true;
        }
        let (path, locator) = {
            let Some(book) = self.books.iter().find(|book| book.id == book_id) else {
                self.toast("This book is no longer in the library");
                return;
            };
            (
                book.path.clone(),
                book.progress
                    .as_ref()
                    .map(|progress| progress.locator())
                    .unwrap_or_default(),
            )
        };
        let highlights = self.store.list_highlights(book_id).unwrap_or_default();
        let bookmarks = self.store.list_bookmarks(book_id).unwrap_or_default();
        let colors = self
            .store
            .recent_colors(self.settings.color_history_limit())
            .unwrap_or_default();
        let total_seconds = self.store.total_read_seconds(book_id).unwrap_or(0);
        let _ = self.store.mark_opened(book_id);
        // Refresh metadata (page estimate, character count) for books imported
        // before the page model changed. Progress is preserved by the upsert.
        let _ = self.store.upsert_book(&document);

        self.settings.last_book = Some(path);
        self.applied = self.settings.clone();
        self.settings.save();
        let reader = Reader::new(
            document,
            book_id,
            locator,
            highlights,
            bookmarks,
            colors,
            self.settings.color_history_limit(),
            total_seconds,
        );
        self.reader = Some(reader);
        self.sidebar_tab = SidebarTab::Contents;
        self.settings.sidebar_open = true;
        self.note_target = None;
        self.pending_import = None;
        self.ensure_user_colors();
    }

    /// Start parsing a book on a background thread. The UI keeps painting and
    /// shows a spinner until [`Self::poll_open`] receives the result.
    fn open_book(&mut self, book_id: i64) {
        if self
            .open_job
            .as_ref()
            .is_some_and(|job| job.book_id == book_id)
        {
            return;
        }
        let Some(book) = self.books.iter().find(|book| book.id == book_id) else {
            return;
        };
        let path = book.path.clone();
        let title = book.title.clone();
        let (sender, receiver) = channel();
        std::thread::Builder::new()
            .name("folio-open".into())
            .spawn(move || {
                let result = doc::load_document(&path).map_err(|error| error.to_string());
                let _ = sender.send(result);
            })
            .ok();
        self.open_job = Some(OpenJob {
            book_id,
            title,
            receiver,
        });
    }

    fn poll_open(&mut self) {
        let Some(job) = self.open_job.take() else {
            return;
        };
        match job.receiver.try_recv() {
            Ok(Ok(document)) => {
                let id = match self.store.upsert_book(&document) {
                    Ok(id) => id,
                    Err(error) => {
                        self.toast(format!("Could not update the library: {error}"));
                        job.book_id
                    }
                };
                self.covers.remove(&id);
                self.thumbs.remove(&id);
                self.history_dirty = true;
                self.stats_dirty = true;
                self.reload_books();
                self.start_reading(document, id);
            }
            Ok(Err(error)) => {
                self.toast(format!("Could not open {}: {error}", job.title));
            }
            Err(TryRecvError::Empty) => {
                self.open_job = Some(job);
            }
            Err(TryRecvError::Disconnected) => {
                self.toast(format!("Could not open {}", job.title));
            }
        }
    }

    fn back_to_library(&mut self) {
        let mut session_changed = false;
        if let Some(mut reader) = self.reader.take() {
            session_changed = reader.close(&self.store);
        }
        self.reload_books();
        self.view = View::Library;
        if session_changed {
            self.history_dirty = true;
            self.stats_dirty = true;
        }
        self.note_target = None;
        self.pending_import = None;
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

    fn export_annotations(&mut self, markdown: bool) {
        let Some(reader) = &self.reader else {
            return;
        };
        if reader.bookmarks.is_empty() && reader.highlights.is_empty() {
            self.toast("There are no annotations to export yet");
            return;
        }
        let file = annotations::build(&reader.doc, &reader.bookmarks, &reader.highlights);
        let extension = if markdown { "md" } else { "json" };
        let name = format!(
            "{} - annotations.{extension}",
            annotation_file_stem(&reader.doc.title)
        );
        let Some(mut path) = rfd::FileDialog::new()
            .set_file_name(&name)
            .add_filter(
                if markdown {
                    "Markdown"
                } else {
                    "Folio annotations"
                },
                &[extension],
            )
            .add_filter("All files", &["*"])
            .save_file()
        else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension(extension);
        }
        let text = if markdown {
            annotations::to_markdown(&file)
        } else {
            match annotations::to_json(&file) {
                Ok(text) => text,
                Err(error) => {
                    self.toast_error(format!("Could not export annotations: {error}"));
                    return;
                }
            }
        };
        match std::fs::write(&path, text) {
            Ok(()) => self.toast(format!("Exported annotations to {}", file_name(&path))),
            Err(error) => {
                self.toast_error(format!("Could not write {}: {error}", file_name(&path)))
            }
        }
    }

    fn start_import_annotations(&mut self) {
        if self.reader.is_none() {
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Folio annotations", &["json"])
            .add_filter("All files", &["*"])
            .pick_file()
        else {
            return;
        };
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(extension.as_str(), "md" | "markdown") {
            self.toast_error("Markdown is export-only. Import the matching .json file instead.");
            return;
        }
        let file = match annotations::read_file(&path) {
            Ok(file) => file,
            Err(error) => {
                self.toast_error(format!("Could not import annotations: {error}"));
                return;
            }
        };
        let matches = self
            .reader
            .as_ref()
            .is_some_and(|reader| annotations::books_match(&reader.doc, &file));
        if matches {
            self.apply_import(file);
        } else {
            self.pending_import = Some(PendingImport {
                file,
                file_name: file_name(&path),
            });
        }
    }

    fn apply_import(&mut self, file: annotations::AnnotationFile) {
        let Some(reader) = &self.reader else {
            return;
        };
        let outcome =
            match annotations::import_into(&self.store, reader.book_id, &reader.doc, &file) {
                Ok(outcome) => outcome,
                Err(error) => {
                    self.toast_error(format!("Could not import annotations: {error}"));
                    return;
                }
            };
        if let Some(reader) = &mut self.reader {
            reader.reload_annotations(&self.store);
            reader.set_notice("Annotations imported");
        }
        self.toast(annotations::summary(&outcome));
    }

    // ---------------------------------------------------------------- UI shell

    fn show_top_bar(&mut self, ui: &mut egui::Ui, palette: Palette) {
        let frame = Frame::new()
            .fill(palette.bg)
            .inner_margin(Margin::symmetric(22, 12));
        egui::Panel::top("folio-top").frame(frame).show(ui, |ui| {
            ui.horizontal(|ui| self.library_top_bar(ui, palette));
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
            if self.open_job.is_some() {
                ui.spinner();
                ui.label(RichText::new("Opening…").size(12.0).color(palette.muted));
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

    /// A thin, quiet strip above the text: back, book/chapter, position and a
    /// small menu. It deliberately avoids a full toolbar so the page stays calm.
    fn reader_top_bar(&mut self, ui: &mut egui::Ui, palette: Palette) {
        let Some(reader) = &self.reader else {
            return;
        };
        let title = truncate(&reader.doc.title, 46);
        let page = reader.current_page();
        let is_pdf = reader.doc.is_pdf();
        let chapter = if is_pdf {
            // The page indicator on the right already says "Page N of M".
            String::new()
        } else {
            truncate(reader.chapter_title(reader.chapter), 44)
        };
        let total = reader.total_pages();
        let percent = reader.progress();
        let mode = self.settings.reading_mode;
        let sidebar = self.settings.sidebar_open;
        let pdf_zoom = reader.pdf_zoom_percent();

        let mut back = false;
        let mut search = false;
        let mut bookmark = false;
        let mut export_json = false;
        let mut export_markdown = false;
        let mut import = false;
        let mut settings = false;
        let mut toggle_sidebar = false;
        let mut toggle_mode = false;
        let mut toggle_columns = false;
        let mut font_delta = 0.0;
        let mut zoom_delta = 0.0;
        let mut fit_page = false;

        egui::Panel::top("folio-reader-top")
            .frame(
                Frame::new()
                    .fill(palette.bg)
                    .inner_margin(Margin::symmetric(16, 5)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("‹").size(18.0).color(palette.muted))
                                .frame(false),
                        )
                        .on_hover_text("Back to library (saves your position)")
                        .clicked()
                    {
                        back = true;
                    }
                    ui.add_space(2.0);
                    ui.label(RichText::new(&title).size(11.5).color(palette.faint));
                    if !chapter.is_empty() {
                        ui.label(RichText::new("·").size(11.0).color(palette.faint));
                        ui.label(RichText::new(&chapter).size(11.5).color(palette.muted));
                    }

                    ui.with_layout(Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button(RichText::new("⋯").size(17.0).color(palette.faint), |ui| {
                            if ui
                                .button(if sidebar {
                                    "Hide contents"
                                } else {
                                    "Show contents"
                                })
                                .clicked()
                            {
                                toggle_sidebar = true;
                                ui.close();
                            }
                            if ui.button("Search").clicked() {
                                search = true;
                                ui.close();
                            }
                            if ui.button("Bookmark").clicked() {
                                bookmark = true;
                                ui.close();
                            }
                            ui.menu_button("Annotations", |ui| {
                                if ui.button("Export as JSON…").clicked() {
                                    export_json = true;
                                    ui.close();
                                }
                                if ui.button("Export as Markdown…").clicked() {
                                    export_markdown = true;
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("Import…").clicked() {
                                    import = true;
                                    ui.close();
                                }
                            });
                            ui.separator();
                            if is_pdf {
                                if let Some(zoom) = pdf_zoom {
                                    ui.label(
                                        RichText::new(format!("Zoom {zoom:.0}%"))
                                            .size(10.5)
                                            .color(palette.faint),
                                    );
                                }
                                ui.horizontal(|ui| {
                                    if ui.button("Zoom −").clicked() {
                                        zoom_delta = -1.0;
                                    }
                                    if ui.button("Zoom +").clicked() {
                                        zoom_delta = 1.0;
                                    }
                                });
                                if ui.button("Fit page").clicked() {
                                    fit_page = true;
                                    ui.close();
                                }
                            } else {
                                if ui
                                    .button(match mode {
                                        ReadingMode::Paged => "Scroll mode",
                                        ReadingMode::Scroll => "Paged mode",
                                    })
                                    .clicked()
                                {
                                    toggle_mode = true;
                                    ui.close();
                                }
                                if ui
                                    .button(match self.settings.columns {
                                        Columns::Double => "Paged: one page",
                                        Columns::Single => "Paged: two pages",
                                    })
                                    .clicked()
                                {
                                    toggle_columns = true;
                                    ui.close();
                                }
                                ui.separator();
                                ui.horizontal(|ui| {
                                    if ui.button("A−").clicked() {
                                        font_delta = -1.0;
                                    }
                                    if ui.button("A+").clicked() {
                                        font_delta = 1.0;
                                    }
                                });
                            }
                            ui.separator();
                            if ui.button("Settings").clicked() {
                                settings = true;
                                ui.close();
                            }
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "Page {page} of {total}  ·  {:.0}%",
                                percent * 100.0
                            ))
                            .size(10.5)
                            .color(palette.faint),
                        );
                    });
                });
            });

        if back {
            self.back_to_library();
            return;
        }
        if toggle_sidebar {
            self.settings.sidebar_open = !sidebar;
        }
        if toggle_mode {
            self.settings.reading_mode = match mode {
                ReadingMode::Paged => ReadingMode::Scroll,
                ReadingMode::Scroll => ReadingMode::Paged,
            };
        }
        if toggle_columns {
            self.settings.columns = match self.settings.columns {
                Columns::Double => Columns::Single,
                Columns::Single => Columns::Double,
            };
        }
        if font_delta != 0.0 {
            self.settings.font_size = (self.settings.font_size + font_delta).clamp(12.0, 36.0);
        }
        if zoom_delta != 0.0
            && let Some(reader) = &mut self.reader
        {
            if zoom_delta > 0.0 {
                reader.pdf_zoom_in();
            } else {
                reader.pdf_zoom_out();
            }
        }
        if fit_page && let Some(reader) = &mut self.reader {
            reader.pdf_fit_page();
        }
        if search && let Some(reader) = &mut self.reader {
            reader.search.open = true;
            reader.search.focus = true;
        }
        if bookmark {
            self.open_bookmark_draft();
        }
        if export_json {
            self.export_annotations(false);
        }
        if export_markdown {
            self.export_annotations(true);
        }
        if import {
            self.start_import_annotations();
        }
        if settings {
            self.set_view(View::Settings);
        }
    }

    fn show_reader(&mut self, ui: &mut egui::Ui, palette: Palette) {
        self.reader_top_bar(ui, palette);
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
            .frame(Frame::new().fill(palette.bg).inner_margin(Margin::ZERO))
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

        let mut annotation_action = None;
        match self.sidebar_tab {
            SidebarTab::Contents => {
                if let Some(pages) = reader.doc.pdf.as_ref().map(|pdf| pdf.page_count) {
                    let current = reader.chapter;
                    let row_height = ui.text_style_height(&egui::TextStyle::Button) + 8.0;
                    let mut goto = None;
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show_rows(ui, row_height, pages, |ui, range| {
                            for index in range {
                                let response = ui.selectable_label(
                                    index == current,
                                    RichText::new(format!("Page {}", index + 1)).size(13.0),
                                );
                                if response.clicked() {
                                    goto = Some(index);
                                }
                            }
                        });
                    if let Some(index) = goto {
                        reader.go_to_page(index as i64 + 1);
                    }
                } else {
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
                if let Some(action) = annotation_actions(ui) {
                    annotation_action = Some(action);
                }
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
                if let Some(action) = annotation_actions(ui) {
                    annotation_action = Some(action);
                }
                ui.add_space(4.0);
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

        if let Some(action) = annotation_action {
            match action {
                AnnotationAction::ExportJson => self.export_annotations(false),
                AnnotationAction::ExportMarkdown => self.export_annotations(true),
                AnnotationAction::Import => self.start_import_annotations(),
            }
        }
    }

    // ------------------------------------------------------------------ views

    fn show_library(&mut self, ui: &mut egui::Ui, palette: Palette) {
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
                        let mut continue_open = None;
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
                            ui.add_space(18.0);
                            if !self.books.is_empty()
                                && let Some(index) = self.continue_reading()
                            {
                                continue_open = self.continue_card(ui, &self.books[index], palette);
                            }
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
                        if let Some(id) = continue_open {
                            self.open_book(id);
                        }
                        ui.add_space(14.0);

                        if self.books.is_empty() {
                            self.library_empty_state(ui, palette);
                        } else {
                            let filter = self.library_search.to_lowercase();
                            let card_width = 178.0;
                            let books: Vec<usize> = self
                                .books
                                .iter()
                                .enumerate()
                                .filter(|(_, book)| {
                                    filter.is_empty()
                                        || book.title.to_lowercase().contains(&filter)
                                        || book.author.to_lowercase().contains(&filter)
                                })
                                .map(|(index, _)| index)
                                .collect();
                            let mut open = None;
                            let mut remove = None;
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(18.0, 22.0);
                                for index in &books {
                                    let book_id = self.books[*index].id;
                                    let estimated_card = Rect::from_min_size(
                                        ui.cursor().min,
                                        Vec2::new(card_width, card_width * 2.0),
                                    );
                                    if ui.is_rect_visible(estimated_card) {
                                        self.ensure_cover(ui.ctx(), book_id);
                                    }
                                    let book = &self.books[*index];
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

    /// Index of the book to feature in the "Continue reading" card. Returning
    /// an index instead of a cloned [`BookRecord`] keeps this off the per-frame
    /// allocation path.
    fn continue_reading(&self) -> Option<usize> {
        self.settings
            .last_book
            .as_ref()
            .and_then(|path| self.books.iter().position(|book| &book.path == path))
            .or_else(|| {
                self.books
                    .iter()
                    .enumerate()
                    .filter(|(_, book)| book.progress.is_some())
                    .max_by_key(|(_, book)| book.last_activity())
                    .map(|(index, _)| index)
            })
    }

    /// Compact "Continue reading" chip shown next to the library heading. Only
    /// the button carries a surface so the chip reads as a light inline action.
    fn continue_card(&self, ui: &mut egui::Ui, book: &BookRecord, palette: Palette) -> Option<i64> {
        let mut open = None;
        ui.horizontal(|ui| {
            if ui.small_button("Continue").clicked() {
                open = Some(book.id);
            }
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(
                    RichText::new(truncate(&book.title, 34))
                        .size(12.0)
                        .strong()
                        .color(palette.text),
                );
                ui.label(
                    RichText::new(format!(
                        "page {} of {}",
                        book.page(),
                        book.page_estimate.max(book.page())
                    ))
                    .size(10.5)
                    .color(palette.muted),
                );
            });
        });
        open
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
        self.ensure_view_data();
        let entries = std::mem::take(&mut self.history);
        let mut open = None;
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
                            RichText::new("Sessions grouped by day and the pages you covered")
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
                        let visible: Vec<&HistoryEntry> = entries
                            .iter()
                            .filter(|entry| {
                                filter.is_empty()
                                    || entry.title.to_lowercase().contains(&filter)
                                    || entry.author.to_lowercase().contains(&filter)
                            })
                            .collect();
                        // Wrap cards manually into top-aligned rows. Wrapped
                        // layouts centre items vertically, which made cards of
                        // slightly different heights look like a staircase.
                        let gap = 10.0;
                        let columns = (((ui.available_width() + gap) / (288.0 + gap)).floor()
                            as usize)
                            .max(1);
                        let mut index = 0;
                        while index < visible.len() {
                            let day = visible[index].day.clone();
                            let mut end = index;
                            while end < visible.len() && visible[end].day == day {
                                end += 1;
                            }
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(day_label(&day))
                                    .size(12.0)
                                    .strong()
                                    .color(palette.muted),
                            );
                            ui.add_space(2.0);
                            for row in visible[index..end].chunks(columns) {
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for entry in row {
                                        self.ensure_thumb(ui.ctx(), entry.book_id);
                                        let thumb = self
                                            .thumbs
                                            .get(&entry.book_id)
                                            .and_then(|thumb| thumb.as_ref());
                                        if history_card(ui, entry, thumb, palette) {
                                            open = Some(entry.book_id);
                                        }
                                    }
                                });
                                ui.add_space(8.0);
                            }
                            index = end;
                        }
                    });
            });
        self.history = entries;
        if let Some(id) = open {
            self.open_book(id);
        }
    }

    fn show_stats(&mut self, ui: &mut egui::Ui, palette: Palette) {
        self.ensure_view_data();
        let stats = std::mem::take(&mut self.stats);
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
                                &format_duration(stats.total_seconds),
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
        self.stats = stats;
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
                        self.show_color_settings(ui, palette);

                        ui.add_space(12.0);
                        section(ui, "Reading", palette, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Mode");
                                for mode in ReadingMode::ALL {
                                    if ui
                                        .selectable_label(
                                            self.settings.reading_mode == mode,
                                            mode.label(),
                                        )
                                        .on_hover_text(mode.hint())
                                        .clicked()
                                    {
                                        self.settings.reading_mode = mode;
                                    }
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.label("Pages");
                                for columns in Columns::ALL {
                                    if ui
                                        .selectable_label(
                                            self.settings.columns == columns,
                                            columns.label(),
                                        )
                                        .clicked()
                                    {
                                        self.settings.columns = columns;
                                    }
                                }
                                ui.label(
                                    RichText::new(
                                        "Applies to Paged mode (two pages need a wide window)",
                                    )
                                    .size(10.5)
                                    .color(palette.faint),
                                );
                            });
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.label("Typeface");
                                let selected = if self.settings.font == FontChoice::Custom {
                                    format!("Custom: {}", self.families.display_name)
                                } else {
                                    self.settings.font.label().to_string()
                                };
                                egui::ComboBox::from_id_salt("font-choice")
                                    .selected_text(selected)
                                    .width(200.0)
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
                                let (status, color) = if let Some(error) = &self.families.error {
                                    (error.clone(), palette.accent)
                                } else if self.settings.font == FontChoice::Custom {
                                    ("Custom font loaded".to_string(), palette.faint)
                                } else if self.families.serif {
                                    ("Reader serif loaded".to_string(), palette.faint)
                                } else {
                                    ("Using the built-in font".to_string(), palette.faint)
                                };
                                ui.label(RichText::new(status).size(11.0).color(color));
                            });
                            if self.settings.font == FontChoice::Custom {
                                ui.horizontal(|ui| {
                                    if ui.button("Choose font file…").clicked()
                                        && let Some(path) = import::pick_font()
                                    {
                                        self.settings.custom_font = Some(path);
                                        font_changed = true;
                                    }
                                    let name = self
                                        .settings
                                        .custom_font
                                        .as_deref()
                                        .and_then(|path| path.file_name())
                                        .and_then(|name| name.to_str())
                                        .unwrap_or("No file selected");
                                    ui.label(
                                        RichText::new(name).size(11.0).color(palette.muted),
                                    );
                                });
                                if let Some(note) = &self.families.note {
                                    ui.label(
                                        RichText::new(note).size(10.5).color(palette.faint),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(
                                            "Bold and italic files with the same family name \
                                             in the same folder are used automatically.",
                                        )
                                        .size(10.5)
                                        .color(palette.faint),
                                    );
                                }
                            }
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
                                egui::Slider::new(&mut self.settings.page_width, 420.0..=1000.0)
                                    .text("Scroll text width")
                                    .suffix(" pt"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.settings.page_padding, 20.0..=80.0)
                                    .text("Page margins")
                                    .suffix(" pt"),
                            );
                            ui.add_space(4.0);
                            ui.checkbox(
                                &mut self.settings.page_preview,
                                "Preview the next line at the bottom of a page",
                            )
                            .on_hover_text(
                                "In Paged mode, let a sliver of the next page's first line \
                                 show below the last full line. Turn off for clean pages.",
                            );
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
                                    RichText::new(format!("Folio {}", env!("CARGO_PKG_VERSION")))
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
                            ui.label(
                                RichText::new(
                                    "Bundled Literata typeface © The Literata Project Authors, SIL OFL 1.1.",
                                )
                                .size(11.0)
                                .color(palette.faint),
                            );
                        });
                        ui.add_space(30.0);
                    });
            });
        if font_changed {
            let ctx = ui.ctx().clone();
            self.families = fonts::install(
                &ctx,
                self.settings.font,
                self.settings.custom_font.as_deref(),
            );
        }
    }

    fn show_color_settings(&mut self, ui: &mut egui::Ui, palette: Palette) {
        let mut save_color = false;
        let mut selected_history_color = None;
        section(ui, "Highlight colors", palette, |ui| {
            ui.label(
                RichText::new(
                    "Permanent base colors and your own recent colors are kept separate.",
                )
                .size(11.5)
                .color(palette.muted),
            );
            ui.add_space(6.0);

            ui.label(
                RichText::new("Base colors · always available")
                    .size(11.0)
                    .strong()
                    .color(palette.faint),
            );
            ui.horizontal_wrapped(|ui| {
                for color in theme::default_colors() {
                    if color_chip(ui, &color, palette) {
                        self.custom_hex = color.clone();
                        if let Some(rgb) = hex_to_color(&color) {
                            self.custom_rgb = [rgb.r(), rgb.g(), rgb.b()];
                        }
                    }
                }
            });

            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "Your color history · {} of {}",
                    self.user_colors.len(),
                    self.settings.color_history_limit()
                ))
                .size(11.0)
                .strong()
                .color(palette.faint),
            );
            egui::ScrollArea::vertical()
                .id_salt("settings-user-color-history")
                .max_height(96.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if self.user_colors.is_empty() {
                        ui.label(
                            RichText::new("Saved custom colors will appear here.")
                                .size(11.0)
                                .color(palette.muted),
                        );
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for color in &self.user_colors {
                                if color_chip(ui, color, palette) {
                                    selected_history_color = Some(color.clone());
                                }
                            }
                        });
                    }
                });
            if let Some(color) = selected_history_color.take() {
                self.custom_hex = color.clone();
                if let Some(rgb) = hex_to_color(&color) {
                    self.custom_rgb = [rgb.r(), rgb.g(), rgb.b()];
                }
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("RGB / HEX");
                if ui.color_edit_button_srgb(&mut self.custom_rgb).changed() {
                    self.custom_hex = format!(
                        "#{:02X}{:02X}{:02X}",
                        self.custom_rgb[0], self.custom_rgb[1], self.custom_rgb[2]
                    );
                }
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.custom_hex)
                        .desired_width(100.0)
                        .hint_text("#RRGGBB"),
                );
                if response.changed()
                    && let Some(color) = hex_to_color(&self.custom_hex)
                {
                    self.custom_rgb = [color.r(), color.g(), color.b()];
                }
                if ui.button("Save color").clicked() {
                    save_color = true;
                }
                ui.add(
                    egui::Slider::new(&mut self.settings.color_history_limit, 5..=100)
                        .text("History limit")
                        .fixed_decimals(0),
                );
            });

            if let Some(color) = hex_to_color(&self.custom_hex) {
                Frame::new()
                    .fill(palette.bg)
                    .stroke(Stroke::new(1.0, palette.border))
                    .corner_radius(10)
                    .inner_margin(10)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Preview in the current theme")
                                .size(10.5)
                                .color(palette.faint),
                        );
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Ordinary reading text").color(palette.text));
                            ui.label(
                                RichText::new("Highlighted text")
                                    .color(palette.text)
                                    .background_color(mix(color, palette.surface, 0.48)),
                            );
                        });
                    });
            } else {
                ui.label(
                    RichText::new("Enter a valid 6-digit HEX color.")
                        .size(10.5)
                        .color(palette.muted),
                );
            }
        });
        if save_color {
            if let Some(color) = hex_to_color(&self.custom_hex) {
                let canonical = crate::util::color_to_hex(color);
                match self
                    .store
                    .record_color(&canonical, self.settings.color_history_limit())
                {
                    Ok(()) => {
                        self.custom_hex = canonical;
                        self.ensure_user_colors();
                        self.toast("Highlight color saved");
                    }
                    Err(error) => self.toast(format!("Could not save color: {error}")),
                }
            } else {
                self.toast("Enter a valid HEX color first");
            }
        }
    }

    // ---------------------------------------------------------------- dialogs

    fn show_dialogs(&mut self, ctx: &egui::Context, palette: Palette) {
        self.search_dialog(ctx, palette);
        self.bookmark_dialog(ctx, palette);
        self.import_dialog(ctx, palette);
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

    fn import_dialog(&mut self, ctx: &egui::Context, palette: Palette) {
        let Some(pending) = self.pending_import.take() else {
            return;
        };
        let Some(reader) = &self.reader else {
            return;
        };
        let current_title = reader.doc.title.clone();
        let source_title = if pending.file.book.title.trim().is_empty() {
            pending.file_name.clone()
        } else {
            pending.file.book.title.trim().to_string()
        };
        let source_author = pending.file.book.author.trim().to_string();
        let mut window_open = true;
        let mut confirm = false;
        let mut cancel = false;
        egui::Window::new("Import annotations")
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
                ui.set_width(400.0);
                ui.label(
                    RichText::new("These annotations were exported from another book:")
                        .size(12.0)
                        .color(palette.muted),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(source_title)
                        .size(13.5)
                        .strong()
                        .color(palette.text),
                );
                if !source_author.is_empty() {
                    ui.label(RichText::new(source_author).size(11.5).color(palette.muted));
                }
                ui.add_space(10.0);
                ui.label(
                    RichText::new(format!("Import them into “{current_title}” anyway?"))
                        .size(12.5)
                        .color(palette.text),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Annotations are matched by chapter and position, so they may land in the wrong place.",
                    )
                    .size(11.0)
                    .color(palette.faint),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Import anyway").clicked() {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if confirm {
            self.apply_import(pending.file);
        } else if window_open && !cancel {
            self.pending_import = Some(pending);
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
            match self.store.remove_book(id) {
                Ok(()) => {
                    self.history_dirty = true;
                    self.stats_dirty = true;
                    self.reload_books();
                    self.toast("Book removed");
                    self.confirm_remove = None;
                }
                Err(error) => {
                    self.toast(format!("Could not remove book: {error}"));
                    self.confirm_remove = None;
                }
            }
        } else if !open || !window_open {
            self.confirm_remove = None;
        }
    }

    fn draw_toasts(&mut self, ctx: &egui::Context, palette: Palette) {
        if self.toasts.is_empty() {
            return;
        }
        let mut dismiss = None;
        egui::Area::new(Id::unique("folio-toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-22.0, -22.0))
            .show(ctx, |ui| {
                for (index, toast) in self.toasts.iter().enumerate() {
                    let response = Frame::new()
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
                            ui.label(RichText::new(&toast.text).size(12.5).color(if toast.error {
                                palette.accent
                            } else {
                                palette.text
                            }));
                        })
                        .response;
                    if toast.error
                        && response
                            .interact(Sense::click())
                            .on_hover_text("Click to dismiss")
                            .clicked()
                    {
                        dismiss = Some(index);
                    }
                    ui.add_space(6.0);
                }
            });
        if let Some(index) = dismiss {
            self.toasts.remove(index);
        }
        self.toasts
            .retain(|toast| self.time - toast.created < toast.lifetime());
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
        self.poll_open();
        self.handle_dropped_files(&ctx);
        self.apply_settings(&ctx);
        self.handle_shortcuts(&ctx);
        if self.importer.pending > 0 || self.open_job.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        let palette = self.settings.palette();
        ui.painter().rect_filled(ui.max_rect(), 0, palette.bg);

        if self.reader.is_some() {
            self.show_reader(ui, palette);
        } else {
            self.show_top_bar(ui, palette);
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

fn color_chip(ui: &mut egui::Ui, hex: &str, palette: Palette) -> bool {
    let fill = hex_to_color(hex).unwrap_or(palette.highlight);
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(25.0), Sense::click());
    ui.painter().circle_filled(rect.center(), 10.0, fill);
    if response.hovered() {
        ui.painter()
            .circle_stroke(rect.center(), 11.5, Stroke::new(1.5, palette.accent));
    }
    response.on_hover_text(hex).clicked()
}

fn decode_texture(
    ctx: &egui::Context,
    name: String,
    bytes: &[u8],
    max_edge: u32,
) -> Option<TextureHandle> {
    let image = crate::util::decode_image_bounded(bytes, 8192, 8192, 64 * 1024 * 1024)?;
    let image = image
        .thumbnail(max_edge.max(1), max_edge.max(1))
        .into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let color_image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    Some(ctx.load_texture(name, color_image, TextureOptions::LINEAR))
}

fn metric_card(ui: &mut egui::Ui, label: &str, value: &str, detail: &str, palette: Palette) {
    Frame::new()
        .fill(palette.surface)
        .stroke(Stroke::new(1.0, palette.border))
        .corner_radius(16)
        .inner_margin(16)
        .show(ui, |ui| {
            // `show` inherits the parent's horizontal layout; force a column so
            // the label, value and note stack instead of sitting side by side.
            ui.vertical(|ui| {
                ui.set_width(190.0);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(
                    RichText::new(label.to_uppercase())
                        .size(9.5)
                        .strong()
                        .color(palette.faint),
                );
                ui.add_space(2.0);
                // Values such as "12h 05m" must stay on a single line.
                ui.add(
                    egui::Label::new(RichText::new(value).size(21.0).strong().color(palette.text))
                        .wrap_mode(egui::TextWrapMode::Extend),
                );
                ui.add_space(3.0);
                ui.label(RichText::new(detail).size(10.5).color(palette.muted));
            });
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
        // The frame inherits the parent's layout, and the library row uses a
        // horizontal (wrapping) layout. Without an explicit vertical layout the
        // cover and captions would be placed side by side, which made cards
        // explode in size. Every card gets exactly the same structure, so equal
        // height follows from single-line, ellipsized text.
        ui.vertical(|ui| {
            ui.set_width(width);
            // Keep the captions compact: the default row spacing inside a
            // wrapping layout is tuned for the grid, not for a card.
            ui.spacing_mut().item_spacing.y = 2.0;
            let cover_height = width * 1.35;
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, cover_height), Sense::hover());
            paint_cover(ui, rect, book, cover, palette);
            ui.add_space(9.0);
            let title = ui.add(
                egui::Label::new(
                    RichText::new(&book.title)
                        .size(13.5)
                        .strong()
                        .color(palette.text),
                )
                .truncate(),
            );
            title.on_hover_text(&book.title);
            let author = ui.add(
                egui::Label::new(RichText::new(&book.author).size(11.0).color(palette.muted))
                    .truncate(),
            );
            author.on_hover_text(&book.author);
            ui.add_space(3.0);
            progress_bar(ui, book.percent(), *palette, width);
            ui.add_space(1.0);
            let total_pages = book.page_estimate.max(book.page());
            let caption = if book.percent() > 0.0 {
                format!(
                    "{:.0}% · page {} of {}",
                    book.percent() * 100.0,
                    book.page(),
                    total_pages
                )
            } else {
                format!("{} · page {} of {}", book.format, book.page(), total_pages)
            };
            ui.add(
                egui::Label::new(RichText::new(caption).size(10.0).color(palette.faint)).truncate(),
            );
        });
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

fn history_card(
    ui: &mut egui::Ui,
    entry: &HistoryEntry,
    thumb: Option<&TextureHandle>,
    palette: Palette,
) -> bool {
    let mut open = false;
    // A fixed cell keeps every card in a wrapped row the same height, so the
    // centred row alignment cannot make them look like a staircase.
    ui.allocate_ui_with_layout(
        Vec2::new(288.0, 72.0),
        Layout::top_down(egui::Align::Min),
        |ui| {
            Frame::new()
                .fill(palette.surface)
                .corner_radius(12)
                .inner_margin(10)
                .show(ui, |ui| {
                    ui.set_width(268.0);
                    ui.horizontal(|ui| {
                        cover_thumb(ui, thumb, &entry.title, palette);
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            if ui
                                .selectable_label(
                                    false,
                                    RichText::new(truncate(&entry.title, 30))
                                        .size(12.5)
                                        .strong(),
                                )
                                .clicked()
                            {
                                open = true;
                            }
                            ui.label(
                                RichText::new(truncate(&entry.author, 28))
                                    .size(10.5)
                                    .color(palette.muted),
                            );
                            let pages = if entry.start_page == entry.end_page {
                                format!("Page {}", entry.start_page)
                            } else {
                                format!("Pages {}–{}", entry.start_page, entry.end_page)
                            };
                            ui.label(
                                RichText::new(format!(
                                    "{} · {}",
                                    pages,
                                    format_duration(entry.seconds)
                                ))
                                .size(10.5)
                                .color(palette.accent),
                            );
                        });
                    });
                });
        },
    );
    open
}

fn cover_thumb(ui: &mut egui::Ui, cover: Option<&TextureHandle>, title: &str, palette: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(38.0, 52.0), Sense::hover());
    let painter = ui.painter();
    if let Some(texture) = cover {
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
    let desired = Vec2::new(ui.available_width().min(960.0), 190.0);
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
    // Room for value labels above the bars and dates below the baseline.
    let label_height = 20.0;
    let value_pad = 20.0;
    let chart = Rect::from_min_max(
        rect.min + Vec2::new(0.0, value_pad),
        Pos2::new(rect.right(), rect.bottom() - label_height),
    );
    let count = daily.len().max(1) as f32;
    let gap = 3.0;
    let bar_width = ((chart.width() - gap * (count - 1.0)) / count).max(2.0);
    let dates = bar_width >= 22.0;
    for (index, (day, seconds)) in daily.iter().enumerate() {
        let active = *seconds > 0;
        let height = (chart.height() * (*seconds as f32 / max)).max(2.0);
        // Short sessions still get a visible bar.
        let drawn_height = if active { height.max(16.0) } else { height };
        let x = chart.left() + index as f32 * (bar_width + gap);
        let bar = Rect::from_min_max(
            Pos2::new(x, chart.bottom() - drawn_height),
            Pos2::new(x + bar_width, chart.bottom()),
        );
        painter.rect_filled(
            bar,
            3.0,
            if active {
                palette.accent
            } else {
                mix(palette.surface, palette.text, 0.08)
            },
        );
        if active {
            let minutes = ((*seconds + 59) / 60).max(1);
            // Placing the value above the bar keeps it readable on every
            // palette; the theme's text colour wins over any bar fill.
            painter.text(
                Pos2::new(bar.center().x, bar.top() - 2.0),
                Align2::CENTER_BOTTOM,
                format!("{minutes}m"),
                FontId::new(10.5, egui::FontFamily::Proportional),
                palette.text,
            );
        }
        if dates || index % 2 == 0 {
            // Show "day.month" when there is room, otherwise just the day.
            let label = if dates && day.len() >= 10 {
                format!("{}.{}", &day[8..10], &day[5..7])
            } else {
                day.get(8..).unwrap_or(day).to_string()
            };
            painter.text(
                Pos2::new(bar.center().x, chart.bottom() + 3.0),
                Align2::CENTER_TOP,
                label,
                FontId::new(9.5, egui::FontFamily::Proportional),
                palette.muted,
            );
        }
    }
}

fn day_label(day: &str) -> String {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .map(|date| date.format("%A, %b %-d").to_string())
        .unwrap_or_else(|_| day.to_string())
}

fn annotation_actions(ui: &mut egui::Ui) -> Option<AnnotationAction> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.menu_button("Export…", |ui| {
            if ui.button("JSON…").clicked() {
                action = Some(AnnotationAction::ExportJson);
                ui.close();
            }
            if ui.button("Markdown…").clicked() {
                action = Some(AnnotationAction::ExportMarkdown);
                ui.close();
            }
        })
        .response
        .on_hover_text("Save bookmarks and notes to a file");
        if ui.button("Import…").clicked() {
            action = Some(AnnotationAction::Import);
        }
    });
    action
}

fn annotation_file_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '(' | ')' | '.') {
                ch
            } else {
                ' '
            }
        })
        .collect();
    let stem = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let stem: String = stem.chars().take(60).collect();
    if stem.is_empty() {
        "annotations".to_string()
    } else {
        stem
    }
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
