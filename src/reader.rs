//! Turning HTML into a clean `Page`: readability extraction plus HTML → Markdown.

use anyhow::{Context, Result};
use dom_smoothie::{Config, Readability};

pub struct Page {
    pub title: String,
    pub byline: Option<String>,
    pub site_name: Option<String>,
    pub url: Option<String>,
    /// Body content as Markdown.
    pub body: String,
}

/// Extract a page. With `main_content` set, readability picks out the article;
/// if it can't find one, the whole document is converted instead.
pub fn extract(html: &str, url: Option<&str>, main_content: bool) -> Result<Page> {
    if main_content {
        let mut readability =
            Readability::new(html, url, Some(Config::default())).context("parsing HTML")?;
        if let Ok(article) = readability.parse() {
            return Ok(Page {
                title: article.title,
                byline: article.byline,
                site_name: article.site_name,
                url: url.map(str::to_owned),
                body: html_to_markdown(&article.content)?,
            });
        }
    }

    Ok(Page {
        title: page_title(html).unwrap_or_default(),
        byline: None,
        site_name: None,
        url: url.map(str::to_owned),
        body: html_to_markdown(&clean_page(html, url))?,
    })
}

/// Prepare a whole page for conversion: drop `<head>` and non-content tags,
/// make links absolute, and remove links with no visible text (icons, vote arrows).
fn clean_page(html: &str, url: Option<&str>) -> String {
    let doc = dom_smoothie::dom_query::Document::from(html);
    doc.select("head, script, style, noscript, template")
        .remove();

    if let Some(base) = url.and_then(|u| url::Url::parse(u).ok()) {
        for (selector, attr) in [("a[href]", "href"), ("img[src]", "src")] {
            for el in doc.select(selector).iter() {
                if let Some(value) = el.attr(attr)
                    && let Ok(abs) = base.join(&value)
                {
                    el.set_attr(attr, abs.as_str());
                }
            }
        }
    }

    for a in doc.select("a").iter() {
        if a.text().trim().is_empty() && a.select("img[alt]").is_empty() {
            a.remove();
        }
    }

    doc.select("body").html().to_string()
}

fn html_to_markdown(html: &str) -> Result<String> {
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "noscript", "iframe", "svg", "form", "button", "nav",
        ])
        .build();
    let md = converter
        .convert(html)
        .context("converting HTML to Markdown")?;
    Ok(md.trim().to_owned())
}

fn page_title(html: &str) -> Option<String> {
    let doc = dom_smoothie::dom_query::Document::from(html);
    let title = doc.select("title").text();
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_mode_resolves_links_and_drops_empty_ones() {
        let html = r#"<html><head><title>T</title></head><body>
            <a href="vote?id=1"> </a><a href="/item?id=1">Story</a></body></html>"#;
        let page = extract(html, Some("https://news.example/"), false).unwrap();
        assert_eq!(page.title, "T");
        assert_eq!(page.body, "[Story](https://news.example/item?id=1)");
    }

    #[test]
    fn reader_mode_extracts_article() {
        let para = "<p>Vefr renders the web in a terminal. It keeps the words and drops the clutter, \
                    so reading documentation feels calm and fast again.</p>";
        let html = format!(
            "<html><head><title>Hello</title></head><body><nav><a href='/'>Home</a></nav>\
             <article><h1>Hello</h1>{}</article></body></html>",
            para.repeat(5)
        );
        let page = extract(&html, None, true).unwrap();
        assert_eq!(page.title, "Hello");
        assert!(page.body.contains("Vefr renders the web"));
        assert!(!page.body.contains("Home"));
    }
}
