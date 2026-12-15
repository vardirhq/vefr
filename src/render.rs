//! Output: plain Markdown, or Markdown styled for the terminal.

use crate::reader::Page;

/// Render a page as a self-contained Markdown document.
pub fn to_markdown(page: &Page) -> String {
    let mut out = String::new();
    if !page.title.is_empty() {
        out.push_str(&format!("# {}\n\n", page.title.trim()));
    }

    let meta: Vec<String> = [
        page.byline.clone(),
        page.site_name.clone(),
        page.url.as_ref().map(|u| format!("<{u}>")),
    ]
    .into_iter()
    .flatten()
    .map(|s| s.trim().to_owned())
    .filter(|s| !s.is_empty())
    .collect();
    if !meta.is_empty() {
        out.push_str(&format!("*{}*\n\n", meta.join(" · ")));
    }

    // Readability often repeats the title as the first heading.
    let body = strip_leading_title(&page.body, &page.title);
    out.push_str(body);
    out.push('\n');
    out
}

fn strip_leading_title<'a>(body: &'a str, title: &str) -> &'a str {
    let title = title.trim();
    let first = body.lines().next().unwrap_or("");
    let heading = first.trim_start_matches('#').trim();
    if first.starts_with('#') && !title.is_empty() && heading == title {
        body[first.len()..].trim_start()
    } else {
        body
    }
}

/// Print Markdown with terminal styling, wrapped to `width` columns.
pub fn print_styled(markdown: &str, width: Option<usize>) {
    let width = width.unwrap_or_else(|| {
        let (cols, _) = termimad::terminal_size();
        (cols as usize).clamp(40, 100)
    });
    let skin = termimad::MadSkin::default();
    print!("{}", skin.text(markdown, Some(width)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_has_title_meta_and_no_duplicate_heading() {
        let page = Page {
            title: "Hello".into(),
            byline: Some("Ada".into()),
            site_name: None,
            url: Some("https://x.example/".into()),
            body: "# Hello\n\nBody text.".into(),
        };
        assert_eq!(
            to_markdown(&page),
            "# Hello\n\n*Ada · <https://x.example/>*\n\nBody text.\n"
        );
    }
}
