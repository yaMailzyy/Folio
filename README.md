# Folio

A fast, minimal e-book reader for the desktop, written in Rust with
[egui](https://github.com/emilk/egui) and rendered on `wgpu`.

Folio aims to feel calm and quick: open a book, read, and forget about the
chrome around the page. It keeps your progress automatically, remembers what
you highlighted, and gives you a quiet library to browse when you are done.

> Status: EPUB, PDF (rendered page by page), FB2, TXT, HTML and Markdown can be
> imported and read. Tested on Windows 10.

## Features

- **Library** — grid of covers, search, sorting, drag-and-drop import and a
  native file picker.
- **Formats** — EPUB, PDF, FB2, TXT, Markdown, HTML/XHTML.
- **PDF pages** — PDFs are rasterized one page at a time in the background by
  the pure-Rust `hayro` renderer, so scanned pages without a text layer display
  too. Zoom from 100% to 600% (Ctrl/⌘ + wheel, or **Zoom −** / **Zoom +** /
  **Fit page** in the menu), drag or wheel to pan a zoomed page, click the page
  edges or use the keyboard to turn pages. Search and bookmarks still work
  through the extracted text layer where the PDF has one. PDF text is not
  selectable or highlightable.
- **Reading** — a quiet full-screen page with no card or frame around the text.
  Choose **Paged** mode (no scrolling; one or two pages side by side, turning
  like a paper book) or **Scroll** mode (one centered column per chapter, with a
  small *Next chapter* link at the end). The current page and percentage sit in
  a thin, unobtrusive strip above the text. In Paged mode the sliver of the next
  page's first line can be shown or hidden from **Settings → Reading**.
- **Illustrations** — images embedded in FB2 and EPUB files are drawn inline at
  their natural size. They decode in the background and only while visible, so
  illustration-heavy pages open without a pause or a memory spike. Remote,
  SVG and 1×1 tracking images are skipped.
- **Footnote previews** — hover a reference such as `[1]` to see the matching
  note or footnote in a tooltip without leaving the page.
- **Progress** — the reading position is saved per book and restored the next
  time you open it, including when switching between books.
- **Bookmarks** — page + optional title and description, listed in the sidebar.
- **Highlights** — select any text to highlight it in a color with an optional
  note. Base colors are always available, custom colors can be entered as RGB
  or HEX, and a separate persisted history (20 by default, adjustable 5–100)
  keeps recent colors. Highlights can be filtered by color.
- **Annotations export/import** — save bookmarks and highlights to a JSON file
  and merge them back into the same book later. JSON keeps notes, colours and
  positions; Markdown produces a readable copy for sharing.
- **Search** — in-book full-text search (`Ctrl/⌘ + F`) that jumps to results.
- **History** — reading sessions grouped by book and page ranges.
- **Statistics** — total reading time, books opened, daily activity and more.
- **Themes & typography** — 13 presets, with plenty of comfortable dark
  choices: Paper, Daylight, Sepia, Mist, Sand, Graphite, Slate, Midnight,
  Solarized, Forest, Cocoa, AMOLED and Custom. Any of them can be replaced by
  arbitrary colors, and typography stays adjustable: font family, size and line
  spacing. **Literata** is bundled with the app, so it is available on every
  machine without installing anything.
- **Custom fonts** — pick any `.ttf`, `.otf` or `.ttc` file in
  **Settings → Reading → Typeface**. Bold and italic files with the same family
  name in the same folder are detected automatically; if they are missing, that
  style reuses the closest loaded face.
- **Fast reopen** — parsed documents are cached on disk so a book opens almost
  instantly the second time.

## Keyboard shortcuts

| Action                     | Shortcut                          |
| -------------------------- | --------------------------------- |
| Next page / scroll down    | `→`, `↓`, `PageDown`, `Space`     |
| Previous page / scroll up  | `←`, `↑`, `PageUp`, `Shift + Space` |
| Next chapter               | `Ctrl/⌘ + →`                      |
| Previous chapter           | `Ctrl/⌘ + ←`                      |
| Find in book               | `Ctrl/⌘ + F`                      |
| Add bookmark               | `Ctrl/⌘ + B`                      |
| Settings                   | `Ctrl/⌘ + ,`                      |
| Close search / selection   | `Esc`                             |

In Paged mode the wheel and the arrow keys turn pages; in Scroll mode they move
the view smoothly. The layout adapts as the window is resized, and your place in
the book is kept when you resize, change mode or switch columns.

## Building

Requires a recent stable Rust toolchain (1.92+).

```bash
cargo run --release
```

You can also pass one or more book paths to open them on launch:

```bash
cargo run --release -- "/path/to/book.epub"
```

Folio is developed and tested on Windows. It is built on a cross-platform
stack (eframe/egui, wgpu, rfd, the `directories` crate for platform data
paths, and no Windows-only application logic outside the release console
flag), but the Linux and macOS builds have not been verified yet. On Linux
you may need the usual windowing/system dependencies for `wgpu`, `eframe`
and `rfd` (X11/Wayland, Vulkan or OpenGL, fontconfig, and either GTK3 or an
xdg-desktop-portal backend).

## Where data lives

Folio stores everything under the platform data directory:

- Linux: `~/.local/share/folio`
- macOS: `~/Library/Application Support/Folio`
- Windows: `%LOCALAPPDATA%\Folio\data`

Inside you will find:

| Path              | Contents                                    |
| ----------------- | ------------------------------------------- |
| `library.db`      | Books, progress, bookmarks, highlights, sessions, colors (SQLite) |
| `settings.json`   | Theme, reading mode, typography and UI preferences |
| `cache/*.folio`   | Parsed-document cache (bincode + zstd)      |

Your original book files are never modified or copied.

## Architecture

Folio is deliberately split into small layers so the pieces stay easy to
change:

```
src/
├── main.rs        eframe entry point
├── app.rs         application shell: views, dialogs, import, navigation
├── reader.rs      reader: paged/scroll layout, selection, highlights, search
├── annotations.rs JSON/Markdown annotation export and import
├── model.rs       shared document model (chapters → blocks → styled runs)
├── theme.rs       color palettes, presets, egui style application
├── fonts.rs       system and custom font discovery, validation and families
├── store.rs       SQLite persistence
├── import.rs      background import worker and file-type detection
├── util.rs        small helpers (time, formatting, colors)
└── doc/
    ├── mod.rs     format detection, load + cache pipeline
    ├── epub.rs    EPUB (zip + quick-xml + scraper)
    ├── fb2.rs     FictionBook 2 (quick-xml)
    ├── pdf.rs     PDF page rendering (hayro) + text layer (pdf-extract)
    ├── html.rs    shared HTML/XHTML walker
    ├── markdown.rs
    └── txt.rs     plain text with encoding detection
```

The central abstraction is `model::Document`: a list of chapters, each made of
blocks (paragraphs, headings, quotes, lists, preformatted text, illustrations)
that contain styled inline runs. Embedded FB2 binaries are kept alongside the
text in `Document::images`, and footnote bodies are indexed in `Document::notes`
so the reader can show them on hover. Each PDF page becomes one chapter (with
its extracted text as blocks, if any) and its page sizes live in
`Document::pdf`. Every parser produces the same model, so the reader, the search
index and the annotation system are format-agnostic.

The reader lays a whole chapter out into a single egui galley, then either
splits it into pages that fit the viewport (`Paged`, with one or two columns) or
shows it in a smooth vertical scroll (`Scroll`). Text positions are addressed
with a `Locator { chapter, block, offset }`, which is what gets persisted and
what annotations are anchored to. Page numbers in the library are estimates
derived from character counts, so they stay useful without laying out the book.

PDFs bypass the text galley: only the current page is rendered, at a pixel size
bounded by edge-length and memory budgets and uploaded as a texture, with up to
three page textures kept around and stale renders cancelled on page turns or
zoom changes.

Reading preferences (`reading_mode`, `columns`, `page_preview`) live in
`settings.json` next to theme and typography. Two pages are used only when the
window is wide enough; narrower windows fall back to a single column.

Adding a new format means writing a parser that returns a `Document` and
registering its extension in `doc::load` and `import`.

## Roadmap

- [x] PDF page rendering
- [x] Custom user fonts
- [x] Export/import of annotations
- [ ] Full-text indexing across the library

## License

MIT. See [LICENSE](LICENSE).

The bundled Literata typeface is licensed under the SIL Open Font License 1.1;
see [assets/fonts/OFL.txt](assets/fonts/OFL.txt).
