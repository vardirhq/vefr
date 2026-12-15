//! The interactive reader: `vefr [url]`.

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout as Split, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::layout::{Layout, layout};
use crate::source::Document;
use crate::{reader, render, source};

/// Widest the text column gets, for comfortable reading.
const MAX_WIDTH: u16 = 100;
/// Characters used for link-hint labels, easiest keys first.
const HINT_CHARS: &str = "asdfghjklqwertyuiopzxcvbnm";

const WELCOME: &str = "# Vefr

*The web, without the window.*

Press `o` to open a URL, or start with `vefr <url>`.

## Keys

- `j` / `k`, arrows: scroll · `d` / `u`: half page · `space` / `b`: full page
- `gg` / `G`: top / bottom
- `f`: show link hints, then type a hint to follow the link
- `H` / `L` (or `Backspace`): back / forward
- `o`: open a URL · `O`: edit the current URL
- `/`: search · `n` / `N`: next / previous match
- `r`: toggle reader view and full page · `R`: reload
- `q`: quit
";

/// One page in the history.
struct Entry {
    doc: Document,
    full: bool,
    scroll: usize,
    title: String,
    markdown: String,
}

impl Entry {
    fn new(doc: Document, full: bool) -> Result<Self> {
        let mut entry = Entry {
            doc,
            full,
            scroll: 0,
            title: String::new(),
            markdown: String::new(),
        };
        entry.render()?;
        Ok(entry)
    }

    fn render(&mut self) -> Result<()> {
        let page = reader::extract(&self.doc.html, self.doc.url.as_deref(), !self.full)?;
        self.title = page.title.clone();
        self.markdown = render::to_markdown(&page);
        Ok(())
    }
}

enum Mode {
    Normal,
    Hints {
        labels: Vec<(String, usize)>,
        typed: String,
    },
    Prompt {
        kind: PromptKind,
        input: String,
    },
}

#[derive(Clone, Copy)]
enum PromptKind {
    Open,
    Search,
}

struct App {
    history: Vec<Entry>,
    pos: usize,
    scroll: usize,
    layout: Layout,
    /// Width the layout was computed for; `None` forces a re-layout.
    layout_width: Option<usize>,
    viewport: usize,
    mode: Mode,
    status: String,
    search: Option<String>,
    pending_g: bool,
    /// A target to load after the next draw (so "Loading…" is visible),
    /// and whether it replaces the current page (reload) instead of adding one.
    pending_load: Option<(String, bool)>,
    start_full: bool,
    quit: bool,
}

pub fn run(target: Option<String>, full: bool) -> Result<()> {
    let mut terminal = ratatui::init();
    let result = App::new(target, full).run(&mut terminal);
    ratatui::restore();
    result
}

impl App {
    fn new(target: Option<String>, full: bool) -> Self {
        let status = match &target {
            Some(t) => format!("Loading {t}…"),
            None => String::new(),
        };
        App {
            history: Vec::new(),
            pos: 0,
            scroll: 0,
            layout: Layout::default(),
            layout_width: None,
            viewport: 0,
            mode: Mode::Normal,
            status,
            search: None,
            pending_g: false,
            pending_load: target.map(|t| (t, false)),
            start_full: full,
            quit: false,
        }
    }

    fn run(mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            let area = terminal.size()?;
            self.relayout(text_width(area.width));
            terminal.draw(|f| self.draw(f))?;

            if let Some((target, replace)) = self.pending_load.take() {
                self.load(&target, replace);
                continue;
            }
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => self.key(key),
                _ => {}
            }
        }
        Ok(())
    }

    // ---- state -------------------------------------------------------------

    fn current(&self) -> Option<&Entry> {
        self.history.get(self.pos)
    }

    fn markdown(&self) -> &str {
        self.current().map_or(WELCOME, |e| &e.markdown)
    }

    fn relayout(&mut self, width: usize) {
        if self.layout_width != Some(width) {
            self.layout = layout(self.markdown(), width);
            self.layout_width = Some(width);
        }
    }

    fn invalidate(&mut self) {
        self.layout_width = None;
    }

    fn max_scroll(&self) -> usize {
        self.layout.lines.len().saturating_sub(self.viewport.max(1))
    }

    fn scroll_by(&mut self, delta: isize) {
        self.scroll = self
            .scroll
            .saturating_add_signed(delta)
            .min(self.max_scroll());
    }

    fn save_scroll(&mut self) {
        let scroll = self.scroll;
        if let Some(e) = self.history.get_mut(self.pos) {
            e.scroll = scroll;
        }
    }

    fn navigate(&mut self, target: String) {
        self.status = format!("Loading {target}…");
        self.pending_load = Some((target, false));
    }

    fn load(&mut self, target: &str, replace: bool) {
        let full = self.current().map_or(self.start_full, |e| e.full);
        match source::load(target).and_then(|doc| Entry::new(doc, full)) {
            Ok(mut entry) if replace && !self.history.is_empty() => {
                entry.scroll = self.scroll;
                self.history[self.pos] = entry;
                self.status = "Reloaded".into();
                self.invalidate();
            }
            Ok(entry) => {
                self.save_scroll();
                if !self.history.is_empty() {
                    self.history.truncate(self.pos + 1);
                }
                self.history.push(entry);
                self.pos = self.history.len() - 1;
                self.scroll = 0;
                self.search = None;
                self.status.clear();
                self.invalidate();
            }
            Err(err) => self.status = format!("Error: {err:#}"),
        }
    }

    fn go(&mut self, back: bool) {
        let next = if back {
            self.pos.checked_sub(1)
        } else {
            Some(self.pos + 1)
        };
        match next.filter(|&p| p < self.history.len()) {
            Some(p) => {
                self.save_scroll();
                self.pos = p;
                self.scroll = self.history[p].scroll;
                self.status.clear();
                self.invalidate();
            }
            None => {
                self.status = if back {
                    "No previous page"
                } else {
                    "No next page"
                }
                .into()
            }
        }
    }

    fn toggle_full(&mut self) {
        let Some(entry) = self.history.get_mut(self.pos) else {
            return;
        };
        entry.full = !entry.full;
        match entry.render() {
            Ok(()) => {
                self.status = if entry.full {
                    "Full page"
                } else {
                    "Reader view"
                }
                .into();
                self.scroll = 0;
                self.invalidate();
            }
            Err(err) => self.status = format!("Error: {err:#}"),
        }
    }

    fn follow(&mut self, url: &str) {
        if url.starts_with('#') {
            self.status = "Same-page anchors aren't supported yet".into();
        } else if url.starts_with("http://") || url.starts_with("https://") {
            self.navigate(url.to_owned());
        } else {
            self.status = format!("Can't open {url}");
        }
    }

    fn find(&mut self, forward: bool, from_current: bool) {
        let Some(query) = self.search.clone().filter(|q| !q.is_empty()) else {
            return;
        };
        let q = query.to_lowercase();
        let hits: Vec<usize> = (0..self.layout.text.len())
            .filter(|&i| self.layout.text[i].to_lowercase().contains(&q))
            .collect();
        if hits.is_empty() {
            self.status = format!("Not found: {query}");
            return;
        }
        let here = self.scroll;
        let hit = if forward {
            let start = if from_current { here } else { here + 1 };
            hits.iter()
                .copied()
                .find(|&i| i >= start)
                .unwrap_or(hits[0])
        } else {
            hits.iter()
                .copied()
                .rev()
                .find(|&i| i < here)
                .unwrap_or(*hits.last().unwrap())
        };
        self.scroll = hit.min(self.max_scroll());
        let n = hits.iter().position(|&i| i == hit).unwrap() + 1;
        self.status = format!("/{query}  [{n}/{}]", hits.len());
    }

    // ---- input -------------------------------------------------------------

    fn key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match &mut self.mode {
            Mode::Normal => self.key_normal(key),
            Mode::Hints { labels, typed } => {
                let KeyCode::Char(c) = key.code else {
                    self.mode = Mode::Normal;
                    return;
                };
                typed.push(c);
                let matching: Vec<_> = labels
                    .iter()
                    .filter(|(l, _)| l.starts_with(typed.as_str()))
                    .collect();
                match matching.as_slice() {
                    [] => self.mode = Mode::Normal,
                    [(label, idx)] if label == typed => {
                        let url = self.layout.links[*idx].url.clone();
                        self.mode = Mode::Normal;
                        self.follow(&url);
                    }
                    _ => {}
                }
            }
            Mode::Prompt { kind, input } => match key.code {
                KeyCode::Esc => self.mode = Mode::Normal,
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(c) => input.push(c),
                KeyCode::Enter => {
                    let (kind, input) = (*kind, input.trim().to_owned());
                    self.mode = Mode::Normal;
                    if input.is_empty() {
                        return;
                    }
                    match kind {
                        PromptKind::Open => self.navigate(input),
                        PromptKind::Search => {
                            self.search = Some(input);
                            self.find(true, true);
                        }
                    }
                }
                _ => {}
            },
        }
    }

    fn key_normal(&mut self, key: KeyEvent) {
        let half = (self.viewport / 2).max(1) as isize;
        let page = self.viewport.saturating_sub(2).max(1) as isize;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let was_g = std::mem::take(&mut self.pending_g);
        self.status.clear();

        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('j') | KeyCode::Down => self.scroll_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_by(-1),
            KeyCode::Char('d') if ctrl => self.scroll_by(half),
            KeyCode::Char('u') if ctrl => self.scroll_by(-half),
            KeyCode::Char('d') => self.scroll_by(half),
            KeyCode::Char('u') => self.scroll_by(-half),
            KeyCode::Char(' ') | KeyCode::PageDown => self.scroll_by(page),
            KeyCode::Char('b') | KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::Char('g') if was_g => self.scroll = 0,
            KeyCode::Char('g') => self.pending_g = true,
            KeyCode::Home => self.scroll = 0,
            KeyCode::Char('G') | KeyCode::End => self.scroll = self.max_scroll(),
            KeyCode::Char('f') => self.start_hints(),
            KeyCode::Char('H') | KeyCode::Backspace | KeyCode::Left => self.go(true),
            KeyCode::Char('L') | KeyCode::Right => self.go(false),
            KeyCode::Char('o') => self.prompt(PromptKind::Open, String::new()),
            KeyCode::Char('O') => {
                let url = self
                    .current()
                    .and_then(|e| e.doc.url.clone())
                    .unwrap_or_default();
                self.prompt(PromptKind::Open, url);
            }
            KeyCode::Char('/') => self.prompt(PromptKind::Search, String::new()),
            KeyCode::Char('n') => self.find(true, false),
            KeyCode::Char('N') => self.find(false, false),
            KeyCode::Char('r') => self.toggle_full(),
            KeyCode::Char('R') => match self.current().and_then(|e| e.doc.url.clone()) {
                Some(url) => {
                    self.status = format!("Reloading {url}…");
                    self.pending_load = Some((url, true));
                }
                None => self.status = "Nothing to reload".into(),
            },
            KeyCode::Char('?') => {
                self.status =
                    "f links · o open · / search · H/L back/fwd · r reader/full · q quit".into()
            }
            _ => {}
        }
    }

    fn prompt(&mut self, kind: PromptKind, input: String) {
        self.mode = Mode::Prompt { kind, input };
    }

    fn start_hints(&mut self) {
        let visible: Vec<usize> = (0..self.layout.links.len())
            .filter(|&i| {
                let line = self.layout.links[i].line;
                line >= self.scroll && line < self.scroll + self.viewport
            })
            .collect();
        if visible.is_empty() {
            self.status = "No links on screen".into();
            return;
        }
        let labels = hint_labels(visible.len())
            .into_iter()
            .zip(visible)
            .collect();
        self.mode = Mode::Hints {
            labels,
            typed: String::new(),
        };
    }

    // ---- drawing -----------------------------------------------------------

    fn draw(&mut self, f: &mut ratatui::Frame) {
        let [top, body, bottom] = Split::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(f.area());
        self.viewport = body.height as usize;
        self.scroll = self.scroll.min(self.max_scroll());

        // Title bar.
        let bar = Style::new().bg(Color::DarkGray).fg(Color::White);
        let (title, url) = match self.current() {
            Some(e) => (e.title.clone(), e.doc.url.clone().unwrap_or_default()),
            None => ("Vefr".into(), String::new()),
        };
        let title_line = Line::from(vec![
            Span::styled(" ◆ ", bar.fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(title, bar.add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {url}"), bar.fg(Color::Gray)),
        ]);
        f.render_widget(Paragraph::new(title_line).style(bar), top);

        // Page text, centred.
        let width = (text_width(body.width) as u16).min(body.width);
        let text_area = Rect {
            x: body.x + (body.width - width) / 2,
            width,
            ..body
        };
        let visible: Vec<Line> = self
            .layout
            .lines
            .iter()
            .skip(self.scroll)
            .take(self.viewport)
            .cloned()
            .collect();
        f.render_widget(Paragraph::new(visible), text_area);

        // Hint labels drawn over their links.
        if let Mode::Hints { labels, typed } = &self.mode {
            let style = Style::new()
                .bg(Color::Yellow)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD);
            for (label, idx) in labels.iter().filter(|(l, _)| l.starts_with(typed.as_str())) {
                let link = &self.layout.links[*idx];
                let x = text_area.x + link.col as u16;
                let y = text_area.y + (link.line - self.scroll) as u16;
                let w = (label.len() as u16).min(text_area.right().saturating_sub(x));
                if w > 0 {
                    f.render_widget(
                        Paragraph::new(label.as_str()).style(style),
                        Rect::new(x, y, w, 1),
                    );
                }
            }
        }

        // Status bar.
        let (mode, msg) = match &self.mode {
            Mode::Normal => ("NORMAL", self.status.clone()),
            Mode::Hints { typed, .. } => ("FOLLOW", format!("type a hint {typed}")),
            Mode::Prompt {
                kind: PromptKind::Open,
                input,
            } => ("OPEN", format!("open: {input}█")),
            Mode::Prompt {
                kind: PromptKind::Search,
                input,
            } => ("SEARCH", format!("/{input}█")),
        };
        let total = self.layout.lines.len();
        let pct = if self.max_scroll() == 0 {
            100
        } else {
            self.scroll * 100 / self.max_scroll()
        };
        let pos = format!(" {}/{} {pct:>3}% ", (self.scroll + 1).min(total), total);
        let [left, right] =
            Split::horizontal([Constraint::Fill(1), Constraint::Length(pos.len() as u16)])
                .areas(bottom);
        let status = Line::from(vec![
            Span::styled(
                format!(" {mode} "),
                Style::new()
                    .bg(Color::Cyan)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::raw(if msg.is_empty() {
                "? for keys".to_owned()
            } else {
                msg
            }),
        ]);
        f.render_widget(Paragraph::new(status).style(bar), left);
        f.render_widget(Paragraph::new(pos).style(bar), right);
    }
}

fn text_width(cols: u16) -> usize {
    cols.saturating_sub(4).clamp(20, MAX_WIDTH) as usize
}

/// Labels for `n` hints, all the same length so none is a prefix of another.
pub fn hint_labels(n: usize) -> Vec<String> {
    let chars: Vec<char> = HINT_CHARS.chars().collect();
    let mut len = 1;
    while chars.len().pow(len as u32) < n {
        len += 1;
    }
    (0..n)
        .map(|mut i| {
            let mut label = vec![' '; len];
            for slot in label.iter_mut().rev() {
                *slot = chars[i % chars.len()];
                i /= chars.len();
            }
            label.into_iter().collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::hint_labels;

    #[test]
    fn hint_labels_are_unique_and_prefix_free() {
        assert_eq!(hint_labels(3), ["a", "s", "d"]);
        let many = hint_labels(100);
        assert_eq!(many.len(), 100);
        assert!(many.iter().all(|l| l.len() == 2));
        let mut sorted = many.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 100);
    }
}
