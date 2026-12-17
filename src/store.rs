//! Persistent history, bookmarks and browser cookies (saved logins), in SQLite.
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
    -- Browser cookies, as CDP cookie objects. expires is seconds since the
    -- epoch, or -1 for a session cookie (kept until removed, so logins that
    -- use one survive a restart).
    CREATE TABLE IF NOT EXISTS cookies (
        name    TEXT NOT NULL,
        domain  TEXT NOT NULL,
        path    TEXT NOT NULL,
        expires REAL NOT NULL,
        json    TEXT NOT NULL,
        PRIMARY KEY (name, domain, path)
    );
";

/// What identifies a cookie: name, domain, path.
pub type CookieKey = (String, String, String);

/// The key of a CDP cookie object.
pub fn cookie_key(cookie: &serde_json::Value) -> Option<CookieKey> {
    let field = |k: &str| cookie[k].as_str().map(str::to_owned);
    Some((field("name")?, field("domain")?, field("path")?))
}

/// A site with saved cookies, for `vefr logins`.
#[derive(Debug, Clone, PartialEq)]
pub struct Site {
    /// The domain without a leading dot.
    pub domain: String,
    pub cookies: usize,
    /// When the last cookie expires (local time, `YYYY-MM-DD`), or `None`
    /// if they're all session cookies.
    pub expires: Option<String>,
}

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
        // Cookies are as good as passwords: only the owner may read the file.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        // Several vefr processes (the reader, an MCP server) can share the file.
        conn.busy_timeout(std::time::Duration::from_secs(3))?;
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

    /// Saved cookies that haven't expired, as CDP cookie objects. Expired
    /// ones are deleted.
    pub fn cookies(&self) -> Result<Vec<serde_json::Value>> {
        self.conn.execute(
            "DELETE FROM cookies WHERE expires >= 0 AND expires < ?1",
            [now()],
        )?;
        let mut stmt = self.conn.prepare("SELECT json FROM cookies")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for json in rows {
            if let Ok(v) = serde_json::from_str(&json?) {
                out.push(v);
            }
        }
        Ok(out)
    }

    /// Save the browser's `current` cookies, and delete `gone`: cookies this
    /// process saw before that the browser no longer has (logged out,
    /// expired). Cookies saved by other processes are left alone.
    pub fn save_cookies(
        &mut self,
        current: &[serde_json::Value],
        gone: &[CookieKey],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (name, domain, path) in gone {
            tx.execute(
                "DELETE FROM cookies WHERE name = ?1 AND domain = ?2 AND path = ?3",
                params![name, domain, path],
            )?;
        }
        for cookie in current {
            let Some((name, domain, path)) = cookie_key(cookie) else {
                continue;
            };
            let expires = match cookie["session"].as_bool() {
                Some(true) => -1.0,
                _ => cookie["expires"].as_f64().unwrap_or(-1.0),
            };
            tx.execute(
                "INSERT OR REPLACE INTO cookies (name, domain, path, expires, json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![name, domain, path, expires, cookie.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Sites with saved cookies, by domain.
    pub fn logins(&self) -> Result<Vec<Site>> {
        let mut stmt = self.conn.prepare(
            "SELECT ltrim(domain, '.') AS d, COUNT(*),
                    CASE WHEN MAX(expires) < 0 THEN NULL
                         ELSE date(MAX(expires), 'unixepoch', 'localtime') END
             FROM cookies GROUP BY d ORDER BY d",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Site {
                domain: r.get(0)?,
                cookies: r.get::<_, i64>(1)? as usize,
                expires: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forget the cookies of `domain` and its subdomains. Returns how many.
    pub fn remove_logins(&self, domain: &str) -> Result<usize> {
        let domain = domain.trim().trim_start_matches('.').to_lowercase();
        Ok(self.conn.execute(
            "DELETE FROM cookies WHERE ltrim(lower(domain), '.') = ?1
             OR lower(domain) LIKE '%.' || ?1",
            [domain],
        )?)
    }

    /// Forget all saved cookies. Returns how many.
    pub fn clear_logins(&self) -> Result<usize> {
        Ok(self.conn.execute("DELETE FROM cookies", [])?)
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

    fn cookie(name: &str, domain: &str, expires: f64) -> serde_json::Value {
        serde_json::json!({
            "name": name, "value": "v", "domain": domain, "path": "/",
            "expires": expires, "session": expires < 0.0,
        })
    }

    #[test]
    fn cookies_are_saved_merged_and_forgotten() {
        let mut s = Store::open_in_memory().unwrap();
        let later = (now() + 86_400) as f64;
        s.save_cookies(
            &[
                cookie("sid", ".github.com", later),
                cookie("tz", "github.com", -1.0),
                cookie("a", "docs.example.org", later),
                cookie("old", "x.example", 1000.0),
            ],
            &[],
        )
        .unwrap();
        // Expired cookies are dropped on load.
        assert_eq!(s.cookies().unwrap().len(), 3);

        // Another process logged out of docs.example.org; github stays.
        let gone = [cookie_key(&cookie("a", "docs.example.org", later)).unwrap()];
        s.save_cookies(&[], &gone).unwrap();
        let sites = s.logins().unwrap();
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].domain, "github.com");
        assert_eq!(sites[0].cookies, 2);
        assert!(sites[0].expires.is_some());

        // Removing a domain covers its subdomains, and nothing else.
        s.save_cookies(
            &[
                cookie("b", "api.github.com", -1.0),
                cookie("c", "notgithub.com", -1.0),
            ],
            &[],
        )
        .unwrap();
        assert_eq!(s.remove_logins("GitHub.com").unwrap(), 3);
        assert_eq!(s.logins().unwrap()[0].domain, "notgithub.com");
        assert_eq!(s.clear_logins().unwrap(), 1);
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
