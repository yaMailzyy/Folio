# Folio

A fast, minimal e-book reader for the desktop, written in Rust with
[egui](https://github.com/emilk/egui) and rendered on `wgpu`.

Folio aims to feel calm and quick: open a book, read, and forget about the
chrome around the page. It keeps your progress automatically, remembers what
you highlighted, and gives you a quiet library to browse when you are done.

> Status: early but usable. EPUB, PDF text, FB2, TXT, HTML and Markdown can be
> imported and read.

## Features

- **Library** — grid of covers, search, sorting, drag-and-drop import and a
  native file picker.
- **Formats** — EPUB, PDF (text), FB2, TXT, Markdown, HTML/XHTML.
- **Reading** — chapter-based pagination with smooth page turns, click-to-turn
  navigation, keyboard shortcuts and a table of contents.
- **Progress** — the reading position is saved per book and restored the next
  time you open it, including when switching between books.
- **Bookmarks** — page + optional title and description, listed in the sidebar.
- **Highlights** — select any text to highlight it in a color with an optional
  note. Recent colors are remembered, and highlights can be filtered by color.
- **Search** — in-book full-text search (`Ctrl/⌘ + F`) that jumps to results.
- **History** — reading sessions grouped by book and page ranges.
- **Statistics** — total reading time, books opened, daily activity and more.
- **Themes & typography** — presets (Paper, Daylight, Sepia, Graphite,
  Midnight, AMOLED, Custom), arbitrary colors, font family, font size and line
  spacing.
- **Fast reopen** — parsed documents are cached on disk so a book opens almost
  instantly the second time.

## Keyboard shortcuts

| Action              | Shortcut                                   |
| ------------------- | ------------------------------------------ |
| Next page           | `→`, `↓`, `PageDown`, `Space`              |
| Previous page       | `←`, `↑`, `PageUp`, `Shift + Space`        |
| Next chapter        | `Ctrl/⌘ + →`                               |
| Previous chapter    | `Ctrl/⌘ + ←`                               |
| Find in book        | `Ctrl/⌘ + F`                               |

## Building

Requires a recent stable Rust toolchain (1.90+).

```bash
cargo run --release
```

You can also pass one or more book paths to open them on launch:

```bash
cargo run --release -- "/path/to/book.epub"
```

On Linux you may need the usual windowing/system dependencies for `wgpu` and
`eframe` (X11/Wayland, Vulkan or OpenGL, fontconfig). Windows and macOS work
out of the box.

## Where data lives

Folio stores everything under the platform data directory:

- Linux: `~/.local/share/folio`
- macOS: `~/Library/Application Support/Folio`
- Windows: `%LOCALAPPDATA%\Folio\data`

Inside you will find:

| Path              | Contents                                    |
| ----------------- | ------------------------------------------- |
| `library.db`      | Books, progress, bookmarks, highlights, sessions, colors (SQLite) |
| `settings.json`   | Theme, typography and UI preferences        |
| `cache/*.folio`   | Parsed-document cache (bincode + zstd)      |

Your original book files are never modified or copied.

## Architecture

Folio is deliberately split into small layers so the pieces stay easy to
change:

```
src/
├── main.rs        eframe entry point
├── app.rs         application shell: views, dialogs, import, navigation
├── reader.rs      pagination, rendering, selection, highlights, search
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
blocks (paragraphs, headings, quotes, lists, preformatted text) that contain
styled inline runs. Every parser produces the same model, so the reader, the
search index and the annotation system are format-agnostic.

Pagination is done per chapter by laying text out into a single egui galley and
slicing it into pages by row. Text positions are addressed with a
`Locator { chapter, block, offset }`, which is what gets persisted and what
annotations are anchored to.

Adding a new format means writing a parser that returns a `Document` and
registering its extension in `doc::load` and `import`.

## Roadmap

- [ ] PDF page rendering (currently text extraction only)
- [ ] Images and inline figures
- [ ] Custom user fonts
- [ ] Export/import of annotations
- [ ] EPUB 3 navigation documents
- [ ] Full-text indexing across the library

## License

MIT. See [LICENSE](LICENSE).
