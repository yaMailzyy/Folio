# Folio

A fast, minimal e-book reader for the desktop, written in Rust with
[egui](https://github.com/emilk/egui) and rendered on `wgpu`.

Folio aims to feel calm and quick: open a book, read, and forget about the
chrome around the page. It keeps your progress automatically, remembers what
you highlighted, and gives you a quiet library to browse when you are done.

> Status: EPUB, PDF text, FB2, TXT, HTML and Markdown can be imported and read.
> Tested on Windows 10.

## Features

- **Library** — grid of covers, search, sorting, drag-and-drop import and a
  native file picker.
- **Formats** — EPUB, PDF (text), FB2, TXT, Markdown, HTML/XHTML.
- **Reading** — a quiet full-screen page with no card or frame around the text.
  Choose **Paged** mode (no scrolling; one or two pages side by side, turning
  like a paper book) or **Scroll** mode (one centered column per chapter, with a
  small *Next chapter* link at the end). The current page and percentage sit in
  a thin, unobtrusive strip above the text. In Paged mode the sliver of the next
  page's first line can be shown or hidden from **Settings → Reading**.
- **FB2 illustrations** — images embedded in FictionBook files are drawn inline
  at their natural size. They decode in the background and only while visible,
  so illustration-heavy pages open without a pause or a memory spike.
- **Footnote previews** — hover a reference such as `[1]` to see the matching
  note or footnote in a tooltip without leaving the page.
- **Progress** — the reading position is saved per book and restored the next
  time you open it, including when switching between books.
- **Bookmarks** — page + optional title and description, listed in the sidebar.
- **Highlights** — select any text to highlight it in a color with an optional
  note. Base colors are always available, custom colors can be entered as RGB
  or HEX, and a separate persisted history (20 by default, adjustable 5–100)
  keeps recent colors. Highlights can be filtered by color.
- **Search** — in-book full-text search (`Ctrl/⌘ + F`) that jumps to results.
- **History** — reading sessions grouped by book and page ranges.
- **Statistics** — total reading time, books opened, daily activity and more.
- **Themes & typography** — 13 presets, with plenty of comfortable dark
  choices: Paper, Daylight, Sepia, Mist, Sand, Graphite, Slate, Midnight,
  Solarized, Forest, Cocoa, AMOLED and Custom. Any of them can be replaced by
  arbitrary colors, and typography stays adjustable: font family, size and line
  spacing.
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

Requires a recent stable Rust toolchain (1.90+).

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
├── model.rs       shared document model (chapters → blocks → styled runs)
├── theme.rs       color palettes, presets, egui style application
├── fonts.rs       system serif/sans font discovery and families
├── store.rs       SQLite persistence
├── import.rs      background import worker and file-type detection
├── util.rs        small helpers (time, formatting, colors)
└── doc/
    ├── mod.rs     format detection, load + cache pipeline
    ├── epub.rs    EPUB (zip + quick-xml + scraper)
    ├── fb2.rs     FictionBook 2 (quick-xml)
    ├── pdf.rs     PDF text extraction (pdf-extract)
    ├── html.rs    shared HTML/XHTML walker
    ├── markdown.rs
    └── txt.rs     plain text with encoding detection
```

The central abstraction is `model::Document`: a list of chapters, each made of
blocks (paragraphs, headings, quotes, lists, preformatted text, illustrations)
that contain styled inline runs. Embedded FB2 binaries are kept alongside the
text in `Document::images`, and footnote bodies are indexed in `Document::notes`
so the reader can show them on hover. Every parser produces the same model, so
the reader, the search index and the annotation system are format-agnostic.

The reader lays a whole chapter out into a single egui galley, then either
splits it into pages that fit the viewport (`Paged`, with one or two columns) or
shows it in a smooth vertical scroll (`Scroll`). Text positions are addressed
with a `Locator { chapter, block, offset }`, which is what gets persisted and
what annotations are anchored to. Page numbers in the library are estimates
derived from character counts, so they stay useful without laying out the book.

Reading preferences (`reading_mode`, `columns`, `page_preview`) live in
`settings.json` next to theme and typography. Two pages are used only when the
window is wide enough; narrower windows fall back to a single column.

Adding a new format means writing a parser that returns a `Document` and
registering its extension in `doc::load` and `import`.

## Roadmap

- [ ] PDF page rendering (currently text extraction only)
- [ ] Illustrations in EPUB/XHTML (currently FB2 only)
- [ ] Custom user fonts
- [ ] Export/import of annotations
- [ ] EPUB 3 navigation documents
- [ ] Full-text indexing across the library

## License

MIT. See [LICENSE](LICENSE).
