//! The interactive reader: `vefr [url]`.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use anyhow::Result;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout as Split, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::layout::{Layout, layout};
use crate::source::Document;
use crate::store::{self, Store};
use crate::{reader, render, source};

/// How many entries the built-in history page shows.
const HISTORY_PAGE_LIMIT: usize = 500;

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
- `B`: bookmark this page (or remove the bookmark)
- `gh`: [history](vefr:history) · `gb`: [bookmarks](vefr:bookmarks)
- `r`: toggle reader view and full page · `R`: reload · `Esc`: cancel loading
- `q`: quit
";

/// One page in the history.
struct Entry {
    doc: Document,
    full: bool,
    scroll: usize,
    title: String,
    markdown: String,
    /// A built-in page such as `vefr:history`, generated rather than fetched.
    internal: bool,
}

impl Entry {
    fn new(doc: Document, full: bool) -> Result<Self> {
        let mut entry = Entry {
            doc,
            full,
            scroll: 0,
            title: String::new(),
            markdown: String::new(),
            internal: false,
        };
        entry.render()?;
        Ok(entry)
    }

    fn internal(name: &str, title: &str, markdown: String) -> Self {
        Entry {
            doc: Document {
                html: String::new(),
                url: Some(name.to_owned()),
            },
            full: false,
            scroll: 0,
            title: title.to_owned(),
            markdown,
            internal: true,
        }
    }

    fn render(&mut self) -> Result<()> {
        let page = reader::extract(&self.doc.html, self.doc.url.as_deref(), !self.full)?;
        self.title = page.title.clone();
        self.markdown = render::to_markdown(&page);
        Ok(())
    }
}

/// A page load running on a worker thread.
struct Loading {
    /// Matches the [`LoadResult`] that belongs to this load; anything else is stale.
    id: u64,
    target: String,
    /// Replace the current page (reload) instead of adding a history entry.
    replace: bool,
    /// `#fragment` to scroll to once the page arrives.
    fragment: Option<String>,
}

struct LoadResult {
    id: u64,
    entry: Result<Entry>,
}

/// Spinner frames shown while a page loads.
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// How often to redraw while waiting for input (drives the spinner).
const TICK: Duration = Duration::from_millis(80);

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
    /// The page load in flight, if any. Replacing or clearing it cancels it.
    loading: Option<Loading>,
    next_load_id: u64,
    tx: Sender<LoadResult>,
    rx: Receiver<LoadResult>,
    tick: usize,
    /// `#fragment` to scroll to after the next layout.
    pending_anchor: Option<String>,
    /// Where page text was last drawn, for mapping mouse clicks.
    text_area: Rect,
    start_full: bool,
    quit: bool,
    /// History and bookmarks; `None` if the database couldn't be opened.
    store: Option<Store>,
}

pub fn run(target: Option<String>, full: bool) -> Result<()> {
    let mut terminal = ratatui::init();
    // Mouse capture gives wheel scrolling and clickable links. Most terminals
    // still allow text selection with Shift (Option on macOS) held down.
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    let result = App::new(target, full).run(&mut terminal);
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

impl App {
    fn new(target: Option<String>, full: bool) -> Self {
        let (tx, rx) = channel();
        let mut app = App {
            history: Vec::new(),
            pos: 0,
            scroll: 0,
            layout: Layout::default(),
            layout_width: None,
            viewport: 0,
            mode: Mode::Normal,
            status: String::new(),
            search: None,
            pending_g: false,
            loading: None,
            next_load_id: 0,
            tx,
            rx,
            tick: 0,
            pending_anchor: None,
            text_area: Rect::default(),
            start_full: full,
            quit: false,
            store: None,
        };
        match Store::open() {
            Ok(store) => app.store = Some(store),
            Err(err) => app.status = format!("History and bookmarks are off: {err:#}"),
        }
        if let Some(target) = target {
            app.start_load(target, false);
        }
        app
    }

    fn run(mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            let area = terminal.size()?;
            self.relayout(text_width(area.width));
            if let Some(fragment) = self.pending_anchor.take() {
                self.viewport = area.height.saturating_sub(2) as usize;
                self.jump_to_anchor(&fragment);
            }
            terminal.draw(|f| self.draw(f))?;

            // Wait for input, waking regularly to animate the spinner and
            // to pick up finished loads.
            if event::poll(TICK)? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => self.key(key),
                    Event::Mouse(m) => self.mouse(m),
                    _ => {}
                }
            }
            self.tick = self.tick.wrapping_add(1);
            while let Ok(result) = self.rx.try_recv() {
                self.finish_load(result);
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
        if target.starts_with("vefr:") {
            if let Some(entry) = self.internal_page(&target) {
                self.push_entry(entry);
            }
        } else {
            self.start_load(target, false);
        }
    }

    fn reload(&mut self) {
        let Some(entry) = self.current() else {
            self.status = "Nothing to reload".into();
            return;
        };
        let url = entry.doc.url.clone().unwrap_or_default();
        if entry.internal {
            if let Some(mut fresh) = self.internal_page(&url) {
                fresh.scroll = self.scroll;
                self.history[self.pos] = fresh;
                self.invalidate();
            }
        } else if !url.is_empty() {
            self.start_load(url, true);
        }
    }

    /// Build a built-in page (`vefr:history`, `vefr:bookmarks`).
    fn internal_page(&mut self, name: &str) -> Option<Entry> {
        let Some(store) = &self.store else {
            self.status = "History and bookmarks are off".into();
            return None;
        };
        let page = match name {
            "vefr:history" => store.history(HISTORY_PAGE_LIMIT).map(|items| {
                let md = store::list_page("History", &items, "No pages visited yet.");
                Entry::internal(name, "History", md)
            }),
            "vefr:bookmarks" => store.bookmarks().map(|items| {
                let md = store::list_page(
                    "Bookmarks",
                    &items,
                    "No bookmarks yet. Press `B` on a page to add one.",
                );
                Entry::internal(name, "Bookmarks", md)
            }),
            _ => {
                self.status = format!("Unknown page {name}");
                return None;
            }
        };
        page.map_err(|err| self.status = format!("Error: {err:#}"))
            .ok()
    }

    /// Show `entry` as a new page, dropping any forward history.
    fn push_entry(&mut self, entry: Entry) {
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

    fn toggle_bookmark(&mut self) {
        let Some(entry) = self.current().filter(|e| !e.internal) else {
            self.status = "Nothing to bookmark".into();
            return;
        };
        let (Some(store), Some(url)) = (&self.store, entry.doc.url.as_deref()) else {
            self.status = "History and bookmarks are off".into();
            return;
        };
        self.status = match store.toggle_bookmark(url, &entry.title) {
            Ok(true) => "Bookmarked".into(),
            Ok(false) => "Bookmark removed".into(),
            Err(err) => format!("Error: {err:#}"),
        };
    }

    fn is_bookmarked(&self) -> bool {
        let url = self
            .current()
            .filter(|e| !e.internal)
            .and_then(|e| e.doc.url.as_deref());
        match (&self.store, url) {
            (Some(store), Some(url)) => store.is_bookmarked(url).unwrap_or(false),
            _ => false,
        }
    }

    /// Fetch and extract `target` on a worker thread. Any load already in
    /// flight is superseded: its result will be ignored.
    fn start_load(&mut self, target: String, replace: bool) {
        let id = self.next_load_id;
        self.next_load_id += 1;
        let full = self.current().map_or(self.start_full, |e| e.full);
        let tx = self.tx.clone();
        let t = target.clone();
        std::thread::spawn(move || {
            let entry = source::load(&t).and_then(|doc| Entry::new(doc, full));
            // The receiver is gone only if the app has quit.
            let _ = tx.send(LoadResult { id, entry });
        });
        self.status.clear();
        let fragment = target
            .split_once('#')
            .map(|(_, f)| f.to_owned())
            .filter(|f| !f.is_empty());
        self.loading = Some(Loading {
            id,
            target,
            replace,
            fragment,
        });
    }

    fn cancel_load(&mut self) -> bool {
        match self.loading.take() {
            Some(l) => {
                self.status = format!("Cancelled {}", l.target);
                true
            }
            None => false,
        }
    }

    fn finish_load(&mut self, result: LoadResult) {
        let Some(loading) = self.loading.take_if(|l| l.id == result.id) else {
            return; // cancelled or superseded
        };
        match result.entry {
            Ok(mut entry) if loading.replace && !self.history.is_empty() => {
                entry.scroll = self.scroll;
                self.history[self.pos] = entry;
                self.status = "Reloaded".into();
                self.invalidate();
            }
            Ok(entry) => {
                if let (Some(store), Some(url)) = (&self.store, entry.doc.url.as_deref())
                    && let Err(err) = store.record_visit(url, &entry.title)
                {
                    self.status = format!("Couldn't save history: {err:#}");
                }
                let status = std::mem::take(&mut self.status);
                self.push_entry(entry);
                self.status = status;
                self.pending_anchor = loading.fragment;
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
        let Some(entry) = self.history.get_mut(self.pos).filter(|e| !e.internal) else {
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

    /// If `url` points into the current page (`#x`, or this page's URL plus `#x`),
    /// return the fragment.
    fn same_page_fragment(&self, url: &str) -> Option<String> {
        if let Some(f) = url.strip_prefix('#') {
            return Some(f.to_owned());
        }
        let (base, fragment) = url.split_once('#')?;
        let current = self.current()?.doc.url.as_deref()?;
        let current = current.split_once('#').map_or(current, |(b, _)| b);
        (base == current).then(|| fragment.to_owned())
    }

    fn jump_to_anchor(&mut self, fragment: &str) {
        let target = self
            .current()
            .and_then(|e| anchor_text(&e.doc.html, fragment));
        let line = target.and_then(|t| self.layout.text.iter().position(|l| l.contains(&t)));
        match line {
            Some(line) => {
                self.scroll = line.min(self.max_scroll());
                self.status = format!("#{fragment}");
            }
            None => self.status = format!("Anchor #{fragment} not found on this page"),
        }
    }

    fn mouse(&mut self, m: MouseEvent) {
        match m.kind {
            MouseEventKind::ScrollDown => self.scroll_by(3),
            MouseEventKind::ScrollUp => self.scroll_by(-3),
            MouseEventKind::Down(MouseButton::Left) => {
                self.mode = Mode::Normal;
                let area = self.text_area;
                if !area.contains((m.column, m.row).into()) {
                    return;
                }
                let line = self.scroll + (m.row - area.y) as usize;
                let col = (m.column - area.x) as usize;
                if let Some(url) = self.layout.link_at(line, col).map(str::to_owned) {
                    self.follow(&url);
                }
            }
            _ => {}
        }
    }

    fn follow(&mut self, url: &str) {
        if let Some(fragment) = self.same_page_fragment(url) {
            self.jump_to_anchor(&fragment);
        } else if url.starts_with("http://")
            || url.starts_with("https://")
            || url.starts_with("vefr:")
        {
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
            // Two-key `g` commands first, so `gb` isn't taken by `b`.
            KeyCode::Char('h') if was_g => self.navigate("vefr:history".into()),
            KeyCode::Char('b') if was_g => self.navigate("vefr:bookmarks".into()),
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc => {
                self.cancel_load();
            }
            KeyCode::Char('j') | KeyCode::Down => self.scroll_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll_by(-1),
            KeyCode::Char('d') if ctrl => self.scroll_by(half),
            KeyCode::Char('u') if ctrl => self.scroll_by(-half),
            KeyCode::Char('d') => self.scroll_by(half),
            KeyCode::Char('u') => self.scroll_by(-half),
            KeyCode::Char(' ') | KeyCode::PageDown => self.scroll_by(page),
            KeyCode::Char('b') | KeyCode::PageUp => self.scroll_by(-page),
            KeyCode::Char('g') if was_g => self.scroll = 0,
            KeyCode::Char('B') => self.toggle_bookmark(),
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
            KeyCode::Char('R') => self.reload(),
            KeyCode::Char('?') => {
                self.status =
                    "f links · o open · / search · H/L back/fwd · B bookmark · gh/gb history/bookmarks · q quit".into()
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
            Some(e) => {
                let star = if self.is_bookmarked() { "★ " } else { "" };
                (
                    format!("{star}{}", e.title),
                    e.doc.url.clone().unwrap_or_default(),
                )
            }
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
        self.text_area = text_area;
        let query = self.search.as_deref().unwrap_or("").to_lowercase();
        let visible: Vec<Line> = self
            .layout
            .lines
            .iter()
            .skip(self.scroll)
            .take(self.viewport)
            .map(|line| highlight(line, &query))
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
            Mode::Normal => match &self.loading {
                Some(l) => (
                    "LOADING",
                    format!(
                        "{} {}…  (Esc to cancel)",
                        SPINNER[self.tick % SPINNER.len()],
                        l.target
                    ),
                ),
                None => ("NORMAL", self.status.clone()),
            },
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

/// Text to look for in the laid-out page to find anchor `fragment`: the
/// start of the element with that `id` (or `<a name>`), or of the element
/// right after it when the anchor itself is empty.
fn anchor_text(html: &str, fragment: &str) -> Option<String> {
    let doc = dom_smoothie::dom_query::Document::from(html);
    let el = doc
        .select("[id], a[name]")
        .iter()
        .find(|el| el.attr("id").or_else(|| el.attr("name")).as_deref() == Some(fragment))?;

    let mut text = el.text().to_string();
    if text.trim().is_empty() {
        text = el.next_sibling().text().to_string();
    }
    // Collapse whitespace and keep a short prefix, so wrapping doesn't matter.
    let words = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let snippet: String = words.chars().take(30).collect();
    (!snippet.is_empty()).then_some(snippet)
}

/// Copy of `line` with case-insensitive matches of `query` (already lowercase) highlighted.
fn highlight(line: &Line<'static>, query: &str) -> Line<'static> {
    if query.is_empty() {
        return line.clone();
    }
    let mark = Style::new().bg(Color::Yellow).fg(Color::Black);
    let mut spans = Vec::new();
    for span in &line.spans {
        let text = span.content.as_ref();
        let lower = text.to_lowercase();
        // Byte offsets only line up when lowercasing kept the length.
        if lower.len() != text.len() || !lower.contains(query) {
            spans.push(span.clone());
            continue;
        }
        let mut pos = 0;
        for (start, _) in lower.match_indices(query) {
            if start > pos {
                spans.push(Span::styled(text[pos..start].to_owned(), span.style));
            }
            let end = start + query.len();
            spans.push(Span::styled(
                text[start..end].to_owned(),
                span.style.patch(mark),
            ));
            pos = end;
        }
        if pos < text.len() {
            spans.push(Span::styled(text[pos..].to_owned(), span.style));
        }
    }
    Line::from(spans).style(line.style)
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
    use super::*;

    #[test]
    fn highlight_splits_matching_spans() {
        let line = Line::from(vec![Span::raw("Rust and rust"), Span::raw(" ok")]);
        let out = highlight(&line, "rust");
        let parts: Vec<_> = out.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(parts, ["Rust", " and ", "rust", " ok"]);
        assert_eq!(out.spans[0].style.bg, Some(Color::Yellow));
        assert_eq!(out.spans[1].style.bg, None);
    }

    #[test]
    fn anchor_text_uses_element_or_next_sibling() {
        let html = r#"<h2 id="install">Installing   Vefr</h2>
            <a name="usage"></a>
            <h2>Usage and keys</h2>"#;
        assert_eq!(
            anchor_text(html, "install").as_deref(),
            Some("Installing Vefr")
        );
        assert_eq!(
            anchor_text(html, "usage").as_deref(),
            Some("Usage and keys")
        );
        assert_eq!(anchor_text(html, "missing"), None);
    }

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
