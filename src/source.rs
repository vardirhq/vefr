//! Loading HTML from a URL, a local file, or stdin.

use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result, bail};

#[derive(Debug, Default)]
pub struct Document {
    pub html: String,
    /// The final URL after redirects, when the document came from the web.
    pub url: Option<String>,
    /// The browser's accessibility tree, when the accessibility view was asked for.
    pub ax: Option<crate::ax::Tree>,
    /// The page is still open in the browser, so its controls can be used.
    pub live: Option<crate::chrome::Live>,
}

const USER_AGENT: &str = concat!("vefr/", env!("CARGO_PKG_VERSION"));

/// Load `target`, rendering it in headless Chromium first when `js` is set.
/// `ax` also reads the accessibility tree (and implies `js`).
pub fn load_with(target: &str, js: bool, ax: bool) -> Result<Document> {
    if !js && !ax {
        return load(target);
    }
    if target == "-" {
        bail!("--js and --ax can't read stdin; give a URL or a file");
    }
    if target.starts_with("http://") || target.starts_with("https://") {
        return crate::chrome::render(target, ax);
    }
    let path = std::path::Path::new(target);
    if path.exists() {
        let abs = std::fs::canonicalize(path).with_context(|| format!("reading {target}"))?;
        let mut doc = crate::chrome::render(&format!("file://{}", abs.display()), ax)?;
        doc.url = None; // relative links resolve as for any local file
        return Ok(doc);
    }
    if target.contains('.') && !target.contains(char::is_whitespace) {
        return crate::chrome::render(&format!("https://{target}"), ax);
    }
    bail!("`{target}` is not a URL or an existing file")
}

pub fn load(target: &str) -> Result<Document> {
    if target == "-" {
        let mut html = String::new();
        std::io::stdin()
            .read_to_string(&mut html)
            .context("reading HTML from stdin")?;
        return Ok(Document {
            html,
            ..Document::default()
        });
    }

    if target.starts_with("http://") || target.starts_with("https://") {
        return fetch(target);
    }

    if std::path::Path::new(target).exists() {
        let html = std::fs::read_to_string(target).with_context(|| format!("reading {target}"))?;
        return Ok(Document {
            html,
            ..Document::default()
        });
    }

    // Bare host such as `example.com`: assume https.
    if target.contains('.') && !target.contains(char::is_whitespace) {
        return fetch(&format!("https://{target}"));
    }

    bail!("`{target}` is not a URL or an existing file")
}

/// How many `<meta http-equiv="refresh">` redirects to follow.
const MAX_META_REFRESH: usize = 5;

fn fetch(url: &str) -> Result<Document> {
    let mut doc = fetch_once(url)?;
    for _ in 0..MAX_META_REFRESH {
        let Some(base) = doc.url.as_deref() else {
            break;
        };
        let Some(next) = meta_refresh_target(&doc.html, base) else {
            break;
        };
        doc = fetch_once(&next)?;
    }
    Ok(doc)
}

/// Find the target of a `<meta http-equiv="refresh" content="0; url=...">` tag.
fn meta_refresh_target(html: &str, base: &str) -> Option<String> {
    let doc = dom_smoothie::dom_query::Document::from(html);
    let meta = doc.select(r#"meta[http-equiv="refresh" i]"#);
    let content = meta.attr("content")?;
    let (_, rest) = content.split_once(';')?;
    let rest = rest.trim();
    let target = rest
        .strip_prefix("url=")
        .or_else(|| rest.strip_prefix("URL="))
        .or_else(|| rest.strip_prefix("Url="))?
        .trim()
        .trim_matches(|c| c == '\'' || c == '"');
    let resolved = url::Url::parse(base).ok()?.join(target).ok()?;
    (resolved.as_str() != base).then(|| resolved.to_string())
}

fn fetch_once(url: &str) -> Result<Document> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(30))
        .build()?;
    let resp = client
        .get(url)
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5",
        )
        .send()
        .with_context(|| format!("fetching {url}"))?;

    let status = resp.status();
    if !status.is_success() {
        bail!("{url} returned {status}");
    }
    let final_url = resp.url().to_string();
    let html = resp
        .text()
        .with_context(|| format!("reading body of {url}"))?;
    Ok(Document {
        html,
        url: Some(final_url),
        ..Document::default()
    })
}

#[cfg(test)]
mod tests {
    use super::meta_refresh_target;

    #[test]
    fn follows_relative_meta_refresh() {
        let html = r#"<meta http-equiv="refresh" content="0; url=../new/">"#;
        assert_eq!(
            meta_refresh_target(html, "https://a.example/x/old/").as_deref(),
            Some("https://a.example/x/new/")
        );
    }

    #[test]
    fn ignores_pages_without_refresh() {
        assert_eq!(meta_refresh_target("<p>hi</p>", "https://a.example/"), None);
    }

    #[test]
    fn ignores_refresh_to_self() {
        let html = r#"<meta http-equiv="Refresh" content="30; URL=https://a.example/">"#;
        assert_eq!(meta_refresh_target(html, "https://a.example/"), None);
    }
}
