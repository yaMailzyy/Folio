//! SQLite persistence: library, reading positions, bookmarks, highlights,
//! reading sessions and derived statistics.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::model::{Document, Locator};
use crate::util::now_ts;

#[derive(Clone, Debug)]
pub struct Progress {
    pub chapter: usize,
    pub block: usize,
    pub offset: usize,
    pub page: i64,
    pub percent: f32,
    pub updated_at: i64,
}

impl Progress {
    pub fn locator(&self) -> Locator {
        Locator::new(self.chapter, self.block, self.offset)
    }
}

#[derive(Clone, Debug)]
pub struct BookRecord {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    pub author: String,
    pub format: String,
    pub cover: Option<Vec<u8>>,
    pub added_at: i64,
    pub last_opened: Option<i64>,
    pub total_chars: usize,
    pub page_estimate: i64,
    pub progress: Option<Progress>,
}

impl BookRecord {
    pub fn percent(&self) -> f32 {
        self.progress.as_ref().map(|p| p.percent).unwrap_or(0.0)
    }

    pub fn page(&self) -> i64 {
        self.progress.as_ref().map(|p| p.page).unwrap_or(1)
    }

    pub fn last_activity(&self) -> i64 {
        self.progress
            .as_ref()
            .map(|p| p.updated_at)
            .or(self.last_opened)
            .unwrap_or(self.added_at)
    }
}

#[derive(Clone, Debug)]
pub struct Bookmark {
    pub id: i64,
    pub chapter: usize,
    pub block: usize,
    pub offset: usize,
    pub page: i64,
    pub label: String,
    pub note: String,
    pub created_at: i64,
}

impl Bookmark {
    pub fn locator(&self) -> Locator {
        Locator::new(self.chapter, self.block, self.offset)
    }
}

#[derive(Clone, Debug)]
pub struct Highlight {
    pub id: i64,
    pub chapter: usize,
    pub block: usize,
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub note: String,
    pub color: String,
    pub created_at: i64,
}

#[derive(Clone, Debug)]
pub struct NewHighlight {
    pub chapter: usize,
    pub block: usize,
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub color: String,
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub book_id: i64,
    pub title: String,
    pub author: String,
    pub cover: Option<Vec<u8>>,
    pub day: String,
    pub start_page: i64,
    pub end_page: i64,
    pub seconds: i64,
    pub last_at: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub total_seconds: i64,
    pub pages_read: i64,
    pub books_touched: i64,
    pub days_active: i64,
    pub streak: i64,
    pub session_count: i64,
    pub daily: Vec<(String, i64)>,
    pub top_books: Vec<(String, String, i64)>,
    pub best_day: Option<(String, i64)>,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let conn = Connection::open(path).with_context(|| {
            format!("Could not open the library database at {}", path.display())
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )
        .ok();
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS books (
                id            INTEGER PRIMARY KEY AUTOINCREMENT,
                path          TEXT NOT NULL UNIQUE,
                title         TEXT NOT NULL,
                author        TEXT NOT NULL,
                format        TEXT NOT NULL,
                cover         BLOB,
                added_at      INTEGER NOT NULL,
                last_opened   INTEGER,
                total_chars   INTEGER NOT NULL DEFAULT 0,
                page_estimate INTEGER NOT NULL DEFAULT 1,
                source_size   INTEGER NOT NULL DEFAULT 0,
                source_mtime  INTEGER NOT NULL DEFAULT 0,
                cache_key     TEXT NOT NULL DEFAULT ''
            );
            CREATE TABLE IF NOT EXISTS progress (
                book_id    INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
                chapter    INTEGER NOT NULL DEFAULT 0,
                block      INTEGER NOT NULL DEFAULT 0,
                offset     INTEGER NOT NULL DEFAULT 0,
                page       INTEGER NOT NULL DEFAULT 1,
                percent    REAL NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS bookmarks (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                chapter    INTEGER NOT NULL,
                block      INTEGER NOT NULL,
                offset     INTEGER NOT NULL,
                page       INTEGER NOT NULL,
                label      TEXT NOT NULL DEFAULT '',
                note       TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS highlights (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                chapter    INTEGER NOT NULL,
                block      INTEGER NOT NULL,
                start      INTEGER NOT NULL,
                end        INTEGER NOT NULL,
                text       TEXT NOT NULL,
                note       TEXT NOT NULL DEFAULT '',
                color      TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sessions (
                id         INTEGER PRIMARY KEY AUTOINCREMENT,
                book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
                started_at INTEGER NOT NULL,
                ended_at   INTEGER NOT NULL,
                start_page INTEGER NOT NULL,
                end_page   INTEGER NOT NULL,
                seconds    INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS colors (
                value   TEXT PRIMARY KEY,
                used_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_bookmarks_book ON bookmarks(book_id);
            CREATE INDEX IF NOT EXISTS idx_highlights_book ON highlights(book_id);
            CREATE INDEX IF NOT EXISTS idx_sessions_book ON sessions(book_id);
            CREATE INDEX IF NOT EXISTS idx_sessions_started ON sessions(started_at);",
        )?;
        Ok(())
    }

    pub fn database_path() -> PathBuf {
        crate::util::data_dir().join("library.db")
    }

    pub fn upsert_book(&self, doc: &Document) -> Result<i64> {
        let path = doc.source_path.to_string_lossy().to_string();
        let now = now_ts();
        self.conn.execute(
            "INSERT INTO books (path, title, author, format, cover, added_at, total_chars,
                                page_estimate, source_size, source_mtime, cache_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(path) DO UPDATE SET
                title = excluded.title,
                author = excluded.author,
                format = excluded.format,
                cover = COALESCE(excluded.cover, books.cover),
                total_chars = excluded.total_chars,
                page_estimate = excluded.page_estimate,
                source_size = excluded.source_size,
                source_mtime = excluded.source_mtime,
                cache_key = excluded.cache_key",
            params![
                path,
                doc.title,
                doc.author,
                doc.format.as_str(),
                doc.cover,
                now,
                doc.total_chars() as i64,
                doc.estimated_pages(),
                doc.source_size as i64,
                doc.source_mtime,
                doc.cache_key,
            ],
        )?;
        let id = self
            .conn
            .query_row("SELECT id FROM books WHERE path = ?1", [path], |row| {
                row.get(0)
            })?;
        Ok(id)
    }

    pub fn mark_opened(&self, book_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE books SET last_opened = ?1 WHERE id = ?2",
            params![now_ts(), book_id],
        )?;
        Ok(())
    }

    pub fn list_books(&self) -> Result<Vec<BookRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT b.id, b.path, b.title, b.author, b.format, b.cover, b.added_at,
                    b.last_opened, b.total_chars, b.page_estimate,
                    p.chapter, p.block, p.offset, p.page, p.percent, p.updated_at
             FROM books b
             LEFT JOIN progress p ON p.book_id = b.id",
        )?;
        let rows = statement.query_map([], |row| {
            let progress = if row.get::<_, Option<i64>>(10)?.is_some() {
                Some(Progress {
                    chapter: row.get::<_, i64>(10)? as usize,
                    block: row.get::<_, i64>(11)? as usize,
                    offset: row.get::<_, i64>(12)? as usize,
                    page: row.get(13)?,
                    percent: row.get(14)?,
                    updated_at: row.get(15)?,
                })
            } else {
                None
            };
            Ok(BookRecord {
                id: row.get(0)?,
                path: PathBuf::from(row.get::<_, String>(1)?),
                title: row.get(2)?,
                author: row.get(3)?,
                format: row.get(4)?,
                cover: row.get(5)?,
                added_at: row.get(6)?,
                last_opened: row.get(7)?,
                total_chars: row.get::<_, i64>(8)? as usize,
                page_estimate: row.get(9)?,
                progress,
            })
        })?;
        let mut books = Vec::new();
        for book in rows {
            books.push(book?);
        }
        Ok(books)
    }

    pub fn remove_book(&self, book_id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM books WHERE id = ?1", [book_id])?;
        Ok(())
    }

    pub fn book_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM books", [], |row| row.get(0))?)
    }

    pub fn save_progress(
        &self,
        book_id: i64,
        locator: Locator,
        page: i64,
        percent: f32,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO progress (book_id, chapter, block, offset, page, percent, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(book_id) DO UPDATE SET
                chapter = excluded.chapter,
                block = excluded.block,
                offset = excluded.offset,
                page = excluded.page,
                percent = excluded.percent,
                updated_at = excluded.updated_at",
            params![
                book_id,
                locator.chapter as i64,
                locator.block as i64,
                locator.offset as i64,
                page,
                percent.clamp(0.0, 1.0),
                now_ts(),
            ],
        )?;
        Ok(())
    }

    pub fn add_bookmark(
        &self,
        book_id: i64,
        locator: Locator,
        page: i64,
        label: &str,
        note: &str,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO bookmarks (book_id, chapter, block, offset, page, label, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                book_id,
                locator.chapter as i64,
                locator.block as i64,
                locator.offset as i64,
                page,
                label,
                note,
                now_ts(),
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_bookmarks(&self, book_id: i64) -> Result<Vec<Bookmark>> {
        let mut statement = self.conn.prepare(
            "SELECT id, chapter, block, offset, page, label, note, created_at
             FROM bookmarks WHERE book_id = ?1 ORDER BY chapter, block, offset",
        )?;
        let rows = statement.query_map([book_id], |row| {
            Ok(Bookmark {
                id: row.get(0)?,
                chapter: row.get::<_, i64>(1)? as usize,
                block: row.get::<_, i64>(2)? as usize,
                offset: row.get::<_, i64>(3)? as usize,
                page: row.get(4)?,
                label: row.get(5)?,
                note: row.get(6)?,
                created_at: row.get(7)?,
            })
        })?;
        let mut items = Vec::new();
        for item in rows {
            items.push(item?);
        }
        Ok(items)
    }

    pub fn delete_bookmark(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM bookmarks WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn add_highlights(&self, book_id: i64, items: &[NewHighlight]) -> Result<()> {
        let now = now_ts();
        for item in items {
            self.conn.execute(
                "INSERT INTO highlights (book_id, chapter, block, start, end, text, note, color, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', ?7, ?8)",
                params![
                    book_id,
                    item.chapter as i64,
                    item.block as i64,
                    item.start as i64,
                    item.end as i64,
                    item.text,
                    item.color,
                    now,
                ],
            )?;
        }
        Ok(())
    }

    pub fn list_highlights(&self, book_id: i64) -> Result<Vec<Highlight>> {
        let mut statement = self.conn.prepare(
            "SELECT id, chapter, block, start, end, text, note, color, created_at
             FROM highlights WHERE book_id = ?1 ORDER BY chapter, block, start",
        )?;
        let rows = statement.query_map([book_id], |row| {
            Ok(Highlight {
                id: row.get(0)?,
                chapter: row.get::<_, i64>(1)? as usize,
                block: row.get::<_, i64>(2)? as usize,
                start: row.get::<_, i64>(3)? as usize,
                end: row.get::<_, i64>(4)? as usize,
                text: row.get(5)?,
                note: row.get(6)?,
                color: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;
        let mut items = Vec::new();
        for item in rows {
            items.push(item?);
        }
        Ok(items)
    }

    pub fn update_highlight_note(&self, id: i64, note: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE highlights SET note = ?1 WHERE id = ?2",
            params![note, id],
        )?;
        Ok(())
    }

    pub fn update_highlight_color(&self, id: i64, color: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE highlights SET color = ?1 WHERE id = ?2",
            params![color, id],
        )?;
        Ok(())
    }

    pub fn delete_highlight(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM highlights WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn record_color(&self, color: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO colors (value, used_at) VALUES (?1, ?2)
             ON CONFLICT(value) DO UPDATE SET used_at = excluded.used_at",
            params![color, now_ts()],
        )?;
        self.conn.execute(
            "DELETE FROM colors WHERE value NOT IN
                (SELECT value FROM colors ORDER BY used_at DESC LIMIT 10)",
            [],
        )?;
        Ok(())
    }

    pub fn recent_colors(&self) -> Result<Vec<String>> {
        let mut statement = self
            .conn
            .prepare("SELECT value FROM colors ORDER BY used_at DESC LIMIT 8")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut colors = Vec::new();
        for color in rows {
            colors.push(color?);
        }
        Ok(colors)
    }

    pub fn add_session(
        &self,
        book_id: i64,
        started_at: i64,
        ended_at: i64,
        start_page: i64,
        end_page: i64,
        seconds: i64,
    ) -> Result<()> {
        if seconds < 5 {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO sessions (book_id, started_at, ended_at, start_page, end_page, seconds)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![book_id, started_at, ended_at, start_page, end_page, seconds],
        )?;
        Ok(())
    }

    pub fn total_read_seconds(&self, book_id: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(SUM(seconds), 0) FROM sessions WHERE book_id = ?1",
            [book_id],
            |row| row.get(0),
        )?)
    }

    pub fn session_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?)
    }

    pub fn history(&self, limit: i64) -> Result<Vec<HistoryEntry>> {
        let mut statement = self.conn.prepare(
            "SELECT s.book_id, b.title, b.author, b.cover,
                    date(s.started_at, 'unixepoch', 'localtime') AS day,
                    MIN(s.start_page, s.end_page) AS first_page,
                    MAX(s.start_page, s.end_page) AS last_page,
                    SUM(s.seconds) AS seconds,
                    MAX(s.ended_at) AS last_at
             FROM sessions s
             JOIN books b ON b.id = s.book_id
             GROUP BY day, s.book_id
             ORDER BY last_at DESC
             LIMIT ?1",
        )?;
        let rows = statement.query_map([limit], |row| {
            Ok(HistoryEntry {
                book_id: row.get(0)?,
                title: row.get(1)?,
                author: row.get(2)?,
                cover: row.get(3)?,
                day: row.get(4)?,
                start_page: row.get(5)?,
                end_page: row.get(6)?,
                seconds: row.get(7)?,
                last_at: row.get(8)?,
            })
        })?;
        let mut entries = Vec::new();
        for entry in rows {
            entries.push(entry?);
        }
        Ok(entries)
    }

    pub fn stats(&self, days: i64) -> Result<Stats> {
        let total_seconds: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(seconds), 0) FROM sessions",
            [],
            |row| row.get(0),
        )?;
        let pages_read: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(MAX(0, ABS(end_page - start_page))), 0) FROM sessions",
            [],
            |row| row.get(0),
        )?;
        let books_touched: i64 =
            self.conn
                .query_row("SELECT COUNT(DISTINCT book_id) FROM sessions", [], |row| {
                    row.get(0)
                })?;
        let session_count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;

        let mut daily = Vec::new();
        {
            let mut statement = self.conn.prepare(
                "SELECT date(started_at, 'unixepoch', 'localtime') AS day, SUM(seconds)
                 FROM sessions
                 GROUP BY day ORDER BY day DESC LIMIT ?1",
            )?;
            let rows = statement.query_map([days], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                daily.push(row?);
            }
        }
        daily.reverse();

        let mut all_days = Vec::new();
        {
            let mut statement = self.conn.prepare(
                "SELECT DISTINCT date(started_at, 'unixepoch', 'localtime') AS day
                 FROM sessions ORDER BY day DESC",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                all_days.push(row?);
            }
        }
        let streak = streak_from_days(&all_days);
        let best_day = daily.iter().max_by_key(|(_, seconds)| *seconds).cloned();

        let mut top_books = Vec::new();
        {
            let mut statement = self.conn.prepare(
                "SELECT b.title, b.author, SUM(s.seconds) AS seconds
                 FROM sessions s JOIN books b ON b.id = s.book_id
                 GROUP BY s.book_id ORDER BY seconds DESC LIMIT 5",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                top_books.push(row?);
            }
        }

        Ok(Stats {
            total_seconds,
            pages_read,
            books_touched,
            days_active: all_days.len() as i64,
            streak,
            session_count,
            daily,
            top_books,
            best_day,
        })
    }

    pub fn last_error_is_missing(&self) -> bool {
        false
    }

    pub fn find_book_path(&self, path: &Path) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM books WHERE path = ?1",
                [path.to_string_lossy().to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }
}

fn streak_from_days(days: &[String]) -> i64 {
    use chrono::{Duration, NaiveDate};
    let mut streak = 0i64;
    let today = chrono::Local::now().date_naive();
    let mut expected = today;
    for day in days {
        let Ok(date) = NaiveDate::parse_from_str(day, "%Y-%m-%d") else {
            continue;
        };
        if date == expected {
            streak += 1;
            expected -= Duration::days(1);
        } else if streak == 0 && date == expected - Duration::days(1) {
            // Reading yesterday but not today still keeps the streak alive
            // until midnight.
            streak += 1;
            expected = date - Duration::days(1);
        } else if date < expected {
            break;
        }
    }
    streak
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_lifecycle() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        let doc = Document {
            title: "Test".into(),
            author: "Author".into(),
            chapters: vec![crate::model::Chapter {
                title: "One".into(),
                blocks: vec![crate::model::Block::paragraph("hello")],
            }],
            source_path: PathBuf::from("C:/books/test.epub"),
            ..Default::default()
        };
        let id = store.upsert_book(&doc).unwrap();
        store.mark_opened(id).unwrap();
        store
            .save_progress(id, Locator::new(0, 0, 3), 2, 0.5)
            .unwrap();
        let books = store.list_books().unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].page(), 2);
        assert_eq!(books[0].percent(), 0.5);

        store
            .add_bookmark(id, Locator::new(0, 0, 1), 1, "Start", "note")
            .unwrap();
        assert_eq!(store.list_bookmarks(id).unwrap().len(), 1);

        store
            .add_highlights(
                id,
                &[NewHighlight {
                    chapter: 0,
                    block: 0,
                    start: 0,
                    end: 5,
                    text: "hello".into(),
                    color: "#F6D365".into(),
                }],
            )
            .unwrap();
        assert_eq!(store.list_highlights(id).unwrap().len(), 1);

        let now = now_ts();
        store.add_session(id, now - 600, now, 1, 12, 600).unwrap();
        let stats = store.stats(30).unwrap();
        assert_eq!(stats.total_seconds, 600);
        assert_eq!(stats.pages_read, 11);
        assert_eq!(store.history(10).unwrap()[0].start_page, 1);
        assert_eq!(store.history(10).unwrap()[0].end_page, 12);
    }
}
