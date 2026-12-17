//! Numbered links: the page's links as a list, and Markdown with each link
//! rewritten as `[text][n]`. Used by `vefr read --json` and `vefr mcp`, where
//! a model reads the page and refers to links by number.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkRef {
    /// 1-based; the same URL always gets the same number.
    pub id: usize,
    pub text: String,
    pub url: String,
}

/// Find the links in `markdown`, numbered in order of first appearance.
pub fn collect(markdown: &str) -> Vec<LinkRef> {
    number(markdown).1
}

/// Rewrite every link `[text](url)` as `[text][n]` and return the numbered links.
/// Images are left alone.
pub fn number(markdown: &str) -> (String, Vec<LinkRef>) {
    let mut links: Vec<LinkRef> = Vec::new();
    // (link range in the source, inner range, id)
    let mut edits: Vec<(
        std::ops::Range<usize>,
        Option<std::ops::Range<usize>>,
        usize,
    )> = Vec::new();

    let mut current: Option<Open> = None;
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    for (event, range) in Parser::new_ext(markdown, opts).into_offset_iter() {
        match event {
            Event::Start(Tag::Link { dest_url, .. }) => {
                current = Some(Open {
                    range,
                    url: dest_url.to_string(),
                    inner: None,
                    text: String::new(),
                });
            }
            Event::End(TagEnd::Link) => {
                let Some(open) = current.take() else { continue };
                let text = open.text.split_whitespace().collect::<Vec<_>>().join(" ");
                let id = match links.iter().find(|l| l.url == open.url) {
                    Some(l) => l.id,
                    None => {
                        let id = links.len() + 1;
                        links.push(LinkRef {
                            id,
                            text,
                            url: open.url,
                        });
                        id
                    }
                };
                edits.push((open.range, open.inner, id));
            }
            other => {
                if let Some(open) = current.as_mut() {
                    open.inner = Some(match open.inner.take() {
                        Some(r) => r.start.min(range.start)..r.end.max(range.end),
                        None => range,
                    });
                    match other {
                        Event::Text(t) | Event::Code(t) => open.text.push_str(&t),
                        Event::SoftBreak | Event::HardBreak => open.text.push(' '),
                        _ => {}
                    }
                }
            }
        }
    }

    let mut out = String::with_capacity(markdown.len());
    let mut pos = 0;
    for (range, inner, id) in edits {
        out.push_str(&markdown[pos..range.start]);
        let inner = inner.map_or("", |r| markdown[r].trim());
        let inner = if inner.is_empty() {
            &links[id - 1].url
        } else {
            inner
        };
        out.push_str(&format!("[{inner}][{id}]"));
        pos = range.end;
    }
    out.push_str(&markdown[pos..]);
    (out, links)
}

struct Open {
    range: std::ops::Range<usize>,
    url: String,
    inner: Option<std::ops::Range<usize>>,
    text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_links_and_reuses_ids_for_repeated_urls() {
        let md = "See [the **docs**](https://d.example/) and <https://a.example/>.\n\n\
                  - [Docs again](https://d.example/)\n- ![pic](https://i.example/p.png)";
        let (text, links) = number(md);
        assert_eq!(
            text,
            "See [the **docs**][1] and [https://a.example/][2].\n\n\
             - [Docs again][1]\n- ![pic](https://i.example/p.png)"
        );
        assert_eq!(
            links,
            [
                LinkRef {
                    id: 1,
                    text: "the docs".into(),
                    url: "https://d.example/".into()
                },
                LinkRef {
                    id: 2,
                    text: "https://a.example/".into(),
                    url: "https://a.example/".into()
                },
            ]
        );
    }

    #[test]
    fn link_wrapping_an_image_keeps_the_image() {
        let (text, links) = number("[![Logo](https://i.example/l.png)](https://home.example/)");
        assert_eq!(text, "[![Logo](https://i.example/l.png)][1]");
        assert_eq!(links[0].url, "https://home.example/");
    }
}
