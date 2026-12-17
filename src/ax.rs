//! The accessibility view: a page as Chrome's accessibility tree describes it,
//! the same tree screen readers use, rendered as Markdown.
//!
//! The tree gives what the HTML alone can't: text as the browser actually
//! shows it (hidden elements are already gone), computed names for buttons
//! and fields, and the state of every control. Links come out as ordinary
//! Markdown links; form controls come out as links too, with a
//! `vefr:control/<kind>/<id>` destination, so the reader can show them as
//! widgets and number them like links:
//!
//! | control                 | shown as            |
//! |-------------------------|---------------------|
//! | button, tab, menu item  | `⟨Send⟩`            |
//! | text field, search box  | `⟦Name: Bob⟧`       |
//! | select / combo box      | `⟦Country: Norway ▾⟧` |
//! | checkbox, switch        | `☑ Remember` / `☐ Remember` |
//! | radio button            | `◉ Small` / `○ Large` |
//!
//! `<id>` is Chrome's backend DOM node id, which identifies the element for
//! as long as the page stays open.

use std::collections::HashMap;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::reader::Page;

/// Link destinations that are form controls start with this.
pub const CONTROL_PREFIX: &str = "vefr:control/";

/// Line-break marker inside a paragraph until whitespace is collapsed.
const BREAK: char = '\u{E001}';

#[derive(Debug, Clone, Default)]
pub struct Tree {
    nodes: Vec<Node>,
    /// Backend ids of password fields (`<input type=password>`).
    passwords: std::collections::HashSet<i64>,
}

#[derive(Debug, Clone, Default)]
struct Node {
    role: String,
    name: String,
    value: String,
    ignored: bool,
    children: Vec<usize>,
    url: Option<String>,
    level: Option<u64>,
    checked: Option<String>,
    disabled: bool,
    backend_id: Option<i64>,
}

/// A form control found in a link destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control<'a> {
    pub kind: &'a str,
    pub id: i64,
}

/// Parse a `vefr:control/<kind>/<id>` destination.
pub fn control(url: &str) -> Option<Control<'_>> {
    let rest = url.strip_prefix(CONTROL_PREFIX)?;
    let (kind, id) = rest.split_once('/')?;
    Some(Control {
        kind,
        id: id.parse().ok()?,
    })
}

/// A control kind in words, e.g. "text field".
pub fn describe(kind: &str) -> &str {
    match kind {
        "textbox" => "text field",
        "searchbox" => "search field",
        "combobox" => "drop-down",
        "listbox" => "list box",
        "spinbutton" => "number field",
        "menuitem" => "menu item",
        "menuitemcheckbox" => "menu checkbox",
        "menuitemradio" => "menu radio button",
        "radio" => "radio button",
        "password" => "password field",
        other => other,
    }
}

/// How a control is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// Buttons, checkboxes, radio buttons, tabs, menu items.
    Click,
    /// Text fields: type into them.
    Type,
    /// Drop-downs and list boxes: pick an option (or type, if they're text
    /// boxes with suggestions).
    Choose,
}

pub fn usage(kind: &str) -> Use {
    match kind {
        "textbox" | "searchbox" | "spinbutton" | "password" | "slider" => Use::Type,
        "combobox" | "listbox" => Use::Choose,
        _ => Use::Click,
    }
}

/// Replace every control link `[text](vefr:control/…)` with its plain text,
/// for output where the destination means nothing (plain Markdown).
pub fn unlink_controls(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut rest = markdown;
    while let Some(i) = rest.find(&format!("]({CONTROL_PREFIX}")) {
        let Some(open) = rest[..i].rfind('[') else {
            break;
        };
        let Some(close) = rest[i..].find(')') else {
            break;
        };
        out.push_str(&rest[..open]);
        out.push_str(&rest[open + 1..i]);
        rest = &rest[i + close + 1..];
    }
    out.push_str(rest);
    out
}

impl Tree {
    /// Parse the result of CDP `Accessibility.getFullAXTree`.
    pub fn from_cdp(result: &Value) -> Result<Tree> {
        let raw = result["nodes"]
            .as_array()
            .context("no accessibility nodes")?;
        let index: HashMap<&str, usize> = raw
            .iter()
            .enumerate()
            .filter_map(|(i, n)| Some((n["nodeId"].as_str()?, i)))
            .collect();
        let text = |v: &Value| match v {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        let nodes = raw
            .iter()
            .map(|n| {
                let mut node = Node {
                    role: text(&n["role"]["value"]),
                    name: text(&n["name"]["value"]),
                    value: text(&n["value"]["value"]),
                    ignored: n["ignored"].as_bool().unwrap_or(false),
                    children: n["childIds"]
                        .as_array()
                        .map(|ids| {
                            ids.iter()
                                .filter_map(|id| index.get(id.as_str()?).copied())
                                .collect()
                        })
                        .unwrap_or_default(),
                    backend_id: n["backendDOMNodeId"].as_i64(),
                    ..Node::default()
                };
                for p in n["properties"].as_array().into_iter().flatten() {
                    let value = &p["value"]["value"];
                    match p["name"].as_str() {
                        Some("url") => node.url = value.as_str().map(str::to_owned),
                        Some("level") => node.level = value.as_u64(),
                        Some("checked") => node.checked = Some(text(value)),
                        Some("disabled") => node.disabled = value.as_bool().unwrap_or(false),
                        _ => {}
                    }
                }
                node
            })
            .collect();
        Ok(Tree {
            nodes,
            passwords: Default::default(),
        })
    }

    /// Mark these backend node ids as password fields: their controls get
    /// the kind `password`, so values can be hidden while typing.
    pub fn set_passwords(&mut self, ids: std::collections::HashSet<i64>) {
        self.passwords = ids;
    }

    fn by_backend_id(&self, id: i64) -> Option<usize> {
        self.nodes.iter().position(|n| n.backend_id == Some(id))
    }

    /// The control's name (its label).
    pub fn label(&self, id: i64) -> Option<String> {
        self.by_backend_id(id)
            .map(|i| collapse(&self.nodes[i].name))
    }

    /// The control's current value; empty for password fields.
    pub fn value(&self, id: i64) -> String {
        match self.by_backend_id(id) {
            Some(_) if self.passwords.contains(&id) => String::new(),
            Some(i) => self.nodes[i].value.clone(),
            None => String::new(),
        }
    }

    /// The options of a drop-down or list box, in order.
    pub fn options(&self, id: i64) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(i) = self.by_backend_id(id) {
            self.collect_options(i, &mut out);
        }
        out
    }

    fn collect_options(&self, i: usize, out: &mut Vec<String>) {
        for &c in &self.nodes[i].children {
            if self.nodes[c].role == "option" {
                out.push(collapse(&self.nodes[c].name));
            } else {
                self.collect_options(c, out);
            }
        }
    }

    /// Render the tree as a page. The root is the first node.
    pub fn page(&self, url: Option<&str>) -> Page {
        let title = self
            .nodes
            .first()
            .map(|n| collapse(&n.name))
            .unwrap_or_default();
        let body = if self.nodes.is_empty() {
            String::new()
        } else {
            self.flow(0).join("\n\n")
        };
        Page {
            title,
            byline: None,
            site_name: None,
            url: url.map(str::to_owned),
            body,
        }
    }

    /// The children of `id` as Markdown blocks: runs of inline content become
    /// paragraphs, block children become their own blocks.
    fn flow(&self, id: usize) -> Vec<String> {
        let mut items = Vec::new();
        self.collect(id, &mut items);
        group(items)
    }

    /// All content of `id` on one line (headings, table cells).
    fn inline_text(&self, id: usize) -> String {
        let mut items = Vec::new();
        self.collect(id, &mut items);
        let parts: Vec<String> = items
            .into_iter()
            .map(|item| match item {
                Item::Inline(s) => s.replace(BREAK, " "),
                Item::Text(raw) => escape(&raw),
                Item::Control { markdown, .. } => format!(" {markdown} "),
                Item::Block(blocks) => {
                    let blocks: Vec<_> = blocks.iter().map(|b| unmark(b)).collect();
                    format!(" {} ", blocks.join(" "))
                }
            })
            .collect();
        collapse(&parts.concat())
    }

    fn collect(&self, id: usize, out: &mut Vec<Item>) {
        let skip_text = self.nodes[id].role == "LabelText" && self.has_control(id);
        for &c in &self.nodes[id].children {
            if skip_text && self.nodes[c].role == "StaticText" {
                continue;
            }
            self.item(c, out);
        }
    }

    fn item(&self, id: usize, out: &mut Vec<Item>) {
        let n = &self.nodes[id];
        if n.ignored {
            // Ignored nodes (spans, <b>, wrappers) are transparent; hidden
            // content has no unignored descendants, so nothing leaks out.
            self.collect(id, out);
            return;
        }
        match n.role.as_str() {
            "StaticText" => out.push(Item::Text(n.name.clone())),
            "LineBreak" => out.push(Item::Inline(BREAK.to_string())),
            "InlineTextBox" | "ListMarker" | "image" | "img" | "MenuListPopup" => {}
            "link" => {
                let text = collapse(&n.name);
                let text = if text.is_empty() {
                    self.inline_text(id)
                } else {
                    escape(&text)
                };
                match (&n.url, text.is_empty()) {
                    (_, true) => {}
                    (Some(url), false) if !url.is_empty() => out.push(Item::Inline(format!(
                        "[{text}]({})",
                        url.replace(' ', "%20")
                    ))),
                    _ => out.push(Item::Inline(text)),
                }
            }
            "LayoutTableCell" | "gridcell" if !self.has_blocks(id) => {
                out.push(Item::Inline(" ".into()));
                self.collect(id, out);
                out.push(Item::Inline(" ".into()));
            }
            "LabelText" | "strong" | "emphasis" | "code" | "mark" | "time" | "abbr"
            | "subscript" | "superscript" | "insertion" | "deletion" | "none" => {
                self.collect(id, out)
            }
            role if CONTROLS.contains(&role) => {
                if let Some(markdown) = self.control_text(n) {
                    let label = escape(&collapse(&n.name).replace(['[', ']'], ""));
                    out.push(Item::Control { markdown, label });
                }
            }
            _ => out.push(Item::Block(self.block(id))),
        }
    }

    fn block(&self, id: usize) -> Vec<String> {
        let n = &self.nodes[id];
        match n.role.as_str() {
            "heading" => {
                let mut text = self.inline_text(id);
                if text.is_empty() {
                    text = escape(&collapse(&n.name));
                }
                if text.is_empty() {
                    return Vec::new();
                }
                let level = n.level.unwrap_or(2).clamp(1, 6) as usize;
                vec![format!("{} {text}", "#".repeat(level))]
            }
            "list" | "directory" => {
                let lines: Vec<String> = self.list_items(id);
                if lines.is_empty() {
                    Vec::new()
                } else {
                    vec![lines.join("\n")]
                }
            }
            "listitem" => self.list_item(id).into_iter().collect(),
            "table" | "grid" | "treegrid" => self.table(id),
            "separator" => vec!["---".into()],
            "blockquote" => self
                .flow(id)
                .into_iter()
                .map(|b| {
                    b.lines()
                        .map(|l| format!("> {l}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .collect(),
            _ => self.flow(id),
        }
    }

    /// The items of a list, looking through ignored wrappers.
    fn list_items(&self, id: usize) -> Vec<String> {
        let mut out = Vec::new();
        for &c in &self.nodes[id].children {
            let n = &self.nodes[c];
            if n.ignored {
                out.extend(self.list_items(c));
            } else if n.role == "listitem" {
                out.extend(self.list_item(c));
            } else if n.role == "list" {
                out.extend(self.block(c));
            } else {
                // Anything else directly in a list (rustdoc's search results
                // are bare links) is an item too.
                let mut items = Vec::new();
                self.item(c, &mut items);
                out.extend(format_item("-", &group(items)));
            }
        }
        out
    }

    fn list_item(&self, id: usize) -> Option<String> {
        let marker = self.nodes[id]
            .children
            .iter()
            .map(|&c| &self.nodes[c])
            .find(|n| n.role == "ListMarker")
            .map(|n| n.name.trim().to_owned())
            .filter(|m| m.ends_with('.') && m[..m.len() - 1].chars().all(|c| c.is_ascii_digit()))
            .unwrap_or_else(|| "-".into());
        format_item(&marker, &self.flow(id))
    }

    fn table(&self, id: usize) -> Vec<String> {
        let mut rows = Vec::new();
        self.table_rows(id, &mut rows);
        let rows: Vec<Vec<String>> = rows
            .into_iter()
            .map(|r| {
                self.cells(r)
                    .into_iter()
                    .map(|c| self.inline_text(c).replace('|', "\\|"))
                    .collect::<Vec<_>>()
            })
            .filter(|cells: &Vec<String>| cells.iter().any(|c| !c.is_empty()))
            .collect();
        let width = rows.iter().map(Vec::len).max().unwrap_or(0);
        if width == 0 {
            return self.flow(id);
        }
        let line = |cells: &[String]| {
            let mut cells = cells.to_vec();
            cells.resize(width, String::new());
            format!("| {} |", cells.join(" | "))
        };
        let mut out = vec![line(&rows[0]), line(&vec!["---".into(); width])];
        out.extend(rows[1..].iter().map(|r| line(r)));
        vec![out.join("\n")]
    }

    fn table_rows(&self, id: usize, rows: &mut Vec<usize>) {
        for &c in &self.nodes[id].children {
            let n = &self.nodes[c];
            if n.role == "row" && !n.ignored {
                rows.push(c);
            } else if n.ignored || n.role == "rowgroup" {
                self.table_rows(c, rows);
            }
        }
    }

    fn cells(&self, row: usize) -> Vec<usize> {
        let mut out = Vec::new();
        for &c in &self.nodes[row].children {
            let n = &self.nodes[c];
            if n.ignored {
                out.extend(self.cells(c));
            } else if matches!(
                n.role.as_str(),
                "cell" | "gridcell" | "columnheader" | "rowheader"
            ) {
                out.push(c);
            }
        }
        out
    }

    fn has_control(&self, id: usize) -> bool {
        self.nodes[id]
            .children
            .iter()
            .any(|&c| CONTROLS.contains(&self.nodes[c].role.as_str()) || self.has_control(c))
    }

    fn has_blocks(&self, id: usize) -> bool {
        let mut items = Vec::new();
        self.collect(id, &mut items);
        items.iter().any(|i| matches!(i, Item::Block(_)))
    }

    /// A control as a widget-looking link, or plain text if it has no DOM id.
    fn control_text(&self, n: &Node) -> Option<String> {
        let label = escape(&collapse(&n.name).replace(['[', ']'], ""));
        let value = escape(&collapse(&n.value).replace(['[', ']'], ""));
        let label = if label.is_empty() {
            describe(&n.role).to_owned()
        } else {
            label
        };
        let field = |arrow: &str| {
            if value.is_empty() || value == label {
                format!("⟦{label}{arrow}⟧")
            } else {
                format!("⟦{label}: {value}{arrow}⟧")
            }
        };
        let checked = n.checked.as_deref();
        let mut text = match n.role.as_str() {
            "button" | "PopUpButton" | "tab" | "menuitem" => format!("⟨{label}⟩"),
            "combobox" | "listbox" => field(" ▾"),
            "textbox" | "searchbox" | "spinbutton" | "slider" => field(""),
            "checkbox" | "switch" | "menuitemcheckbox" => {
                let mark = match checked {
                    Some("true") => '☑',
                    Some("mixed") => '◩',
                    _ => '☐',
                };
                format!("{mark} {label}")
            }
            "radio" | "menuitemradio" => {
                let mark = if checked == Some("true") {
                    '◉'
                } else {
                    '○'
                };
                format!("{mark} {label}")
            }
            _ => return None,
        };
        if n.disabled {
            text.push_str(" (disabled)");
        }
        Some(match n.backend_id {
            Some(id) => {
                let kind = if self.passwords.contains(&id) {
                    "password"
                } else {
                    n.role.as_str()
                };
                format!("[{text}]({CONTROL_PREFIX}{kind}/{id})")
            }
            None => text,
        })
    }
}

/// Roles shown as form controls.
const CONTROLS: &[&str] = &[
    "button",
    "PopUpButton",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "spinbutton",
    "slider",
    "checkbox",
    "switch",
    "radio",
];

enum Item {
    /// Markdown that flows with the text (links, spacing, line breaks).
    Inline(String),
    /// Page text, unescaped: kept raw so preformatted text can become a code block.
    Text(String),
    /// A form control and its escaped label.
    Control {
        markdown: String,
        label: String,
    },
    Block(Vec<String>),
}

/// A paragraph being gathered.
#[derive(Default)]
struct Para {
    markdown: String,
    raw: String,
    /// Text with line breaks of its own: only `<pre>` keeps them in the tree.
    pre: bool,
}

/// Join runs of inline items into paragraphs between the blocks.
fn group(items: Vec<Item>) -> Vec<String> {
    let mut out = Vec::new();
    let mut para = Para::default();
    for item in items {
        match item {
            Item::Inline(s) => {
                para.raw.push_str(&s.replace(BREAK, "\n"));
                para.markdown.push_str(&s);
            }
            Item::Text(raw) => {
                para.pre |= raw.contains('\n');
                para.markdown.push_str(&escape(&raw));
                para.raw.push_str(&raw);
            }
            Item::Control { markdown, label } => {
                drop_label(&mut para, &mut out, &label);
                para.markdown.push_str(&format!(" {markdown} "));
                para.raw.push_str(&markdown);
            }
            Item::Block(blocks) => {
                flush(&mut para, &mut out);
                out.extend(blocks.into_iter().filter(|b| !b.trim().is_empty()));
            }
        }
    }
    flush(&mut para, &mut out);
    out
}

/// Remove a visible label that repeats the control's own name, which the
/// control shows anyway: "Name ⟦Name⟧" becomes "⟦Name⟧". The label can end
/// the current paragraph or be the whole block before it.
fn drop_label(para: &mut Para, out: &mut Vec<String>, label: &str) {
    if label.is_empty() {
        return;
    }
    let strip = |text: &str| {
        let text = collapse(text);
        let trimmed = text.trim_end_matches([' ', ':', '*', '\\']);
        let rest = trimmed.strip_suffix(label)?;
        (rest.is_empty() || rest.ends_with([' ', BREAK])).then(|| rest.to_owned())
    };
    if para.markdown.trim().is_empty() {
        if out
            .last()
            .is_some_and(|b| strip(b).is_some_and(|r| r.is_empty()))
        {
            out.pop();
        }
    } else if let Some(rest) = strip(&para.markdown) {
        para.markdown = rest;
    }
}

fn flush(para: &mut Para, out: &mut Vec<String>) {
    let para = std::mem::take(para);
    if para.pre {
        let code = para.raw.trim_matches('\n').trim_end();
        if !code.trim().is_empty() {
            let fence = if code.contains("```") { "~~~~" } else { "```" };
            out.push(format!("{fence}\n{code}\n{fence}"));
        }
        return;
    }
    let lines: Vec<String> = para
        .markdown
        .split(BREAK)
        .map(collapse)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return;
    }
    let mut text = lines.join("\\\n");
    if let Some(at) = block_marker(&text) {
        text.insert(at, '\\');
    }
    out.push(text);
}

/// A list item: `marker` before the first line, the rest indented under it.
fn format_item(marker: &str, blocks: &[String]) -> Option<String> {
    if blocks.is_empty() {
        return None;
    }
    let pad = " ".repeat(marker.len() + 1);
    let mut out = String::new();
    for (i, line) in blocks.join("\n").lines().enumerate() {
        if i == 0 {
            out.push_str(&format!("{marker} {line}"));
        } else {
            out.push('\n');
            if !line.is_empty() {
                out.push_str(&pad);
                out.push_str(line);
            }
        }
    }
    Some(out)
}

/// A paragraph without the backslash [`flush`] put in front of a block
/// marker, for use inside a line (a table cell, a heading), where "2.9.3"
/// can't start a list.
fn unmark(block: &str) -> std::borrow::Cow<'_, str> {
    let at = block.chars().take_while(char::is_ascii_digit).count();
    if block[at..].starts_with('\\') {
        let mut plain = block.to_owned();
        plain.remove(at);
        if block_marker(&plain) == Some(at) {
            return plain.into();
        }
    }
    block.into()
}

/// Where to put a backslash so Markdown doesn't read the start of `text` as
/// a heading, list item, quote or rule.
fn block_marker(text: &str) -> Option<usize> {
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && text[digits..].starts_with(['.', ')']) {
        Some(digits)
    } else if text.starts_with(['#', '>', '+', '=', '-']) {
        Some(0)
    } else {
        None
    }
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Escape characters Markdown would treat as syntax. Underscores inside
/// words are left alone, since they can't start emphasis there.
fn escape(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        let word = |j: Option<usize>| {
            j.and_then(|j| chars.get(j))
                .is_some_and(|c| c.is_alphanumeric())
        };
        let needs = match c {
            '\\' | '`' | '*' | '[' | ']' | '<' => true,
            '_' => !(word(i.checked_sub(1)) && word(Some(i + 1))),
            _ => false,
        };
        if needs {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Build a CDP-shaped tree from `(id, role, name, children, extra)`.
    fn tree(nodes: &[(&str, &str, &str, &[&str], Value)]) -> Tree {
        let nodes: Vec<Value> = nodes
            .iter()
            .map(|(id, role, name, children, extra)| {
                let mut n = json!({
                    "nodeId": id,
                    "role": { "value": role },
                    "name": { "value": name },
                    "childIds": children,
                    "ignored": false,
                });
                if let Value::Object(extra) = extra {
                    for (k, v) in extra {
                        n[k] = v.clone();
                    }
                }
                n
            })
            .collect();
        Tree::from_cdp(&json!({ "nodes": nodes })).unwrap()
    }

    fn props(list: Value) -> Value {
        json!({ "properties": list })
    }

    #[test]
    fn renders_text_links_headings_and_lists() {
        let t = tree(&[
            (
                "1",
                "RootWebArea",
                "Test page",
                &["2", "3", "6", "9"],
                json!(null),
            ),
            (
                "2",
                "heading",
                "Hello",
                &["2a"],
                props(json!([{ "name": "level", "value": { "value": 1 } }])),
            ),
            ("2a", "StaticText", "Hello", &[], json!(null)),
            ("3", "paragraph", "", &["4", "5", "5b"], json!(null)),
            (
                "4",
                "StaticText",
                "Some *bold* text and a ",
                &[],
                json!(null),
            ),
            (
                "5",
                "link",
                "link",
                &[],
                props(json!([{ "name": "url", "value": { "value": "https://x.example/" } }])),
            ),
            ("5b", "StaticText", ".", &[], json!(null)),
            ("6", "list", "", &["7", "8"], json!(null)),
            ("7", "listitem", "", &["7m", "7t"], json!(null)),
            ("7m", "ListMarker", "1. ", &[], json!(null)),
            ("7t", "StaticText", "One", &[], json!(null)),
            ("8", "listitem", "", &["8w"], json!(null)),
            ("8w", "generic", "", &["8t"], json!({ "ignored": true })),
            ("8t", "StaticText", "Two", &[], json!(null)),
            ("9", "generic", "", &["9t"], json!(null)),
            ("9t", "StaticText", "1999. A year", &[], json!(null)),
        ]);
        let page = t.page(None);
        assert_eq!(page.title, "Test page");
        assert_eq!(
            page.body,
            "# Hello\n\nSome \\*bold\\* text and a [link](https://x.example/).\n\n\
             1. One\n- Two\n\n1999\\. A year"
        );
    }

    #[test]
    fn renders_controls_as_widgets() {
        let id = |n: i64| json!({ "backendDOMNodeId": n });
        let t = tree(&[
            ("1", "RootWebArea", "Form", &["2"], json!(null)),
            ("2", "form", "", &["3", "5", "6", "7", "8"], json!(null)),
            ("3", "LabelText", "", &["3t", "4"], json!(null)),
            ("3t", "StaticText", "Name ", &[], json!(null)),
            (
                "4",
                "textbox",
                "Name",
                &[],
                json!({ "backendDOMNodeId": 4, "value": { "value": "Bob" } }),
            ),
            (
                "5",
                "checkbox",
                "Remember",
                &[],
                json!({ "backendDOMNodeId": 5, "properties": [{ "name": "checked", "value": { "value": "true" } }] }),
            ),
            (
                "6",
                "combobox",
                "Country",
                &[],
                json!({ "backendDOMNodeId": 6, "value": { "value": "Norway" } }),
            ),
            ("7", "button", "Send", &["7t"], id(7)),
            ("7t", "StaticText", "Send", &[], json!(null)),
            ("8", "radio", "Small", &[], json!(null)),
        ]);
        let body = t.page(None).body;
        assert_eq!(
            body,
            "[⟦Name: Bob⟧](vefr:control/textbox/4) [☑ Remember](vefr:control/checkbox/5) \
             [⟦Country: Norway ▾⟧](vefr:control/combobox/6) [⟨Send⟩](vefr:control/button/7) ○ Small"
        );
        assert_eq!(
            unlink_controls(&body),
            "⟦Name: Bob⟧ ☑ Remember ⟦Country: Norway ▾⟧ ⟨Send⟩ ○ Small"
        );
        assert_eq!(
            control("vefr:control/button/7"),
            Some(Control {
                kind: "button",
                id: 7
            })
        );
    }

    #[test]
    fn values_options_and_password_fields() {
        let mut t = tree(&[
            ("1", "RootWebArea", "", &["2", "3"], json!(null)),
            (
                "2",
                "combobox",
                "Country",
                &["2p"],
                json!({ "backendDOMNodeId": 2, "value": { "value": "Norway" } }),
            ),
            ("2p", "MenuListPopup", "", &["2a", "2b"], json!(null)),
            ("2a", "option", "Norway", &[], json!(null)),
            ("2b", "option", " Sweden ", &[], json!(null)),
            (
                "3",
                "textbox",
                "PIN",
                &[],
                json!({ "backendDOMNodeId": 3, "value": { "value": "••••" } }),
            ),
        ]);
        t.set_passwords([3].into());
        assert_eq!(t.options(2), ["Norway", "Sweden"]);
        assert_eq!(t.value(2), "Norway");
        assert_eq!(t.value(3), "", "password values are never shown");
        assert_eq!(t.label(3).as_deref(), Some("PIN"));
        let body = t.page(None).body;
        assert!(body.contains("(vefr:control/password/3)"), "{body}");
        assert_eq!(usage("password"), Use::Type);
        assert_eq!(usage("combobox"), Use::Choose);
        assert_eq!(usage("checkbox"), Use::Click);
    }

    #[test]
    fn renders_tables() {
        let t = tree(&[
            ("1", "RootWebArea", "", &["2"], json!(null)),
            ("2", "table", "", &["3", "4"], json!(null)),
            ("3", "row", "", &["3a", "3b"], json!(null)),
            ("3a", "columnheader", "K", &["3at"], json!(null)),
            ("3at", "StaticText", "K", &[], json!(null)),
            ("3b", "columnheader", "V", &["3bt"], json!(null)),
            ("3bt", "StaticText", "V|W", &[], json!(null)),
            ("4", "row", "", &["4a"], json!(null)),
            ("4a", "cell", "", &["4at"], json!(null)),
            ("4at", "StaticText", "a", &[], json!(null)),
        ]);
        assert_eq!(t.page(None).body, "| K | V\\|W |\n| --- | --- |\n| a |  |");
    }

    #[test]
    fn table_cells_keep_numbers_unescaped() {
        let t = tree(&[
            ("1", "RootWebArea", "", &["2"], json!(null)),
            ("2", "table", "", &["3"], json!(null)),
            ("3", "row", "", &["3a"], json!(null)),
            ("3a", "cell", "", &["3p"], json!(null)),
            ("3p", "paragraph", "", &["3t"], json!(null)),
            ("3t", "StaticText", "2.9.3", &[], json!(null)),
        ]);
        assert_eq!(t.page(None).body, "| 2.9.3 |\n| --- |");
        assert_eq!(unmark("1\\. One"), "1. One");
        assert_eq!(unmark("\\# Hi"), "# Hi");
        assert_eq!(unmark("a\\.b"), "a\\.b");
    }

    #[test]
    fn links_directly_in_a_list_are_items() {
        let url = |u: &str| props(json!([{ "name": "url", "value": { "value": u } }]));
        let t = tree(&[
            ("1", "RootWebArea", "", &["2"], json!(null)),
            ("2", "list", "", &["3", "4"], json!(null)),
            ("3", "link", "First", &["3t"], url("https://x.example/1")),
            ("3t", "StaticText", "First", &[], json!(null)),
            ("4", "link", "Second", &["4t"], url("https://x.example/2")),
            ("4t", "StaticText", "Second", &[], json!(null)),
        ]);
        assert_eq!(
            t.page(None).body,
            "- [First](https://x.example/1)\n- [Second](https://x.example/2)"
        );
    }

    #[test]
    fn labels_repeating_the_control_name_are_dropped() {
        let t = tree(&[
            ("1", "RootWebArea", "", &["2", "3", "5", "6"], json!(null)),
            ("2", "StaticText", "Password:", &[], json!(null)),
            ("3", "textbox", "Password", &[], json!(null)),
            ("5", "paragraph", "", &["5t"], json!(null)),
            ("5t", "StaticText", "Email", &[], json!(null)),
            ("6", "textbox", "Email", &[], json!(null)),
        ]);
        assert_eq!(t.page(None).body, "⟦Password⟧\n\n⟦Email⟧");
    }

    #[test]
    fn preformatted_text_becomes_a_code_block() {
        let t = tree(&[
            ("1", "RootWebArea", "", &["2", "3"], json!(null)),
            ("2", "paragraph", "", &["2t"], json!(null)),
            ("2t", "StaticText", "Run:", &[], json!(null)),
            ("3", "generic", "", &["3a", "3b"], json!(null)),
            ("3a", "StaticText", "fn main() {", &[], json!(null)),
            ("3b", "StaticText", "\n    run(*x);\n}\n", &[], json!(null)),
        ]);
        assert_eq!(
            t.page(None).body,
            "Run:\n\n```\nfn main() {\n    run(*x);\n}\n```"
        );
    }

    #[test]
    fn escapes_only_what_markdown_would_read() {
        assert_eq!(
            escape("snake_case _x_ a*b [c] <d>"),
            "snake_case \\_x\\_ a\\*b \\[c\\] \\<d>"
        );
    }
}
