//! Output: plain Markdown, or Markdown styled for the terminal.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;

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

/// The page body as Markdown, without a heading that repeats the title.
pub fn body(page: &Page) -> &str {
    strip_leading_title(&page.body, &page.title)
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
/// Markdown styled for the terminal (ANSI escapes), wrapped to `width`
/// columns. Uses the same layout as the interactive reader.
pub fn styled(markdown: &str, width: Option<usize>) -> String {
    let width = width.unwrap_or_else(|| {
        let cols = ratatui::crossterm::terminal::size().map_or(80, |(c, _)| c);
        (cols as usize).clamp(40, 100)
    });
    let mut out = String::new();
    for line in crate::layout::layout(markdown, width).lines {
        out.push_str(&ansi_line(&line));
        out.push('\n');
    }
    out
}

/// One line as text with ANSI escapes, emitting codes only where the style changes.
fn ansi_line(line: &Line) -> String {
    let mut out = String::new();
    let mut current = Style::default();
    for span in &line.spans {
        let style = line.style.patch(span.style);
        if style != current {
            if current != Style::default() {
                out.push_str("\x1b[0m");
            }
            out.push_str(&sgr(style));
            current = style;
        }
        out.push_str(&span.content);
    }
    if current != Style::default() {
        out.push_str("\x1b[0m");
    }
    out
}

/// The SGR escape sequence for `style` (empty for the default style).
fn sgr(style: Style) -> String {
    let mut codes: Vec<String> = Vec::new();
    for (modifier, code) in [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::CROSSED_OUT, "9"),
    ] {
        if style.add_modifier.contains(modifier) {
            codes.push(code.into());
        }
    }
    if let Some(c) = style.fg.and_then(color_code) {
        codes.push(c.to_string());
    }
    if let Some(c) = style.bg.and_then(color_code) {
        codes.push((c + 10).to_string());
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}

fn color_code(color: Color) -> Option<u8> {
    Some(match color {
        Color::Black => 30,
        Color::Red => 31,
        Color::Green => 32,
        Color::Yellow => 33,
        Color::Blue => 34,
        Color::Magenta => 35,
        Color::Cyan => 36,
        Color::Gray => 37,
        Color::DarkGray => 90,
        Color::White => 97,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_output_only_emits_codes_on_style_changes() {
        let out = styled("plain words here and **bold words here**", Some(80));
        assert_eq!(out, "plain words here and \x1b[1mbold words here\x1b[0m\n");
    }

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
