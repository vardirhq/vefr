//! Persistent history and bookmarks, in SQLite.
//!
//! The database lives at `$VEFR_DATA_DIR/vefr.db`, or in the platform data
//! directory (`~/.local/share/vefr` on Linux, `~/Library/Application Support/vefr`
//! on macOS).

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

pub struct Store {
    conn: Connection,
}

/// One history or bookmark row. `when` is local time, `YYYY-MM-DD HH:MM`.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub url: String,
    pub title: String,
    pub when: String,
}

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS history (
        id         INTEGER PRIMARY KEY,
        url        TEXT NOT NULL,
        title      TEXT NOT NULL,
        visited_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS history_url ON history(url);
    CREATE TABLE IF NOT EXISTS bookmarks (
        url        TEXT PRIMARY KEY,
        title      TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
";

pub fn db_path() -> Result<PathBuf> {
    let dir = match std::env::var_os("VEFR_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => dirs::data_dir()
            .context("no data directory on this system; set VEFR_DATA_DIR")?
            .join("vefr"),
    };
    Ok(dir.join("vefr.db"))
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

impl Store {
    pub fn open() -> Result<Self> {
        let path = db_path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn =
            Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA).context("creating tables")?;
        Ok(Store { conn })
    }

    pub fn record_visit(&self, url: &str, title: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO history (url, title, visited_at) VALUES (?1, ?2, ?3)",
            params![url, title, now()],
        )?;
        Ok(())
    }

    /// Most recently visited pages, newest first, one row per URL.
    pub fn history(&self, limit: usize) -> Result<Vec<Item>> {
        self.items(
            "SELECT url, title, datetime(visited_at, 'unixepoch', 'localtime')
             FROM history h
             WHERE id = (SELECT MAX(id) FROM history WHERE url = h.url)
             ORDER BY id DESC LIMIT ?1",
            limit,
        )
    }

    pub fn clear_history(&self) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM history", [])?)
    }

    pub fn bookmarks(&self) -> Result<Vec<Item>> {
        self.items(
            "SELECT url, title, datetime(created_at, 'unixepoch', 'localtime')
             FROM bookmarks ORDER BY created_at DESC, rowid DESC LIMIT ?1",
            usize::MAX >> 1,
        )
    }

    pub fn is_bookmarked(&self, url: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM bookmarks WHERE url = ?1", [url], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Bookmark `url`, or remove the bookmark if it exists. Returns whether
    /// the page is bookmarked afterwards.
    pub fn toggle_bookmark(&self, url: &str, title: &str) -> Result<bool> {
        if self.remove_bookmark(url)? {
            return Ok(false);
        }
        self.conn.execute(
            "INSERT INTO bookmarks (url, title, created_at) VALUES (?1, ?2, ?3)",
            params![url, title, now()],
        )?;
        Ok(true)
    }

    pub fn remove_bookmark(&self, url: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM bookmarks WHERE url = ?1", [url])?
            > 0)
    }

    fn items(&self, sql: &str, limit: usize) -> Result<Vec<Item>> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(Item {
                url: r.get(0)?,
                title: r.get(1)?,
                when: r.get::<_, String>(2)?.chars().take(16).collect(),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// A Markdown page listing `items` as links, for the reader's built-in pages.
pub fn list_page(heading: &str, items: &[Item], empty: &str) -> String {
    let mut md = format!("# {heading}\n\n");
    if items.is_empty() {
        md.push_str(empty);
        md.push('\n');
    }
    for item in items {
        let title = if item.title.trim().is_empty() {
            &item.url
        } else {
            &item.title
        };
        md.push_str(&format!(
            "- [{}](<{}>)  \n  `{}` · {}\n",
            escape(title.trim()),
            item.url.replace('>', "%3E"),
            item.when,
            escape(&item.url)
        ));
    }
    md
}

/// Escape Markdown punctuation in link text.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '[' | ']' | '*' | '_' | '`' | '<' | '>' | '#') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_newest_first_and_deduplicated() {
        let s = Store::open_in_memory().unwrap();
        s.record_visit("https://a.example/", "A").unwrap();
        s.record_visit("https://b.example/", "B").unwrap();
        s.record_visit("https://a.example/", "A again").unwrap();
        let h = s.history(10).unwrap();
        let urls: Vec<_> = h
            .iter()
            .map(|i| (i.url.as_str(), i.title.as_str()))
            .collect();
        assert_eq!(
            urls,
            [
                ("https://a.example/", "A again"),
                ("https://b.example/", "B")
            ]
        );
        assert_eq!(h[0].when.len(), 16);
        assert_eq!(s.history(1).unwrap().len(), 1);
        assert_eq!(s.clear_history().unwrap(), 3);
        assert!(s.history(10).unwrap().is_empty());
    }

    #[test]
    fn bookmarks_toggle() {
        let s = Store::open_in_memory().unwrap();
        assert!(!s.is_bookmarked("https://a.example/").unwrap());
        assert!(s.toggle_bookmark("https://a.example/", "A").unwrap());
        assert!(s.is_bookmarked("https://a.example/").unwrap());
        assert_eq!(s.bookmarks().unwrap()[0].title, "A");
        assert!(!s.toggle_bookmark("https://a.example/", "A").unwrap());
        assert!(s.bookmarks().unwrap().is_empty());
    }

    #[test]
    fn list_page_escapes_titles_and_renders_links() {
        let items = [Item {
            url: "https://x.example/a_(b)".into(),
            title: "[Weird] *title*".into(),
            when: "2026-12-17 10:00".into(),
        }];
        let md = list_page("History", &items, "Nothing yet.");
        let l = crate::layout::layout(&md, 80);
        assert_eq!(l.links[0].url, "https://x.example/a_(b)");
        assert!(l.text.iter().any(|t| t.contains("[Weird] *title*")));
        assert!(list_page("History", &[], "Nothing yet.").contains("Nothing yet."));
    }
}
