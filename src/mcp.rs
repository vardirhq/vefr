//! `vefr mcp`: a Model Context Protocol server on stdin/stdout.
//!
//! It gives an AI agent a small browser: `open` a URL, `follow` a numbered
//! link, go `back`, `find` text on the page, and read `more` of a long page.
//! Pages are sent as Markdown with links rewritten as `[text][n]` and their
//! URLs listed once at the end, so they cost few tokens and links can be
//! followed by number.
//!
//! Messages are newline-delimited JSON-RPC 2.0, as the MCP stdio transport
//! specifies. Nothing else is written to stdout.

use std::io::{BufRead, Write};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::ax::{self, Use};
use crate::chrome::{Action, Live};
use crate::links::{self, LinkRef};
use crate::source::Document;
use crate::{reader, render, source};

/// Most characters of page text returned per call; `more` continues.
const CHUNK: usize = 20_000;
/// Pages longer than this open as an outline plus the opening text.
const OUTLINE_THRESHOLD: usize = 8_000;
/// Size of the opening text shown with an outline.
const INTRO: usize = 2_500;
/// Most headings listed in an outline.
const MAX_OUTLINE: usize = 100;
/// Most matching lines `find` returns.
const MAX_FIND_RESULTS: usize = 30;
const PROTOCOL_VERSION: &str = "2025-06-18";

const INSTRUCTIONS: &str = "Vefr is a text web browser. `open` a URL to read it as Markdown. \
Links appear as [text][n]; pass n to `follow`. Long pages open as an outline of numbered \
sections plus the opening text: read a section with `section`, search with `find`, or read on \
with `more`. Pass urls=false to leave out the list of link URLs (following by number still \
works). `back` returns to the previous page. \
Reader mode (default) keeps the main article; use mode \"full\" for front pages, listings \
and navigation, or mode \"ax\" to see the page as the browser's accessibility tree, with \
buttons, fields and other form controls, which you can use with `click`, `type` and \
`select`. JavaScript is not run unless you pass js=true or \
mode \"ax\" (both need Chrome or Chromium).";

/// Loads a URL; the flags ask for JavaScript rendering and the accessibility tree.
type Loader = fn(&str, bool, bool) -> Result<Document>;
/// Uses a control of a live page: see [`crate::chrome::act`].
type Actor = fn(&Live, i64, &Action) -> Result<Document>;

/// One page in the agent's history.
struct View {
    url: String,
    title: String,
    /// Full page text with numbered links.
    text: String,
    links: Vec<LinkRef>,
    /// Byte offset of the next unread part of `text`.
    offset: usize,
    sections: Vec<Section>,
    /// List link URLs after each part (`urls` argument).
    urls: bool,
    /// Rendered with JavaScript; `follow` keeps this unless told otherwise.
    js: bool,
    /// The accessibility view (`mode: "ax"`); `follow` keeps this too.
    ax: bool,
    /// Looks like an app shell that needs JavaScript (shown as a note).
    needs_js: bool,
    /// Still open in the browser, so its controls can be used.
    live: Option<Live>,
    /// The options of drop-downs, by link number, for the link list.
    options: std::collections::HashMap<usize, Vec<String>>,
}

/// A heading and the text up to the next heading of the same or higher level.
struct Section {
    level: usize,
    title: String,
    start: usize,
    end: usize,
}

pub struct Server {
    loader: Loader,
    actor: Actor,
    history: Vec<View>,
}

pub fn serve() -> Result<()> {
    let mut server = Server::new(load_web);
    let stdin = std::io::stdin().lock();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.handle(&msg),
            Err(err) => Some(error(Value::Null, -32700, &format!("parse error: {err}"))),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut stdout, &response)?;
            writeln!(stdout)?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// Agents may only browse the web: no local files, no stdin.
fn load_web(target: &str, js: bool, ax: bool) -> Result<Document> {
    let target = target.trim();
    if target.starts_with("http://") || target.starts_with("https://") {
        return source::load_with(target, js, ax);
    }
    if target.contains("://") || target.starts_with(['.', '/', '~']) || target.contains(' ') {
        bail!("only http and https URLs can be opened");
    }
    source::load_with(&format!("https://{target}"), js, ax)
}

impl Server {
    pub fn new(loader: Loader) -> Self {
        Server {
            loader,
            actor: crate::chrome::act,
            history: Vec::new(),
        }
    }

    /// Handle one JSON-RPC message; `None` for notifications.
    pub fn handle(&mut self, msg: &Value) -> Option<Value> {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let Some(id) = msg.get("id").cloned() else {
            return None; // notifications such as notifications/initialized
        };
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let version = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(PROTOCOL_VERSION);
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "vefr", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tools() }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                match self.call(name, &args) {
                    Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
                    Err(err) => json!({
                        "content": [{ "type": "text", "text": format!("Error: {err:#}") }],
                        "isError": true,
                    }),
                }
            }
            _ => return Some(error(id, -32601, &format!("method not found: {method}"))),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    fn call(&mut self, name: &str, args: &Value) -> Result<String> {
        match name {
            "open" => {
                let Some(url) = args.get("url").and_then(Value::as_str) else {
                    bail!("`url` is required");
                };
                self.open(url, Options::new(args, false, false, true))
            }
            "follow" => {
                let Some(n) = args.get("link").and_then(Value::as_u64) else {
                    bail!("`link` (a number from the page) is required");
                };
                let view = self.current()?;
                let Some(link) = view.links.iter().find(|l| l.id as u64 == n) else {
                    bail!("no link [{n}] on this page ({} links)", view.links.len());
                };
                if let Some(c) = crate::ax::control(&link.url) {
                    let what = ax::describe(c.kind);
                    let tool = match ax::usage(c.kind) {
                        Use::Click => "click",
                        Use::Type => "type",
                        Use::Choose => "select",
                    };
                    bail!("[{n}] is a {what}, not a link; use `{tool}`");
                }
                let url = link.url.clone();
                let opts = Options::new(args, view.js, view.ax, view.urls);
                self.open(&url, opts)
            }
            "back" => {
                if self.history.len() < 2 {
                    bail!("no previous page");
                }
                self.history.pop();
                Ok(first_view(self.history.last_mut().unwrap()))
            }
            "more" => {
                let view = self.history.last_mut().ok_or_else(no_page)?;
                if view.offset >= view.text.len() {
                    bail!("already at the end of the page");
                }
                let (start, stop) = (view.offset, view.text.len());
                Ok(render_part(view, start, stop, None))
            }
            "section" => {
                let Some(n) = args.get("number").and_then(Value::as_u64) else {
                    bail!("`number` (from the outline) is required");
                };
                let view = self.history.last_mut().ok_or_else(no_page)?;
                let Some(sec) = view.sections.get((n as usize).wrapping_sub(1)) else {
                    bail!("no section {n} (the page has {})", view.sections.len());
                };
                let (start, stop) = (sec.start, sec.end);
                let label = format!("Section {n}: {}", sec.title);
                Ok(render_part(view, start, stop, Some(label)))
            }
            "click" => {
                let (live, node, _) = self.control(args, None)?;
                self.act(&live, node, &Action::Click)
            }
            "type" => {
                let (live, node, _) = self.control(args, Some("type"))?;
                let Some(text) = args.get("text").and_then(Value::as_str) else {
                    bail!("`text` is required (use \"\" to clear the field)");
                };
                let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(false);
                let action = Action::Type {
                    text: text.to_owned(),
                    submit,
                };
                self.act(&live, node, &action)
            }
            "select" => {
                let (live, node, _) = self.control(args, Some("select"))?;
                let Some(option) = args.get("option").and_then(Value::as_str) else {
                    bail!("`option` (the text of an option) is required");
                };
                let action = Action::Select {
                    option: option.to_owned(),
                };
                self.act(&live, node, &action)
            }
            "find" => {
                let Some(query) = args.get("text").and_then(Value::as_str) else {
                    bail!("`text` is required");
                };
                Ok(find(self.current()?, query))
            }
            _ => bail!("unknown tool `{name}`"),
        }
    }

    fn current(&self) -> Result<&View> {
        self.history.last().ok_or_else(no_page)
    }

    /// The control `[n]` from `args.control` on the current page, checked
    /// against what `tool` can do with it.
    fn control(&self, args: &Value, tool: Option<&str>) -> Result<(Live, i64, Use)> {
        let Some(n) = args.get("control").and_then(Value::as_u64) else {
            bail!("`control` (a number from the page) is required");
        };
        let view = self.current()?;
        let Some(link) = view.links.iter().find(|l| l.id as u64 == n) else {
            bail!("no [{n}] on this page");
        };
        let Some(c) = ax::control(&link.url) else {
            bail!("[{n}] is a link, not a form control; use `follow`");
        };
        let what = ax::describe(c.kind);
        let usage = ax::usage(c.kind);
        match (tool, usage) {
            (Some("type"), Use::Click) => bail!("[{n}] is a {what}; use `click`"),
            (Some("select"), Use::Click) => bail!("[{n}] is a {what}; use `click`"),
            (Some("select"), Use::Type) => bail!("[{n}] is a {what}; use `type`"),
            _ => {}
        }
        let Some(live) = view.live.clone() else {
            bail!("this page isn't open in the browser any more; open it again with mode \"ax\"");
        };
        Ok((live, c.id, usage))
    }

    /// Use a control, then show the page as it is afterwards: in place of the
    /// current page if the URL stayed the same, as a new page if it changed.
    fn act(&mut self, live: &Live, node: i64, action: &Action) -> Result<String> {
        let doc = (self.actor)(live, node, action)?;
        let current = self.current()?;
        let (old_url, urls) = (current.url.clone(), current.urls);
        let opts = Options {
            full: false,
            ax: true,
            urls,
            js: true,
        };
        let view = self.view(doc, &old_url, opts)?;
        let same = |u: &str| u.split('#').next().unwrap_or(u).to_owned();
        if same(&view.url) == same(&old_url) {
            self.history.pop();
        }
        self.history.push(view);
        Ok(first_view(self.history.last_mut().unwrap()))
    }

    fn open(&mut self, url: &str, opts: Options) -> Result<String> {
        if !url.starts_with("http") && url.starts_with(['#', '/', '.']) {
            bail!("`{url}` is relative; use `follow` with the link number");
        }
        let doc = (self.loader)(url, opts.js, opts.ax)?;
        let view = self.view(doc, url, opts)?;
        self.history.push(view);
        Ok(first_view(self.history.last_mut().unwrap()))
    }

    fn view(&self, doc: Document, url: &str, opts: Options) -> Result<View> {
        let page = reader::page(&doc, !opts.full)?;
        let body = render::body(&page);
        let needs_js =
            !opts.js && !opts.ax && crate::chrome::looks_script_rendered(&doc.html, body);
        let (body, links) = links::number(body);

        let mut text = String::new();
        if let Some(byline) = page.byline.as_deref().filter(|b| !b.trim().is_empty()) {
            text.push_str(&format!("By {}\n\n", byline.trim()));
        }
        text.push_str(body.trim());
        text.push('\n');

        let sections = sections(&text);
        let mut options = std::collections::HashMap::new();
        if let Some(tree) = &doc.ax {
            for l in &links {
                if let Some(c) = ax::control(&l.url).filter(|c| ax::usage(c.kind) == Use::Choose) {
                    let list = tree.options(c.id);
                    if !list.is_empty() {
                        options.insert(l.id, list);
                    }
                }
            }
        }
        Ok(View {
            url: doc.url.unwrap_or_else(|| url.to_owned()),
            title: page.title,
            text,
            links,
            offset: 0,
            sections,
            urls: opts.urls,
            js: opts.js || opts.ax,
            ax: opts.ax,
            needs_js,
            live: doc.live,
            options,
        })
    }
}

/// Per-call options for `open` and `follow`.
struct Options {
    full: bool,
    ax: bool,
    urls: bool,
    js: bool,
}

impl Options {
    /// Read options from tool arguments; without `js`, `mode` or `urls`, the
    /// defaults apply (the current page's settings, for `follow`).
    fn new(args: &Value, default_js: bool, default_ax: bool, default_urls: bool) -> Self {
        let mode = args.get("mode").and_then(Value::as_str);
        Options {
            full: mode == Some("full"),
            ax: mode.map_or(default_ax, |m| m == "ax"),
            urls: args
                .get("urls")
                .and_then(Value::as_bool)
                .unwrap_or(default_urls),
            js: args
                .get("js")
                .and_then(Value::as_bool)
                .unwrap_or(default_js),
        }
    }
}

fn no_page() -> anyhow::Error {
    anyhow::anyhow!("no page open; call `open` first")
}

/// What `open`, `follow` and `back` show: the whole page if it's short,
/// otherwise an outline of its sections and the opening text.
fn first_view(view: &mut View) -> String {
    let len = view.text.len();
    // What reading the whole page would cost, link list included.
    let cost = len + links_block(view, &view.text).len();
    if cost <= OUTLINE_THRESHOLD || view.sections.len() < 2 {
        return render_part(view, 0, len, None);
    }

    let mut outline = String::from("\nOutline (read one with `section`):\n");
    for (i, sec) in view.sections.iter().enumerate().take(MAX_OUTLINE) {
        let indent = "  ".repeat(sec.level.saturating_sub(1));
        let size = sec.end - sec.start;
        outline.push_str(&format!(
            "{indent}{}. {} ({})\n",
            i + 1,
            sec.title,
            human_size(size)
        ));
    }
    if view.sections.len() > MAX_OUTLINE {
        outline.push_str(&format!(
            "(and {} more sections)\n",
            view.sections.len() - MAX_OUTLINE
        ));
    }

    let (intro_end, intro_links) = fit(view, 0, len, INTRO);
    let mut out = header(view);
    out.push_str(&format!(
        "Long page ({}): showing the outline and the opening.\n",
        human_size(cost)
    ));
    out.push_str(&outline);
    out.push_str("\nOpening:\n\n");
    let intro = &view.text[..intro_end];
    out.push_str(intro.trim_end());
    out.push('\n');
    out.push_str(&intro_links);
    out.push_str("\n(Call `section` with a number, `find` to search, or `more` to read on.)\n");
    view.offset = intro_end;
    out
}

/// Text from `start`, at most up to `stop`, sized so that the text and its
/// link list together stay within `CHUNK`. Moves the read position.
fn render_part(view: &mut View, start: usize, stop: usize, label: Option<String>) -> String {
    let (end, links) = fit(view, start, stop, CHUNK);
    view.offset = end;

    let mut out = header(view);
    match &label {
        Some(label) => out.push_str(&format!("{label}\n")),
        None if start > 0 || end < view.text.len() => out.push_str(&format!(
            "Part: characters {}–{} of {}\n",
            start + 1,
            end,
            view.text.len()
        )),
        None => {}
    }
    out.push('\n');
    out.push_str(view.text[start..end].trim_end());
    out.push('\n');
    out.push_str(&links);
    if end < stop {
        let what = if label.is_some() {
            "this section"
        } else {
            "the page"
        };
        out.push_str(&format!(
            "\n({} more characters in {what}: call `more` to continue, or `find` to search.)\n",
            stop - end
        ));
    } else if end < view.text.len() {
        out.push_str("\n(End of section. `more` continues with the rest of the page.)\n");
    }
    out
}

/// Where to end text starting at `start` (and at most `stop`) so that the text
/// plus its link list fits in `budget`; returns the end and the link list.
/// Shrinks the text, never below a twentieth of the budget, so reading
/// always moves forward.
fn fit(view: &View, start: usize, stop: usize, budget: usize) -> (usize, String) {
    let mut max = budget;
    loop {
        let end = chunk_end(&view.text, start, stop, max);
        let links = links_block(view, &view.text[start..end]);
        let total = end - start + links.len();
        if total <= budget || max <= budget / 20 {
            return (end, links);
        }
        max = max.saturating_sub(total - budget).max(budget / 20);
    }
}

fn header(view: &View) -> String {
    let mut out = format!("# {}\nURL: {}\n", view.title.trim(), view.url);
    if !view.urls {
        out.push_str("Link URLs hidden (urls=false); `follow` works by number.\n");
    }
    if view.ax {
        out.push_str(
            "Accessibility view: buttons ⟨…⟩, fields ⟦…⟧, checkboxes ☑/☐ and radio buttons ◉/○ are numbered like links. Use them with `click`, `type` and `select`.\n",
        );
    } else if view.js {
        out.push_str("Rendered with JavaScript.\n");
    }
    if view.needs_js {
        out.push_str(
            "Note: this page looks like it's built by JavaScript and may be empty here. Open it again with js=true.\n",
        );
    }
    out
}

/// `[n]: url` for each link referenced in `text`, unless URLs are hidden.
fn links_block(view: &View, text: &str) -> String {
    if !view.urls {
        return String::new();
    }
    let mut out = String::new();
    for l in view
        .links
        .iter()
        .filter(|l| text.contains(&format!("][{}]", l.id)))
    {
        if out.is_empty() {
            out.push_str("\nLinks:\n");
        }
        match crate::ax::control(&l.url) {
            Some(c) => {
                let what = ax::describe(c.kind);
                match view.options.get(&l.id) {
                    Some(list) => {
                        const MAX: usize = 30;
                        let mut shown = list
                            .iter()
                            .take(MAX)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(" | ");
                        if list.len() > MAX {
                            shown.push_str(&format!(" | … {} more", list.len() - MAX));
                        }
                        out.push_str(&format!("[{}]: ({what}; options: {shown})\n", l.id));
                    }
                    None => out.push_str(&format!("[{}]: ({what})\n", l.id)),
                }
            }
            None => out.push_str(&format!("[{}]: {}\n", l.id, l.url)),
        }
    }
    out
}

/// Markdown headings outside code blocks, each spanning to the next heading of
/// the same or higher level.
fn sections(text: &str) -> Vec<Section> {
    let mut found: Vec<Section> = Vec::new();
    let mut in_code = false;
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code = !in_code;
        } else if !in_code {
            let level = trimmed.chars().take_while(|&c| c == '#').count();
            if (1..=6).contains(&level) && trimmed[level..].starts_with(' ') {
                found.push(Section {
                    level,
                    title: plain_heading(trimmed[level..].trim()),
                    start: pos,
                    end: text.len(),
                });
            }
        }
        pos += line.len();
    }
    for i in 0..found.len() {
        if let Some(next) = found[i + 1..].iter().find(|s| s.level <= found[i].level) {
            found[i].end = next.start;
        }
    }
    found
}

/// Text without link syntax: `[Install][3] now` → `Install now`.
fn plain_heading(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("][") {
        let after = &rest[i + 2..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') {
            out.push_str(&rest[..i]);
            rest = &after[digits + 1..];
        } else {
            out.push_str(&rest[..i + 2]);
            rest = after;
        }
    }
    out.push_str(rest);
    out.replace(['[', '\\'], "")
}

fn human_size(bytes: usize) -> String {
    if bytes < 1000 {
        format!("{bytes} chars")
    } else {
        format!("{:.1}k chars", bytes as f64 / 1000.0)
    }
}

/// End of a part starting at `start`: at most `max` bytes and at most `stop`,
/// ending at a line break when there's one in the second half.
fn chunk_end(text: &str, start: usize, stop: usize, max: usize) -> usize {
    if stop - start <= max {
        return stop;
    }
    let mut end = start + max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    match text[start..end].rfind('\n') {
        Some(nl) if nl > max / 2 => start + nl + 1,
        _ => end,
    }
}

/// Lines of the page containing `query` (case-insensitive, in the Markdown or
/// in the text without link syntax), with one line of context on each side.
fn find(view: &View, query: &str) -> String {
    let q = query.to_lowercase();
    let lines: Vec<&str> = view.text.lines().collect();
    let hits: Vec<usize> = (0..lines.len())
        .filter(|&i| {
            // Match the text as shown, too: "fn wrap" in `fn [wrap][37](self)`.
            let line = lines[i].to_lowercase();
            line.contains(&q) || plain_heading(&line).contains(&q)
        })
        .collect();
    if hits.is_empty() {
        return format!("No matches for \"{query}\" on {}", view.url);
    }

    let noun = if hits.len() == 1 { "match" } else { "matches" };
    let mut out = format!("{} {noun} for \"{query}\" on {}\n", hits.len(), view.url);
    let mut shown = String::new();
    let mut last_printed: Option<usize> = None;
    for &i in hits.iter().take(MAX_FIND_RESULTS) {
        let from = i.saturating_sub(1);
        let to = (i + 1).min(lines.len() - 1);
        if last_printed.is_none_or(|l| from > l + 1) {
            shown.push_str("\n---\n");
        }
        for (j, line) in lines.iter().enumerate().take(to + 1).skip(from) {
            if last_printed.is_some_and(|l| j <= l) || line.trim().is_empty() {
                continue;
            }
            shown.push_str(line);
            shown.push('\n');
            last_printed = Some(j);
        }
    }
    out.push_str(&shown);
    if hits.len() > MAX_FIND_RESULTS {
        out.push_str(&format!("\n(showing the first {MAX_FIND_RESULTS})\n"));
    }
    out.push_str(&links_block(view, &shown));
    out
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tools() -> Value {
    let mode = json!({
        "type": "string",
        "enum": ["reader", "full", "ax"],
        "description": "\"reader\" (default) extracts the main article; \"full\" converts the whole page (front pages, listings, navigation); \"ax\" renders the whole page from the browser's accessibility tree with JavaScript, showing buttons, fields and other form controls (slower). `follow` stays in \"ax\" mode unless given another mode.",
    });
    let urls = json!({
        "type": "boolean",
        "description": "List link URLs after the text (default true). false saves tokens on link-heavy pages; `follow` still works by number.",
    });
    let js = json!({
        "type": "boolean",
        "description": "Render with headless Chrome so JavaScript runs (slower). Use when a page comes back empty or says it needs JavaScript. `follow` keeps the current page's setting by default.",
    });
    json!([
        {
            "name": "open",
            "description": "Open a web page and return it as Markdown. Links are shown as [text][n] with their URLs listed after the text; use `follow` with n to open one. Pages over 8k characters open as an outline of numbered sections plus the opening text (see `section`, `find`, `more`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "http(s) URL or bare host such as example.com" },
                    "mode": mode,
                    "urls": urls,
                    "js": js,
                },
                "required": ["url"],
            },
        },
        {
            "name": "follow",
            "description": "Open link [n] from the current page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "link": { "type": "integer", "description": "The link number n from [text][n]" },
                    "mode": mode,
                    "urls": urls,
                    "js": js,
                },
                "required": ["link"],
            },
        },
        {
            "name": "more",
            "description": "Return the next part of the current page.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "section",
            "description": "Read section n from the current page's outline.",
            "inputSchema": {
                "type": "object",
                "properties": { "number": { "type": "integer", "description": "Section number from the outline" } },
                "required": ["number"],
            },
        },
        {
            "name": "find",
            "description": "Search the whole current page (all parts) for text, case-insensitive. Returns matching lines with a line of context and their links.",
            "inputSchema": {
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"],
            },
        },
        {
            "name": "click",
            "description": "Click form control [n] on a page opened with mode \"ax\": a button ⟨…⟩, checkbox ☐, radio button ○, tab or menu item. Returns the page afterwards (a new page if the click navigated).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "control": { "type": "integer", "description": "The control's number from the page" },
                },
                "required": ["control"],
            },
        },
        {
            "name": "type",
            "description": "Replace the text in field [n] ⟦…⟧ on a page opened with mode \"ax\". With submit=true, press Enter afterwards (submits most forms and search boxes). Returns the page afterwards.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "control": { "type": "integer", "description": "The field's number from the page" },
                    "text": { "type": "string", "description": "The new text; \"\" clears the field" },
                    "submit": { "type": "boolean", "description": "Press Enter after typing (default false)" },
                },
                "required": ["control", "text"],
            },
        },
        {
            "name": "select",
            "description": "Pick an option in drop-down [n] ⟦… ▾⟧ on a page opened with mode \"ax\", by its text (exact, else the first option starting with or containing it). Returns the page afterwards; on no match, the error lists the options.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "control": { "type": "integer", "description": "The drop-down's number from the page" },
                    "option": { "type": "string", "description": "The option's text" },
                },
                "required": ["control", "option"],
            },
        },
        {
            "name": "back",
            "description": "Go back to the previous page and show it from the start (or its outline).",
            "inputSchema": { "type": "object", "properties": {} },
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(url: &str, _js: bool, _ax: bool) -> Result<Document> {
        let html = match url {
            "https://a.example/" => format!(
                "<html><head><title>Home</title></head><body><h1>Home</h1>\
                 <p>Go to <a href='/b'>page B</a> or <a href='https://c.example/'>C</a>.</p>{}</body></html>",
                "<p>filler line about llamas</p>\n".repeat(2000)
            ),
            "https://a.example/b" => {
                "<html><head><title>B</title></head><body><p>This is B.</p></body></html>".into()
            }
            _ => bail!("404 for {url}"),
        };
        Ok(Document {
            html,
            url: Some(url.to_owned()),
            ..Document::default()
        })
    }

    fn call(s: &mut Server, name: &str, args: Value) -> (String, bool) {
        let r = s
            .handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}))
            .unwrap();
        let text = r["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        (text, r["result"]["isError"] == json!(true))
    }

    #[test]
    fn handshake_and_tool_list() {
        let mut s = Server::new(fake);
        let init = s
            .handle(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}))
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "vefr");
        assert!(
            s.handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
                .is_none()
        );
        let list = s
            .handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .unwrap();
        let names: Vec<_> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "open", "follow", "more", "section", "find", "click", "type", "select", "back"
            ]
        );
        let missing = s
            .handle(&json!({"jsonrpc":"2.0","id":2,"method":"nope"}))
            .unwrap();
        assert_eq!(missing["error"]["code"], -32601);
    }

    #[test]
    fn open_follow_more_find_back() {
        let mut s = Server::new(fake);
        let (page, err) = call(
            &mut s,
            "open",
            json!({"url": "https://a.example/", "mode": "full"}),
        );
        assert!(!err);
        assert!(
            page.starts_with("# Home\nURL: https://a.example/\nPart: characters 1–"),
            "{page}"
        );
        assert!(page.contains("[page B][1]") && page.contains("[1]: https://a.example/b"));
        assert!(page.contains("call `more`"));

        let (part2, _) = call(&mut s, "more", json!({}));
        assert!(
            part2.contains("Part: characters ") && !part2.contains("characters 1–"),
            "{part2}"
        );

        let (found, _) = call(&mut s, "find", json!({"text": "PAGE b"}));
        assert!(
            found.starts_with("1 match for") && found.contains("[1]: https://a.example/b"),
            "{found}"
        );

        let (b, _) = call(&mut s, "follow", json!({"link": 1}));
        assert!(b.contains("This is B."), "{b}");
        let (_, err) = call(&mut s, "follow", json!({"link": 99}));
        assert!(err);

        let (home, _) = call(&mut s, "back", json!({}));
        assert!(home.contains("# Home") && home.contains("characters 1–"));
    }

    fn long_page(url: &str, _js: bool, _ax: bool) -> Result<Document> {
        let mut body = String::from("<p>Intro text.</p>");
        for i in 1..=3 {
            body.push_str(&format!("<h2>Part {i}</h2>"));
            for j in 0..150 {
                body.push_str(&format!(
                    "<p>Paragraph {i}.{j} with <a href='https://x.example/{i}/{j}/{}'>a link</a>.</p>",
                    "long-path-segment/".repeat(8)
                ));
            }
        }
        let html = format!("<html><head><title>Long</title></head><body>{body}</body></html>");
        Ok(Document {
            html,
            url: Some(url.to_owned()),
            ..Document::default()
        })
    }

    #[test]
    fn long_pages_open_as_outline_and_sections_read() {
        let mut s = Server::new(long_page);
        let (page, _) = call(
            &mut s,
            "open",
            json!({"url": "https://l.example/", "mode": "full"}),
        );
        assert!(page.contains("Long page ("), "{page}");
        assert!(
            page.contains("1. Part 1 (") && page.contains("3. Part 3 ("),
            "{page}"
        );
        assert!(page.len() < 4_000, "outline view is {} chars", page.len());

        let (sec, _) = call(&mut s, "section", json!({"number": 2}));
        assert!(sec.contains("Section 2: Part 2") && sec.contains("Paragraph 2.0"));
        assert!(
            !sec.contains("Paragraph 3.0"),
            "section must stop at the next heading"
        );
        assert!(call(&mut s, "section", json!({"number": 9})).1);
    }

    #[test]
    fn parts_including_link_lists_stay_within_the_chunk() {
        let mut s = Server::new(long_page);
        call(
            &mut s,
            "open",
            json!({"url": "https://l.example/", "mode": "full"}),
        );
        let mut parts = 0;
        loop {
            let (part, err) = call(&mut s, "more", json!({}));
            if err {
                break;
            }
            parts += 1;
            assert!(part.len() <= CHUNK + 400, "part is {} chars", part.len());
        }
        assert!(parts >= 2);
    }

    #[test]
    fn urls_false_hides_the_link_list_but_follow_still_works() {
        let mut s = Server::new(fake);
        let (page, _) = call(
            &mut s,
            "open",
            json!({"url": "https://a.example/", "urls": false}),
        );
        assert!(page.contains("[page B][1]") && !page.contains("[1]: https://a.example/b"));
        let (b, _) = call(&mut s, "follow", json!({"link": 1}));
        assert!(b.contains("This is B."));
        // `follow` keeps the setting.
        assert!(b.contains("urls=false"), "{b}");
    }

    #[test]
    fn plain_heading_strips_link_syntax() {
        assert_eq!(
            plain_heading("[Standalone installers][17]"),
            "Standalone installers"
        );
        assert_eq!(plain_heading("Use [rustup][3] or not"), "Use rustup or not");
    }

    #[test]
    fn find_matches_text_inside_links() {
        let mut s = Server::new(fake);
        call(&mut s, "open", json!({"url": "https://a.example/"}));
        let (hits, _) = call(&mut s, "find", json!({"text": "to page b"}));
        assert!(hits.starts_with("1 match"), "{hits}");
    }

    #[test]
    fn errors_are_tool_errors() {
        let mut s = Server::new(fake);
        assert!(call(&mut s, "more", json!({})).1);
        assert!(call(&mut s, "open", json!({"url": "https://missing.example/"})).1);
        assert!(load_web("/etc/passwd", false, false).is_err());
        assert!(load_web("file:///etc/passwd", true, true).is_err());
    }

    /// A search form as the accessibility tree describes it: a field with
    /// `query` in it, a drop-down and a button.
    fn form_doc(url: &str, query: &str) -> Document {
        let node = |id: &str, role: &str, name: &str, children: &[&str], backend: i64| {
            json!({
                "nodeId": id, "role": { "value": role }, "name": { "value": name },
                "childIds": children, "backendDOMNodeId": backend,
            })
        };
        let mut field = node("3", "textbox", "Query", &[], 30);
        field["value"] = json!({ "value": query });
        let mut country = node("4", "combobox", "Country", &["5", "6"], 40);
        country["value"] = json!({ "value": "Norway" });
        let tree = json!({ "nodes": [
            node("1", "RootWebArea", "Search", &["2"], 10),
            node("2", "form", "", &["3", "4", "7"], 20),
            field,
            country,
            node("5", "option", "Norway", &[], 50),
            node("6", "option", "Sweden", &[], 60),
            node("7", "button", "Go", &[], 70),
        ]});
        Document {
            url: Some(url.to_owned()),
            ax: Some(crate::ax::Tree::from_cdp(&tree).unwrap()),
            live: Some(Live {
                id: 1,
                generation: 0,
            }),
            ..Document::default()
        }
    }

    fn form_loader(url: &str, _js: bool, ax: bool) -> Result<Document> {
        assert!(ax, "forms are only usable in the accessibility view");
        Ok(form_doc(url, ""))
    }

    /// Typing updates the page in place; clicking Go navigates.
    fn form_actor(live: &Live, node: i64, action: &Action) -> Result<Document> {
        assert_eq!(
            live,
            &Live {
                id: 1,
                generation: 0
            }
        );
        match (node, action) {
            (
                30,
                Action::Type {
                    text,
                    submit: false,
                },
            ) => Ok(form_doc("https://s.example/", text)),
            (40, Action::Select { option }) if option == "swe" => {
                Ok(form_doc("https://s.example/", ""))
            }
            (70, Action::Click) => Ok(Document {
                html:
                    "<html><head><title>Results</title></head><body><p>3 results</p></body></html>"
                        .into(),
                url: Some("https://s.example/?q=llamas".into()),
                ..Document::default()
            }),
            other => bail!("unexpected action {other:?}"),
        }
    }

    #[test]
    fn forms_type_select_and_click() {
        let mut s = Server::new(form_loader);
        s.actor = form_actor;
        let (page, err) = call(
            &mut s,
            "open",
            json!({"url": "https://s.example/", "mode": "ax"}),
        );
        assert!(!err, "{page}");
        assert!(page.contains("[⟦Query⟧][1]"), "{page}");
        assert!(page.contains("[1]: (text field)"), "{page}");
        assert!(
            page.contains("[2]: (drop-down; options: Norway | Sweden)"),
            "{page}"
        );
        assert!(page.contains("[3]: (button)"), "{page}");

        // Wrong tool for the control, and controls aren't links.
        let (msg, err) = call(&mut s, "type", json!({"control": 3, "text": "x"}));
        assert!(err && msg.contains("use `click`"), "{msg}");
        let (msg, err) = call(&mut s, "follow", json!({"link": 1}));
        assert!(err && msg.contains("use `type`"), "{msg}");
        let (msg, err) = call(&mut s, "click", json!({"control": 9}));
        assert!(err && msg.contains("no [9]"), "{msg}");

        // Typing replaces the page in place.
        let (page, err) = call(&mut s, "type", json!({"control": 1, "text": "llamas"}));
        assert!(!err, "{page}");
        assert!(page.contains("⟦Query: llamas⟧"), "{page}");
        assert_eq!(s.history.len(), 1);
        let (_, err) = call(&mut s, "select", json!({"control": 2, "option": "swe"}));
        assert!(!err);
        assert_eq!(s.history.len(), 1);

        // Clicking Go navigates: a new page, and `back` returns to the form.
        let (page, err) = call(&mut s, "click", json!({"control": 3}));
        assert!(!err, "{page}");
        assert!(page.contains("3 results"), "{page}");
        assert_eq!(s.history.len(), 2);
        let (page, _) = call(&mut s, "back", json!({}));
        assert!(page.contains("⟦Query⟧"), "{page}");
    }
}
