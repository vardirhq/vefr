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

use crate::ax::{self, Use};
use crate::chrome::{Action, Live};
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
- `f`: show link hints, then type a hint to follow the link · `F`: same, in a new tab
- `t`: new tab · `x`: close tab · `gt` / `gT` (or `Tab` / `Shift-Tab`): next / previous tab
- `H` / `L` (or `Backspace`): back / forward
- `o`: open a URL · `O`: edit the current URL
- `/`: search · `n` / `N`: next / previous match
- `B`: bookmark this page (or remove the bookmark)
- `gh`: [history](vefr:history) · `gb`: [bookmarks](vefr:bookmarks)
- `J`: reload the page with JavaScript (headless Chrome) on or off
- `A`: accessibility view on or off: the whole page as the browser's accessibility tree, with buttons ⟨…⟩, fields ⟦…⟧ and checkboxes ☐
- In the accessibility view, pick a control with `f` (or click it): buttons and checkboxes are clicked; fields ask for text (`Enter` fills in, `Alt-Enter` fills in and submits); drop-downs ask for an option
- `r`: toggle reader view and full page · `R`: reload · `Esc`: cancel loading
- `q`: quit
";

/// One page in the history.
struct Entry {
    doc: Document,
    full: bool,
    /// Rendered with headless Chromium, so JavaScript ran.
    js: bool,
    /// Shown from the browser's accessibility tree (`doc.ax` is set).
    ax: bool,
    scroll: usize,
    title: String,
    markdown: String,
    /// A built-in page such as `vefr:history`, generated rather than fetched.
    internal: bool,
}

impl Entry {
    fn new(doc: Document, full: bool, js: bool) -> Result<Self> {
        let mut entry = Entry {
            ax: doc.ax.is_some(),
            doc,
            full,
            js,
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
                url: Some(name.to_owned()),
                ..Document::default()
            },
            full: false,
            js: false,
            ax: false,
            scroll: 0,
            title: title.to_owned(),
            markdown,
            internal: true,
        }
    }

    fn render(&mut self) -> Result<()> {
        let page = reader::page(&self.doc, !self.full)?;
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
    /// Using a form control: the result replaces the page if the URL stayed
    /// the same, and is a new page if it navigated.
    action: bool,
}

struct LoadResult {
    id: u64,
    entry: Result<Entry>,
}

/// Spinner frames shown while a page loads.
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// How often to redraw while waiting for input (drives the spinner).
const TICK: Duration = Duration::from_millis(80);

/// The per-tab part of the reader's state. The active tab's state lives
/// directly in [`App`]; the others wait here and are swapped in on switch.
#[derive(Default)]
struct TabState {
    history: Vec<Entry>,
    pos: usize,
    scroll: usize,
    layout: Layout,
    layout_width: Option<usize>,
    search: Option<String>,
    loading: Option<Loading>,
    pending_anchor: Option<String>,
}

enum Mode {
    Normal,
    Hints {
        labels: Vec<(String, usize)>,
        typed: String,
        /// Open the chosen link in a new background tab (`F`).
        new_tab: bool,
    },
    Prompt {
        kind: PromptKind,
        input: String,
    },
}

#[derive(Clone)]
enum PromptKind {
    Open,
    Search,
    /// Filling in a form field, or choosing from a drop-down's `options`.
    Field {
        live: Live,
        node: i64,
        label: String,
        password: bool,
        options: Vec<String>,
    },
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
    /// Render with JavaScript by default (`--js`).
    start_js: bool,
    /// Start in the accessibility view (`--ax`).
    start_ax: bool,
    quit: bool,
    /// History and bookmarks; `None` if the database couldn't be opened.
    store: Option<Store>,
    /// All tabs. The slot at `active` is empty: that tab's state is in the
    /// fields above.
    tabs: Vec<TabState>,
    active: usize,
    /// Screen columns of each tab in the tab bar, and the bar's row, for clicks.
    tab_hits: Vec<(u16, u16)>,
    tab_bar_row: Option<u16>,
}

pub fn run(targets: Vec<String>, full: bool, js: bool, ax: bool) -> Result<()> {
    let mut terminal = ratatui::init();
    // Mouse capture gives wheel scrolling and clickable links. Most terminals
    // still allow text selection with Shift (Option on macOS) held down.
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    let (store, store_error) = match Store::open() {
        Ok(store) => (Some(store), None),
        Err(err) => (
            None,
            Some(format!("History and bookmarks are off: {err:#}")),
        ),
    };
    let mut app = App::new(store, full);
    app.start_js = js;
    app.start_ax = ax;
    if let Some(msg) = store_error {
        app.status = msg;
    }
    app.open_targets(targets);
    let result = app.run(&mut terminal);
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    crate::chrome::shutdown();
    result
}

impl App {
    fn new(store: Option<Store>, full: bool) -> Self {
        let (tx, rx) = channel();
        App {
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
            start_js: false,
            start_ax: false,
            quit: false,
            store,
            tabs: vec![TabState::default()],
            active: 0,
            tab_hits: Vec::new(),
            tab_bar_row: None,
        }
    }

    /// Open the first target here and the rest in background tabs.
    fn open_targets(&mut self, targets: Vec<String>) {
        let mut targets = targets.into_iter();
        if let Some(first) = targets.next() {
            self.navigate(first);
        }
        for target in targets {
            self.open_tab(Some(target), false);
        }
    }

    fn run(mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            let area = terminal.size()?;
            self.relayout(text_width(area.width));
            if let Some(fragment) = self.pending_anchor.take() {
                self.viewport = area.height.saturating_sub(self.chrome_rows()) as usize;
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
        self.start_load_js(target, replace, None);
    }

    /// Start a load; `engine` overrides `(js, ax)`: whether to render with
    /// JavaScript and whether to show the accessibility view. By default the
    /// current page's settings carry over.
    fn start_load_js(&mut self, target: String, replace: bool, engine: Option<(bool, bool)>) {
        let id = self.next_load_id;
        self.next_load_id += 1;
        let (full, current) = self
            .current()
            .filter(|e| !e.internal)
            .map_or((self.start_full, (self.start_js, self.start_ax)), |e| {
                (e.full, (e.js, e.ax))
            });
        let (js, ax) = engine.unwrap_or(current);
        let js = js || ax;
        let tx = self.tx.clone();
        let t = target.clone();
        std::thread::spawn(move || {
            let entry = source::load_with(&t, js, ax).and_then(|doc| Entry::new(doc, full, js));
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
            action: false,
        });
    }

    /// Use form control `node` of the live page on a worker thread, like a load.
    fn start_action(&mut self, live: Live, node: i64, action: Action, what: String) {
        let id = self.next_load_id;
        self.next_load_id += 1;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let entry = crate::chrome::act(&live, node, &action)
                .map_err(|e| match e.to_string() {
                    m if m.ends_with("reload it") => anyhow::anyhow!("{m} with R"),
                    _ => e,
                })
                .and_then(|doc| Entry::new(doc, false, true));
            let _ = tx.send(LoadResult { id, entry });
        });
        self.status.clear();
        self.loading = Some(Loading {
            id,
            target: what,
            replace: false,
            fragment: None,
            action: true,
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
        if self.loading.as_ref().is_none_or(|l| l.id != result.id) {
            // Maybe it belongs to a background tab: apply it there.
            let owner = self
                .tabs
                .iter()
                .position(|t| t.loading.as_ref().is_some_and(|l| l.id == result.id));
            if let Some(tab) = owner {
                let here = self.active;
                let status = std::mem::take(&mut self.status);
                self.switch_tab(tab);
                self.finish_load(result);
                let outcome = std::mem::take(&mut self.status);
                self.switch_tab(here);
                self.status = if outcome.starts_with("Error") {
                    format!("Tab {}: {outcome}", tab + 1)
                } else {
                    status
                };
            }
            return; // otherwise cancelled or superseded
        }
        let Some(loading) = self.loading.take() else {
            return;
        };
        let needs_js = result
            .entry
            .as_ref()
            .is_ok_and(|e| !e.js && crate::chrome::looks_script_rendered(&e.doc.html, &e.markdown));
        let base = |u: Option<&str>| u.map(|u| u.split('#').next().unwrap_or(u).to_owned());
        let same_page = result.entry.as_ref().is_ok_and(|e| {
            base(e.doc.url.as_deref()) == base(self.current().and_then(|c| c.doc.url.as_deref()))
        });
        match result.entry {
            Ok(mut entry) if loading.action && same_page && !self.history.is_empty() => {
                // The page reacted in place: keep the reader where it was.
                entry.scroll = self.scroll;
                self.history[self.pos] = entry;
                self.invalidate();
            }
            Ok(mut entry) if loading.replace && !self.history.is_empty() => {
                let (js, ax) = (entry.js, entry.ax);
                let same_view = self.current().is_some_and(|e| e.ax == ax);
                entry.scroll = if same_view { self.scroll } else { 0 };
                self.scroll = entry.scroll;
                self.history[self.pos] = entry;
                self.status = if ax {
                    "Accessibility view: press f to pick a control or link, A to leave"
                } else if js {
                    "Reloaded with JavaScript"
                } else {
                    "Reloaded"
                }
                .into();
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
        if needs_js && (self.status.is_empty() || self.status == "Reloaded") {
            self.status = "This page seems to be built by JavaScript: press J to render it".into();
        }
    }

    /// Reload the current page with JavaScript switched on or off (`J`).
    fn toggle_js(&mut self) {
        let Some(entry) = self.current().filter(|e| !e.internal) else {
            self.status = "Nothing to render".into();
            return;
        };
        let (Some(url), js) = (entry.doc.url.clone(), !entry.js) else {
            self.status = "Only web pages can be rendered with JavaScript".into();
            return;
        };
        self.start_load_js(url, true, Some((js, false)));
    }

    /// Reload the current page in or out of the accessibility view (`A`).
    fn toggle_ax(&mut self) {
        let Some(entry) = self.current().filter(|e| !e.internal) else {
            self.status = "Nothing to show".into();
            return;
        };
        let (Some(url), ax) = (entry.doc.url.clone(), !entry.ax) else {
            self.status = "Only web pages have an accessibility view".into();
            return;
        };
        // Leaving the view keeps JavaScript on: the page likely needs it.
        self.start_load_js(url, true, Some((true, ax)));
    }

    /// Say what a form control is; using controls comes with forms support.
    /// If `url` is a form control, use it: click it, or ask what to type or
    /// choose. Returns whether it was a control.
    fn use_control(&mut self, url: &str) -> bool {
        let Some(c) = ax::control(url) else {
            return false;
        };
        let (node, kind) = (c.id, c.kind.to_owned());
        let Some(entry) = self.current() else {
            return true;
        };
        let Some(live) = entry.doc.live.clone() else {
            self.status =
                "This page isn't open in the browser any more: press R to reload it".into();
            return true;
        };
        let tree = entry.doc.ax.as_ref();
        let label = tree
            .and_then(|t| t.label(node))
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| ax::describe(&kind).to_owned());
        let value = tree.map(|t| t.value(node)).unwrap_or_default();
        match ax::usage(&kind) {
            Use::Click => self.start_action(live, node, Action::Click, format!("Clicking {label}")),
            usage => {
                let options = match (usage, tree) {
                    (Use::Choose, Some(t)) => t.options(node),
                    _ => Vec::new(),
                };
                let kind = PromptKind::Field {
                    live,
                    node,
                    label,
                    password: kind == "password",
                    options,
                };
                self.prompt(kind, value);
            }
        }
        true
    }

    /// Enter in a field prompt: fill in the field (Alt-Enter also submits),
    /// or choose the option.
    fn submit_field(&mut self, kind: PromptKind, input: String, submit: bool) {
        let PromptKind::Field {
            live,
            node,
            label,
            options,
            ..
        } = kind
        else {
            return;
        };
        if options.is_empty() {
            let what = if submit {
                format!("Submitting {label}")
            } else {
                format!("Filling in {label}")
            };
            self.start_action(
                live,
                node,
                Action::Type {
                    text: input,
                    submit,
                },
                what,
            );
        } else {
            let what = format!("Choosing {input}");
            self.start_action(live, node, Action::Select { option: input }, what);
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
        if entry.ax {
            self.status =
                "The accessibility view always shows the whole page; press A to leave it".into();
            return;
        }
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
            MouseEventKind::Down(button @ (MouseButton::Left | MouseButton::Middle)) => {
                self.mode = Mode::Normal;
                if Some(m.row) == self.tab_bar_row {
                    let hit = self
                        .tab_hits
                        .iter()
                        .position(|&(a, b)| (a..b).contains(&m.column));
                    match (hit, button) {
                        (Some(i), MouseButton::Left) => self.switch_tab(i),
                        (Some(i), _) => self.close_tab_at(i),
                        _ => {}
                    }
                    return;
                }
                let area = self.text_area;
                if !area.contains((m.column, m.row).into()) {
                    return;
                }
                let line = self.scroll + (m.row - area.y) as usize;
                let col = (m.column - area.x) as usize;
                if let Some(url) = self.layout.link_at(line, col).map(str::to_owned) {
                    if button == MouseButton::Middle {
                        self.follow_in_new_tab(&url);
                    } else {
                        self.follow(&url);
                    }
                }
            }
            _ => {}
        }
    }

    fn follow(&mut self, url: &str) {
        if self.use_control(url) {
            return;
        }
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
            Mode::Hints {
                labels,
                typed,
                new_tab,
            } => {
                let new_tab = *new_tab;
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
                        if new_tab {
                            self.follow_in_new_tab(&url);
                        } else {
                            self.follow(&url);
                        }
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
                KeyCode::Enter if matches!(kind, PromptKind::Field { .. }) => {
                    let (kind, input) = (kind.clone(), std::mem::take(input));
                    self.mode = Mode::Normal;
                    let submit = key.modifiers.contains(KeyModifiers::ALT);
                    self.submit_field(kind, input, submit);
                }
                KeyCode::Enter => {
                    let (kind, input) = (kind.clone(), input.trim().to_owned());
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
                        PromptKind::Field { .. } => {}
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
            KeyCode::Char('t') if was_g => self.cycle_tab(1),
            KeyCode::Char('T') if was_g => self.cycle_tab(-1),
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
            KeyCode::Char('f') => self.start_hints(false),
            KeyCode::Char('F') => self.start_hints(true),
            KeyCode::Char('t') => self.open_tab(None, true),
            KeyCode::Char('x') => self.close_tab_at(self.active),
            KeyCode::Tab => self.cycle_tab(1),
            KeyCode::BackTab => self.cycle_tab(-1),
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
            KeyCode::Char('J') => self.toggle_js(),
            KeyCode::Char('A') => self.toggle_ax(),
            KeyCode::Char('R') => self.reload(),
            KeyCode::Char('?') => {
                self.status =
                    "f/F links (F: new tab) · o open · t/x/gt tabs · / search · H/L back/fwd · B bookmark · gh/gb · q quit".into()
            }
            _ => {}
        }
    }

    fn prompt(&mut self, kind: PromptKind, input: String) {
        self.mode = Mode::Prompt { kind, input };
    }

    fn start_hints(&mut self, new_tab: bool) {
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
            new_tab,
        };
    }

    // ---- tabs --------------------------------------------------------------

    /// Exchange the active tab's state (in `self`) with its slot in `tabs`.
    fn swap_active(&mut self) {
        let slot = &mut self.tabs[self.active];
        std::mem::swap(&mut self.history, &mut slot.history);
        std::mem::swap(&mut self.pos, &mut slot.pos);
        std::mem::swap(&mut self.scroll, &mut slot.scroll);
        std::mem::swap(&mut self.layout, &mut slot.layout);
        std::mem::swap(&mut self.layout_width, &mut slot.layout_width);
        std::mem::swap(&mut self.search, &mut slot.search);
        std::mem::swap(&mut self.loading, &mut slot.loading);
        std::mem::swap(&mut self.pending_anchor, &mut slot.pending_anchor);
    }

    fn switch_tab(&mut self, i: usize) {
        if i == self.active || i >= self.tabs.len() {
            return;
        }
        self.save_scroll();
        self.swap_active();
        self.active = i;
        self.swap_active();
    }

    fn cycle_tab(&mut self, step: isize) {
        let n = self.tabs.len() as isize;
        if n > 1 {
            self.switch_tab((self.active as isize + step).rem_euclid(n) as usize);
        }
    }

    /// Open a new tab after the others. With no target, it starts at the
    /// open-URL prompt (and always gets focus).
    fn open_tab(&mut self, target: Option<String>, focus: bool) {
        let here = self.active;
        self.tabs.push(TabState::default());
        self.switch_tab(self.tabs.len() - 1);
        match target {
            Some(target) => self.navigate(target),
            None => self.prompt(PromptKind::Open, String::new()),
        }
        if !focus && self.pending_load_or_page() {
            self.switch_tab(here);
        }
    }

    /// Whether the active tab has something to show or is loading it.
    fn pending_load_or_page(&self) -> bool {
        self.loading.is_some() || !self.history.is_empty()
    }

    fn follow_in_new_tab(&mut self, url: &str) {
        if self.use_control(url) {
            return;
        }
        if self.same_page_fragment(url).is_some() {
            self.follow(url);
        } else if url.starts_with("http://")
            || url.starts_with("https://")
            || url.starts_with("vefr:")
        {
            self.open_tab(Some(url.to_owned()), false);
            self.status = format!("Opened in tab {}", self.tabs.len());
        } else {
            self.status = format!("Can't open {url}");
        }
    }

    fn close_tab_at(&mut self, i: usize) {
        if self.tabs.len() == 1 {
            self.status = "This is the last tab; press q to quit".into();
            return;
        }
        if i != self.active {
            self.tabs.remove(i);
            if i < self.active {
                self.active -= 1;
            }
            return;
        }
        // Closing the active tab: drop its empty slot, bring in a neighbour,
        // and clear the slot that now holds the closed tab's state.
        self.tabs.remove(self.active);
        self.active = self.active.min(self.tabs.len() - 1);
        self.swap_active();
        self.tabs[self.active] = TabState::default();
        self.mode = Mode::Normal;
    }

    /// Short label for tab `i` in the tab bar.
    fn tab_label(&self, i: usize) -> String {
        let (history, pos, loading) = if i == self.active {
            (&self.history, self.pos, self.loading.is_some())
        } else {
            let t = &self.tabs[i];
            (&t.history, t.pos, t.loading.is_some())
        };
        let title = history
            .get(pos)
            .map(|e| e.title.trim())
            .filter(|t| !t.is_empty())
            .unwrap_or(if loading { "Loading…" } else { "New tab" });
        let mut label: String = title.chars().take(22).collect();
        if title.chars().count() > 22 {
            label.push('…');
        }
        let spin = if loading && !history.is_empty() {
            " ⋯"
        } else {
            ""
        };
        format!(" {} {label}{spin} ", i + 1)
    }

    /// Rows used by bars: title and status, plus the tab bar with 2+ tabs.
    fn chrome_rows(&self) -> u16 {
        2 + u16::from(self.tabs.len() > 1)
    }

    // ---- drawing -----------------------------------------------------------

    fn draw(&mut self, f: &mut ratatui::Frame) {
        let tab_rows = self.chrome_rows() - 2;
        let [tab_bar, top, body, bottom] = Split::vertical([
            Constraint::Length(tab_rows),
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(f.area());

        // Tab bar, only with more than one tab.
        self.tab_hits.clear();
        self.tab_bar_row = (tab_rows > 0).then_some(tab_bar.y);
        if tab_rows > 0 {
            let mut spans = Vec::new();
            let mut x = tab_bar.x;
            for i in 0..self.tabs.len() {
                let label = self.tab_label(i);
                let w = unicode_width::UnicodeWidthStr::width(label.as_str()) as u16;
                if x + w > tab_bar.right() {
                    spans.push(Span::raw(" …"));
                    break;
                }
                let style = if i == self.active {
                    Style::new()
                        .bg(Color::Cyan)
                        .fg(Color::Black)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(Color::Gray)
                };
                self.tab_hits.push((x, x + w));
                spans.push(Span::styled(label, style));
                spans.push(Span::raw("│"));
                x += w + 1;
            }
            f.render_widget(Paragraph::new(Line::from(spans)), tab_bar);
        }
        self.viewport = body.height as usize;
        self.scroll = self.scroll.min(self.max_scroll());

        // Title bar.
        let bar = Style::new().bg(Color::DarkGray).fg(Color::White);
        let (title, url) = match self.current() {
            Some(e) => {
                let star = if self.is_bookmarked() { "★ " } else { "" };
                let star = if e.ax {
                    format!("{star}[AX] ")
                } else if e.js {
                    format!("{star}[JS] ")
                } else {
                    star.to_owned()
                };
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
        if let Mode::Hints { labels, typed, .. } = &self.mode {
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
            Mode::Hints { typed, new_tab, .. } => (
                if *new_tab { "NEW TAB" } else { "FOLLOW" },
                format!("type a hint {typed}"),
            ),
            Mode::Prompt {
                kind: PromptKind::Open,
                input,
            } => ("OPEN", format!("open: {input}█")),
            Mode::Prompt {
                kind: PromptKind::Search,
                input,
            } => ("SEARCH", format!("/{input}█")),
            Mode::Prompt {
                kind:
                    PromptKind::Field {
                        label,
                        password,
                        options,
                        ..
                    },
                input,
            } => {
                let shown = if *password {
                    "•".repeat(input.chars().count())
                } else {
                    input.clone()
                };
                if options.is_empty() {
                    (
                        "FIELD",
                        format!(
                            "{label}: {shown}█   Enter: fill · Alt-Enter: fill and submit · Esc"
                        ),
                    )
                } else {
                    (
                        "CHOOSE",
                        format!("{label} ({}): {shown}█", options.join(" / ")),
                    )
                }
            }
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

    fn page(app: &mut App, title: &str) {
        let md = format!("# {title}\n\nText of {title}.\n");
        app.push_entry(Entry::internal(&format!("vefr:{title}"), title, md));
    }

    fn title(app: &App) -> &str {
        app.current().map_or("", |e| e.title.as_str())
    }

    #[test]
    fn tabs_open_switch_and_keep_their_state() {
        let mut app = App::new(None, false);
        page(&mut app, "A");
        app.scroll = 7;
        app.open_tab(None, true);
        assert!(
            matches!(app.mode, Mode::Prompt { .. }),
            "new tab starts at the URL prompt"
        );
        app.mode = Mode::Normal;
        page(&mut app, "B");
        app.open_tab(None, true);
        app.mode = Mode::Normal;
        page(&mut app, "C");
        assert_eq!((app.tabs.len(), app.active, title(&app)), (3, 2, "C"));

        app.cycle_tab(1);
        assert_eq!((app.active, title(&app), app.scroll), (0, "A", 7));
        app.cycle_tab(-1);
        assert_eq!((app.active, title(&app)), (2, "C"));
        assert_eq!(app.tab_label(0), " 1 A ");
        assert_eq!(app.chrome_rows(), 3);
    }

    #[test]
    fn closing_tabs() {
        let mut app = App::new(None, false);
        page(&mut app, "A");
        for t in ["B", "C"] {
            app.open_tab(None, true);
            app.mode = Mode::Normal;
            page(&mut app, t);
        }
        app.switch_tab(1);
        app.close_tab_at(1); // the active tab: its right-hand neighbour takes over
        assert_eq!((app.tabs.len(), app.active, title(&app)), (2, 1, "C"));
        assert_eq!(app.tab_label(0), " 1 A ");

        app.close_tab_at(0); // a background tab to the left
        assert_eq!((app.tabs.len(), app.active, title(&app)), (1, 0, "C"));
        assert_eq!(app.chrome_rows(), 2);

        app.close_tab_at(0); // the last one stays
        assert_eq!(app.tabs.len(), 1);
        assert!(app.status.contains("last tab"));
    }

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
