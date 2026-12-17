//! Lay out Markdown as wrapped, styled terminal lines, remembering where each link is.
//!
//! The interactive reader draws these lines, and styled `vefr read` prints them
//! as ANSI text. Every link's screen position is recorded so the reader can
//! draw hint labels and follow mouse clicks.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// A link's destination and where its text first appears.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub url: String,
    /// Line index in [`Layout::lines`].
    pub line: usize,
    /// Display column where the link text starts.
    pub col: usize,
}

#[derive(Default)]
pub struct Layout {
    pub lines: Vec<Line<'static>>,
    /// Plain text of each line, for searching.
    pub text: Vec<String>,
    pub links: Vec<Link>,
    /// Every on-screen piece of every link (a link can wrap over several
    /// lines), for mouse clicks.
    pub areas: Vec<LinkArea>,
}

/// A clickable stretch of one line: columns `start..end` lead to `url`.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkArea {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub url: String,
}

impl Layout {
    /// The link under a screen position, if any.
    pub fn link_at(&self, line: usize, col: usize) -> Option<&str> {
        self.areas
            .iter()
            .find(|a| a.line == line && (a.start..a.end).contains(&col))
            .map(|a| a.url.as_str())
    }
}

/// A run of text with one style, optionally part of link `link`.
#[derive(Clone)]
struct Seg {
    text: String,
    style: Style,
    link: Option<usize>,
}

struct ListState {
    next: Option<u64>,
}

pub fn layout(markdown: &str, width: usize) -> Layout {
    let width = width.max(20);
    let mut b = Builder {
        width,
        ..Default::default()
    };
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;

    for event in Parser::new_ext(markdown, opts) {
        b.event(event);
    }
    b.flush();
    while b.out.lines.last().is_some_and(|l| l.width() == 0) {
        b.out.lines.pop();
        b.out.text.pop();
    }
    b.out
}

#[derive(Default)]
struct Builder {
    width: usize,
    out: Layout,
    segs: Vec<Seg>,
    /// Style modifiers in effect (bold, italic, heading, ...), innermost last.
    styles: Vec<Style>,
    link_urls: Vec<String>,
    current_link: Option<usize>,
    lists: Vec<ListState>,
    /// Prefix for the first line of the pending block (bullet), if any.
    pending_bullet: Option<String>,
    /// Width of the current list item's bullet, so later lines of the item
    /// (after a line break or in a second paragraph) line up under its text.
    item_hang: Option<usize>,
    quote_depth: usize,
    in_code_block: bool,
    in_image: bool,
    table_row: Vec<String>,
    in_table_cell: bool,
    /// Links already given a position (only the first occurrence gets a hint).
    seen: Vec<usize>,
}

const LINK: Style = Style::new()
    .fg(Color::Cyan)
    .add_modifier(Modifier::UNDERLINED);
/// Form controls in the accessibility view: highlighted, not underlined.
const CONTROL: Style = Style::new().fg(Color::Black).bg(Color::Gray);
const CODE: Style = Style::new().fg(Color::Yellow);
const DIM: Style = Style::new().fg(Color::DarkGray);

impl Builder {
    fn style(&self) -> Style {
        let mut s = self
            .styles
            .iter()
            .fold(Style::default(), |acc, s| acc.patch(*s));
        if let Some(id) = self.current_link {
            let control = self.link_urls[id].starts_with(crate::ax::CONTROL_PREFIX);
            s = s.patch(if control { CONTROL } else { LINK });
        }
        s
    }

    fn push_text(&mut self, text: &str, style: Style) {
        if self.in_table_cell {
            if let Some(cell) = self.table_row.last_mut() {
                cell.push_str(text);
            }
            return;
        }
        self.segs.push(Seg {
            text: text.to_owned(),
            style,
            link: self.current_link,
        });
    }

    fn indent(&self) -> String {
        let quote = "│ ".repeat(self.quote_depth);
        let list = "  ".repeat(self.lists.len().saturating_sub(1));
        format!("{quote}{list}")
    }

    fn blank(&mut self) {
        if self.out.lines.last().is_some_and(|l| l.width() > 0) {
            self.push_line(Line::default());
        }
    }

    fn push_line(&mut self, line: Line<'static>) {
        let text = line.spans.iter().map(|s| s.content.as_ref()).collect();
        self.out.text.push(text);
        self.out.lines.push(line);
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => {
                if self.in_code_block {
                    self.code_text(&t);
                } else if self.in_image {
                    self.push_text(&t, DIM);
                } else {
                    let style = self.style();
                    self.push_text(&t, style);
                }
            }
            Event::Code(t) => {
                let style = self.style().patch(CODE);
                self.push_text(&t, style);
            }
            Event::SoftBreak => {
                let style = self.style();
                self.push_text(" ", style);
            }
            Event::HardBreak => self.flush(),
            Event::Rule => {
                self.flush();
                self.blank();
                let rule = "─".repeat(self.width.min(40));
                self.push_line(Line::styled(rule, DIM));
                self.blank();
            }
            Event::Html(h) | Event::InlineHtml(h) => {
                // htmd leaves a few tags behind; show their text, not their markup.
                let t = strip_tags(&h);
                if !t.trim().is_empty() {
                    let style = self.style();
                    self.push_text(&t, style);
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => self.flush(),
            Tag::Heading { level, .. } => {
                self.flush();
                self.blank();
                let style = match level {
                    HeadingLevel::H1 => {
                        Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                    }
                    HeadingLevel::H2 => {
                        Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD)
                    }
                    _ => Style::new().add_modifier(Modifier::BOLD),
                };
                self.styles.push(style);
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.blank();
                self.in_code_block = true;
                if let CodeBlockKind::Fenced(lang) = kind
                    && !lang.is_empty()
                {
                    let indent = self.indent();
                    self.push_line(Line::styled(format!("{indent}  {lang}"), DIM));
                }
            }
            Tag::List(start) => {
                self.flush();
                if self.lists.is_empty() {
                    self.blank();
                }
                self.lists.push(ListState { next: start });
            }
            Tag::Item => {
                self.flush();
                let bullet = match self.lists.last_mut() {
                    Some(ListState { next: Some(n) }) => {
                        let b = format!("{n}. ");
                        *n += 1;
                        b
                    }
                    _ => "• ".to_owned(),
                };
                self.pending_bullet = Some(bullet);
            }
            Tag::Emphasis => self
                .styles
                .push(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.styles.push(Style::new().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self
                .styles
                .push(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.current_link = Some(self.link_urls.len());
                self.link_urls.push(dest_url.to_string());
            }
            Tag::Image { .. } => {
                self.in_image = true;
                self.push_text("[img: ", DIM);
            }
            Tag::Table(_) => {
                self.flush();
                self.blank();
            }
            Tag::TableRow | Tag::TableHead => self.table_row.clear(),
            Tag::TableCell => {
                self.in_table_cell = true;
                self.table_row.push(String::new());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                if self.lists.is_empty() {
                    self.blank();
                }
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
                self.blank();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote_depth -= 1;
                self.blank();
            }
            TagEnd::CodeBlock => {
                self.in_code_block = false;
                self.blank();
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank();
                }
            }
            TagEnd::Item => {
                self.flush();
                self.item_hang = None;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => self.current_link = None,
            TagEnd::Image => {
                self.push_text("]", DIM);
                self.in_image = false;
            }
            TagEnd::TableCell => self.in_table_cell = false,
            TagEnd::TableHead | TagEnd::TableRow => {
                let row = self
                    .table_row
                    .iter()
                    .map(|c| c.trim())
                    .collect::<Vec<_>>()
                    .join(" │ ");
                let style = if matches!(tag, TagEnd::TableHead) {
                    Style::new().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                self.push_text(&row, style);
                self.flush();
            }
            TagEnd::Table => self.blank(),
            _ => {}
        }
    }

    fn code_text(&mut self, text: &str) {
        let indent = self.indent();
        for line in text.trim_end_matches('\n').split('\n') {
            self.push_line(Line::from(vec![
                Span::raw(format!("{indent}  ")),
                Span::styled(line.replace('\t', "    "), CODE),
            ]));
        }
    }

    /// Wrap the pending inline segments into lines.
    fn flush(&mut self) {
        let segs = std::mem::take(&mut self.segs);
        let bullet = self.pending_bullet.take();
        if segs.iter().all(|s| s.text.trim().is_empty()) {
            if bullet.is_some() {
                self.pending_bullet = bullet;
            }
            return;
        }

        let indent = self.indent();
        if let Some(b) = &bullet {
            self.item_hang = Some(b.width());
        }
        let hang = " ".repeat(self.item_hang.unwrap_or(0));
        let first_prefix = match &bullet {
            Some(b) => format!("{indent}{b}"),
            None => format!("{indent}{hang}"),
        };
        let rest_prefix = format!("{indent}{hang}");

        // Split into words, keeping each word's style and link.
        let mut words: Vec<(String, Style, Option<usize>, bool)> = Vec::new(); // (word, style, link, space_before)
        let mut space = false;
        for seg in &segs {
            let mut first = true;
            for part in seg.text.split(' ') {
                if !first {
                    space = true;
                }
                first = false;
                if part.is_empty() {
                    continue;
                }
                let glue = !space && words.last().is_some();
                words.push((
                    part.to_owned(),
                    seg.style,
                    seg.link,
                    !glue && !words.is_empty(),
                ));
                space = false;
            }
        }

        let mut prefix = first_prefix;
        let mut spans: Vec<Span<'static>> = vec![Span::raw(prefix.clone())];
        let mut x = prefix.width();
        let mut line_has_word = false;
        let mut prev_link = None;
        let mut prev_style = None;

        for (mut word, style, link, space_before) in words {
            let space_w = usize::from(space_before && line_has_word);
            if line_has_word && x + space_w + word.width() > self.width {
                self.push_line(Line::from(std::mem::take(&mut spans)));
                prefix = rest_prefix.clone();
                spans.push(Span::raw(prefix.clone()));
                x = prefix.width();
                line_has_word = false;
            }
            if space_before && line_has_word {
                // Keep the underline going between words of the same link.
                let s = if prev_link == link && prev_style == Some(style) {
                    style
                } else {
                    Style::default()
                };
                spans.push(Span::styled(" ", s));
                x += 1;
            }
            if let Some(id) = link
                && !self.seen.contains(&id)
            {
                self.seen.push(id);
                let url = self.link_urls[id].clone();
                self.out.links.push(Link {
                    url,
                    line: self.out.lines.len(),
                    col: x,
                });
            }
            // Hard-break words longer than a whole line.
            while x + word.width() > self.width
                && word.width() > self.width.saturating_sub(prefix.width())
            {
                let take = split_at_width(&word, self.width.saturating_sub(x));
                let tail = word.split_off(take);
                self.add_area(link, x, word.width());
                spans.push(Span::styled(word, style));
                self.push_line(Line::from(std::mem::take(&mut spans)));
                prefix = rest_prefix.clone();
                spans.push(Span::raw(prefix.clone()));
                x = prefix.width();
                word = tail;
            }
            self.add_area(link, x, word.width());
            x += word.width();
            spans.push(Span::styled(word, style));
            prev_link = link;
            prev_style = Some(style);
            line_has_word = true;
        }
        self.push_line(Line::from(spans));
    }

    /// Record that link `link` covers `width` columns from `x` on the current line,
    /// joining it to the previous area when they're adjacent (the space between words).
    fn add_area(&mut self, link: Option<usize>, x: usize, width: usize) {
        let Some(id) = link else { return };
        let line = self.out.lines.len();
        let url = &self.link_urls[id];
        if let Some(prev) = self.out.areas.last_mut()
            && prev.line == line
            && &prev.url == url
            && prev.end + 1 >= x
        {
            prev.end = x + width;
            return;
        }
        self.out.areas.push(LinkArea {
            line,
            start: x,
            end: x + width,
            url: url.clone(),
        });
    }
}

/// Byte index at which `s` reaches `width` display columns (at least one char).
fn split_at_width(s: &str, width: usize) -> usize {
    let mut w = 0;
    for (i, c) in s.char_indices() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > width.max(1) && i > 0 {
            return i;
        }
        w += cw;
    }
    s.len()
}

fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(l: &Layout) -> Vec<&str> {
        l.text.iter().map(String::as_str).collect()
    }

    #[test]
    fn wraps_paragraphs_at_width() {
        let l = layout("one two three four five six", 20);
        assert_eq!(plain(&l), ["one two three four", "five six"]);
    }

    #[test]
    fn records_link_positions() {
        let l = layout(
            "# Title\n\nSee [the docs](https://d.example/) and [more](https://m.example/).",
            40,
        );
        assert_eq!(plain(&l), ["Title", "", "See the docs and more."]);
        assert_eq!(
            l.links,
            [
                Link {
                    url: "https://d.example/".into(),
                    line: 2,
                    col: 4
                },
                Link {
                    url: "https://m.example/".into(),
                    line: 2,
                    col: 17
                },
            ]
        );
    }

    #[test]
    fn link_areas_cover_every_wrapped_piece() {
        let l = layout("aaaa bbbb cccc [dd ee ff gg](https://x.example/) zz", 20);
        assert_eq!(plain(&l), ["aaaa bbbb cccc dd ee", "ff gg zz"]);
        assert_eq!(l.link_at(0, 15), Some("https://x.example/"));
        assert_eq!(l.link_at(0, 14), None);
        assert_eq!(l.link_at(1, 4), Some("https://x.example/"));
        assert_eq!(l.link_at(1, 5), None);
    }

    #[test]
    fn link_wrapped_onto_next_line_is_positioned_there() {
        let l = layout("aaaa bbbb cccc dddd eeee [link](https://x.example/)", 24);
        assert_eq!(plain(&l), ["aaaa bbbb cccc dddd eeee", "link"]);
        assert_eq!((l.links[0].line, l.links[0].col), (1, 0));
    }

    #[test]
    fn lists_and_code_blocks() {
        let l = layout("- first item\n- second\n\n```rust\nlet x = 1;\n```", 40);
        assert_eq!(
            plain(&l),
            ["• first item", "• second", "", "  rust", "  let x = 1;"]
        );
    }

    #[test]
    fn list_item_continuation_lines_hang_under_the_text() {
        let l = layout("- first  \n  second line\n- next", 40);
        assert_eq!(plain(&l), ["• first", "  second line", "• next"]);
    }

    #[test]
    fn breaks_words_longer_than_the_line() {
        let l = layout("abcdefghijklmnopqrstuvwxyz", 20);
        assert_eq!(plain(&l), ["abcdefghijklmnopqrst", "uvwxyz"]);
    }
}
