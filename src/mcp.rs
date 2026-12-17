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

use crate::links::{self, LinkRef};
use crate::source::Document;
use crate::{reader, render, source};

/// Most characters of page text returned per call; `more` continues.
const CHUNK: usize = 20_000;
/// Most matching lines `find` returns.
const MAX_FIND_RESULTS: usize = 30;
const PROTOCOL_VERSION: &str = "2025-06-18";

const INSTRUCTIONS: &str = "Vefr is a text web browser. `open` a URL to read it as Markdown. \
Links appear as [text][n]; pass n to `follow`. Long pages come in parts: call `more` for the \
next part, or `find` to search the whole page. `back` returns to the previous page. \
Reader mode (default) keeps the main article; use mode \"full\" for front pages, listings \
and navigation. JavaScript is not run.";

type Loader = fn(&str) -> Result<Document>;

/// One page in the agent's history.
struct View {
    url: String,
    title: String,
    /// Full page text with numbered links.
    text: String,
    links: Vec<LinkRef>,
    /// Byte offset of the next unread part of `text`.
    offset: usize,
}

pub struct Server {
    loader: Loader,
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
fn load_web(target: &str) -> Result<Document> {
    let target = target.trim();
    if target.starts_with("http://") || target.starts_with("https://") {
        return source::load(target);
    }
    if target.contains("://") || target.starts_with(['.', '/', '~']) || target.contains(' ') {
        bail!("only http and https URLs can be opened");
    }
    source::load(&format!("https://{target}"))
}

impl Server {
    pub fn new(loader: Loader) -> Self {
        Server {
            loader,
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
                let full = args.get("mode").and_then(Value::as_str) == Some("full");
                self.open(url, full)
            }
            "follow" => {
                let Some(n) = args.get("link").and_then(Value::as_u64) else {
                    bail!("`link` (a number from the page) is required");
                };
                let view = self.current()?;
                let Some(link) = view.links.iter().find(|l| l.id as u64 == n) else {
                    bail!("no link [{n}] on this page ({} links)", view.links.len());
                };
                let url = link.url.clone();
                let full = args.get("mode").and_then(Value::as_str) == Some("full");
                self.open(&url, full)
            }
            "back" => {
                if self.history.len() < 2 {
                    bail!("no previous page");
                }
                self.history.pop();
                let view = self.history.last_mut().unwrap();
                view.offset = 0;
                Ok(next_part(view))
            }
            "more" => {
                let view = self.history.last_mut().ok_or_else(no_page)?;
                if view.offset >= view.text.len() {
                    bail!("already at the end of the page");
                }
                Ok(next_part(view))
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

    fn open(&mut self, url: &str, full: bool) -> Result<String> {
        if !url.starts_with("http") && url.starts_with(['#', '/', '.']) {
            bail!("`{url}` is relative; use `follow` with the link number");
        }
        let doc = (self.loader)(url)?;
        let page = reader::extract(&doc.html, doc.url.as_deref(), !full)?;
        let body = render::body(&page);
        let (body, links) = links::number(body);

        let mut text = String::new();
        if let Some(byline) = page.byline.as_deref().filter(|b| !b.trim().is_empty()) {
            text.push_str(&format!("By {}\n\n", byline.trim()));
        }
        text.push_str(body.trim());
        text.push('\n');

        self.history.push(View {
            url: doc.url.unwrap_or_else(|| url.to_owned()),
            title: page.title,
            text,
            links,
            offset: 0,
        });
        Ok(next_part(self.history.last_mut().unwrap()))
    }
}

fn no_page() -> anyhow::Error {
    anyhow::anyhow!("no page open; call `open` first")
}

/// The next part of the page, with a header, the links it mentions and a hint
/// about what's left.
fn next_part(view: &mut View) -> String {
    let start = view.offset;
    let end = chunk_end(&view.text, start, CHUNK);
    view.offset = end;
    let part = &view.text[start..end];

    let mut out = format!("# {}\nURL: {}\n", view.title.trim(), view.url);
    if start > 0 || end < view.text.len() {
        out.push_str(&format!(
            "Part: characters {}–{} of {}\n",
            start + 1,
            end,
            view.text.len()
        ));
    }
    out.push('\n');
    out.push_str(part.trim_end());
    out.push('\n');
    push_links(&mut out, &view.links, part);
    if end < view.text.len() {
        out.push_str(&format!(
            "\n({} more characters: call `more` to continue, or `find` to search.)\n",
            view.text.len() - end
        ));
    }
    out
}

/// List the links referenced in `text` as `[n]: url`.
fn push_links(out: &mut String, links: &[LinkRef], text: &str) {
    let used: Vec<&LinkRef> = links
        .iter()
        .filter(|l| text.contains(&format!("][{}]", l.id)))
        .collect();
    if !used.is_empty() {
        out.push_str("\nLinks:\n");
        for l in used {
            out.push_str(&format!("[{}]: {}\n", l.id, l.url));
        }
    }
}

/// End of a part starting at `start`: at most `max` bytes, ending at a line
/// break when there's one in the second half.
fn chunk_end(text: &str, start: usize, max: usize) -> usize {
    if text.len() - start <= max {
        return text.len();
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

/// Lines of the page containing `query` (case-insensitive), with one line of
/// context on each side.
fn find(view: &View, query: &str) -> String {
    let q = query.to_lowercase();
    let lines: Vec<&str> = view.text.lines().collect();
    let hits: Vec<usize> = (0..lines.len())
        .filter(|&i| lines[i].to_lowercase().contains(&q))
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
    push_links(&mut out, &view.links, &shown);
    out
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tools() -> Value {
    let mode = json!({
        "type": "string",
        "enum": ["reader", "full"],
        "description": "\"reader\" (default) extracts the main article; \"full\" converts the whole page (front pages, listings, navigation).",
    });
    json!([
        {
            "name": "open",
            "description": "Open a web page and return it as Markdown. Links are shown as [text][n] with their URLs listed after the text; use `follow` with n to open one. Long pages are split into parts (see `more`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "http(s) URL or bare host such as example.com" },
                    "mode": mode,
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
            "name": "find",
            "description": "Search the whole current page (all parts) for text, case-insensitive. Returns matching lines with a line of context and their links.",
            "inputSchema": {
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"],
            },
        },
        {
            "name": "back",
            "description": "Go back to the previous page and show it from the start.",
            "inputSchema": { "type": "object", "properties": {} },
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(url: &str) -> Result<Document> {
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
        assert_eq!(names, ["open", "follow", "more", "find", "back"]);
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

    #[test]
    fn errors_are_tool_errors() {
        let mut s = Server::new(fake);
        assert!(call(&mut s, "more", json!({})).1);
        assert!(call(&mut s, "open", json!({"url": "https://missing.example/"})).1);
        assert!(load_web("/etc/passwd").is_err());
        assert!(load_web("file:///etc/passwd").is_err());
    }
}
