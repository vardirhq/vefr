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

/// The page for a loaded document: the accessibility view when the document
/// carries the browser's accessibility tree, otherwise [`extract`].
pub fn page(doc: &crate::source::Document, main_content: bool) -> Result<Page> {
    match &doc.ax {
        Some(tree) => Ok(tree.page(doc.url.as_deref())),
        None => extract(&doc.html, doc.url.as_deref(), main_content),
    }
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
/// and make links absolute.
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

    doc.select("body").html().to_string()
}

/// Fixes applied to the HTML of both views just before conversion.
fn tidy(html: &str) -> String {
    let doc = dom_smoothie::dom_query::Document::from(html);

    // Content the page doesn't show: dialogs, hidden and aria-hidden elements.
    doc.select(
        r#"dialog, [hidden], [aria-hidden="true"], [style*="display:none"], [style*="display: none"]"#,
    )
    .remove();

    // Inline SVG is icons and logos; there's no text worth keeping.
    doc.select("svg").remove();

    // Images without alt text have nothing to say in a terminal.
    for img in doc.select("img").iter() {
        if img.attr("alt").is_none_or(|alt| alt.trim().is_empty()) {
            img.remove();
        }
    }

    // Links wrapping block elements (a timestamp and a headline, say) turn into
    // one run of text where only CSS kept the pieces apart. Flatten them to
    // plain text with a space between blocks: mark the end of each block,
    // read the text, then turn the marks into spaces.
    const MARK: char = '\u{E000}';
    const BLOCKS: &str =
        "time, div, p, h1, h2, h3, h4, h5, h6, li, section, article, header, footer";
    for a in doc.select("a").iter() {
        let blocks = a.select(BLOCKS);
        if blocks.is_empty() {
            continue;
        }
        blocks.append_html(format!("<span>{MARK}</span>"));
        let text = a.text().replace(MARK, " ");
        a.set_text(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    }

    // Links left with nothing to show (icons, vote arrows, images removed above).
    for a in doc.select("a").iter() {
        if a.text().trim().is_empty() && a.select("img").is_empty() {
            a.remove();
        }
    }

    // Empty list items (ad slots and the like) would still take a number.
    for li in doc.select("li").iter() {
        if li.text().trim().is_empty() && li.select("img").is_empty() {
            li.remove();
        }
    }

    doc.select("body").html().to_string()
}

fn html_to_markdown(html: &str) -> Result<String> {
    let html = tidy(html);
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "noscript", "iframe", "svg", "form", "button", "nav",
        ])
        .build();
    let md = converter
        .convert(&html)
        .context("converting HTML to Markdown")?;
    Ok(md.trim().to_owned())
}

fn page_title(html: &str) -> Option<String> {
    let doc = dom_smoothie::dom_query::Document::from(html);
    // Only the document's own <title>: SVG icons have <title> elements too.
    let title = doc.select("head title").first().text();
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
    fn tidy_separates_glued_text_and_drops_noise() {
        let html = r#"<html><head><title>News</title></head><body>
            <svg><title>Icon</title></svg>
            <a href="https://n.example/badge"><svg><title>Badge</title></svg></a>
            <dialog><p>Log out?</p></dialog><div hidden>Secret</div>
            <ol>
              <li><a href="https://n.example/1"><div><time>kl. 17:38</time><h3>First</h3></div></a></li>
              <li><div></div></li>
              <li><a href="https://n.example/2"><div><time>kl. 17:31</time><h3>Second</h3></div></a></li>
            </ol>
            <p><a href="https://n.example/pic"><img src="https://n.example/a.png"></a>
               <img src="https://n.example/b.png" alt="Chart"></p>
            </body></html>"#;
        let page = extract(html, Some("https://n.example/"), false).unwrap();
        assert_eq!(page.title, "News");
        let lines: Vec<&str> = page.body.lines().collect();
        assert_eq!(lines[0], "1.  [kl. 17:38 First](https://n.example/1)");
        assert_eq!(lines[1], "2.  [kl. 17:31 Second](https://n.example/2)");
        assert!(!page.body.contains("Log out") && !page.body.contains("Secret"));
        assert!(page.body.contains("![Chart]") && !page.body.contains("a.png"));
        assert!(!page.body.contains("[]("), "{}", page.body);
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
