//! The heavy path: render a page with headless Chromium, so JavaScript runs,
//! and hand the resulting HTML to the normal pipeline.
//!
//! A small Chrome DevTools Protocol (CDP) client over a websocket: launch the
//! browser with `--remote-debugging-port=0`, read the websocket URL it prints,
//! then for each page create a tab, navigate, wait until the page settles,
//! read `document.documentElement.outerHTML`, and close the tab.
//!
//! One browser is started on first use and shared by everything in the
//! process; call [`shutdown`] before exiting.
//!
//! Pages rendered for the accessibility view stay open as *live pages*, so
//! their form controls can be used: [`act`] clicks, types or selects on an
//! element by its backend DOM node id, waits for the page to react (or
//! navigate), and returns a fresh snapshot.
//!
//! With saved logins on ([`use_saved_logins`]), cookies are kept in the
//! SQLite store rather than in a Chrome profile: loaded into the browser when
//! it starts, and saved after every page, every action and at shutdown. The
//! profile itself stays temporary, so several vefr processes can run at once
//! (Chrome allows one instance per profile) and still share logins.

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket};

use crate::source::Document;
use crate::store::{CookieKey, cookie_key};

/// How long a page may take to load before we read what's there.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// After `load`, how long the page text must stay unchanged to count as settled.
const SETTLE: Duration = Duration::from_millis(400);
/// Longest we wait for the page to settle after `load`.
const SETTLE_MAX: Duration = Duration::from_secs(5);
/// After an action, how long to watch for a navigation starting.
const NAVIGATION_GRACE: Duration = Duration::from_millis(500);
/// Longest we wait for the page to settle after an action that didn't navigate.
const ACTION_SETTLE_MAX: Duration = Duration::from_secs(3);
/// Live pages kept open; the least recently used is closed beyond this.
const MAX_LIVE: usize = 6;
/// Events kept for waiting on; older ones are dropped.
const MAX_EVENTS: usize = 1000;

/// A page kept open in the browser, as of one snapshot. Each action makes a
/// new generation, so a snapshot that's out of date can't be acted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    pub id: u64,
    pub generation: u64,
}

/// Something to do to an element of a live page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Click it (buttons, checkboxes, radio buttons, tabs, links).
    Click,
    /// Replace its text; with `submit`, press Enter afterwards.
    Type { text: String, submit: bool },
    /// Pick the option of a drop-down whose text best matches.
    Select { option: String },
}

static BROWSER: Mutex<Option<Browser>> = Mutex::new(None);
/// Load and save cookies in the store; see [`use_saved_logins`].
static LOGINS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep logins between runs: load saved cookies into the browser when it
/// starts, and save its cookies as they change. Call before the first page.
pub fn use_saved_logins(on: bool) {
    LOGINS.store(on, std::sync::atomic::Ordering::Relaxed);
}
/// The browser process, kept apart from [`BROWSER`] so a signal handler can
/// kill it without waiting for a page that's loading.
static CHILD: Mutex<Option<(Child, PathBuf)>> = Mutex::new(None);

/// Load `url` in headless Chromium and return the HTML after scripts ran,
/// plus the accessibility tree when `ax` is set.
pub fn render(url: &str, ax: bool) -> Result<Document> {
    let mut slot = BROWSER.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(Browser::launch()?);
    }
    let result = slot.as_mut().unwrap().render(url, ax);
    if slot.as_ref().is_some_and(|b| b.dead) {
        // The browser died; start a fresh one next time.
        *slot = None;
    }
    result
}

/// Do `action` to the element `node` (a backend DOM node id) of a live page,
/// and return the page as it is afterwards.
pub fn act(live: &Live, node: i64, action: &Action) -> Result<Document> {
    let mut slot = BROWSER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(browser) = slot.as_mut() else {
        bail!("the page is no longer open in the browser; reload it");
    };
    let result = browser.act(live, node, action);
    if browser.dead {
        *slot = None;
    }
    result
}

/// Stop the shared browser, if one was started.
pub fn shutdown() {
    let mut slot = BROWSER.lock().unwrap_or_else(|e| e.into_inner());
    *slot = None;
}

/// Find a Chrome, Chromium or Edge binary: `$VEFR_CHROME`, then common
/// names on `PATH`, then the usual install locations on macOS and Windows.
pub fn find_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("VEFR_CHROME") {
        return Some(PathBuf::from(path));
    }
    const NAMES: &[&str] = &[
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
        "microsoft-edge",
    ];
    let exe = std::env::consts::EXE_SUFFIX;
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in NAMES.iter().chain(&["msedge"]) {
                let candidate = dir.join(format!("{name}{exe}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    install_locations().into_iter().find(|p| p.is_file())
}

/// Where browsers install themselves outside `PATH`.
fn install_locations() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    // Windows: per-machine and per-user installs.
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var).map(PathBuf::from) {
            out.push(base.join(r"Google\Chrome\Application\chrome.exe"));
            out.push(base.join(r"Chromium\Application\chrome.exe"));
            out.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
        }
    }
    out
}

struct Browser {
    ws: WebSocket<TcpStream>,
    next_id: u64,
    /// Set once the connection fails; the browser is then replaced.
    dead: bool,
    /// Events that arrived while waiting for something else.
    events: VecDeque<Value>,
    pages: Vec<LivePage>,
    next_page: u64,
    /// Bumped on every use of a live page, for closing the least recent.
    clock: u64,
    /// Where cookies are saved, with saved logins on.
    logins: Option<Logins>,
}

struct Logins {
    store: crate::store::Store,
    /// Cookies the browser had at the last save, to notice ones it dropped.
    seen: HashSet<CookieKey>,
}

struct LivePage {
    id: u64,
    generation: u64,
    target_id: String,
    session: String,
    frame_id: String,
    last_used: u64,
}

impl Drop for Browser {
    fn drop(&mut self) {
        if !self.dead {
            let _ = self.save_cookies();
        }
        let _ = self.ws.close(None);
        kill_child();
    }
}

/// Stop the browser process and remove its temporary profile.
fn kill_child() {
    let mut slot = CHILD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((mut child, profile)) = slot.take() {
        let _ = child.kill();
        let _ = child.wait();
        // Helper processes can still be writing to the profile for a moment.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&profile).is_ok() || !profile.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// On Ctrl-C, `kill`, or the terminal closing, stop the browser before
/// exiting, so no Chrome is left running.
fn handle_signals() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            kill_child();
            std::process::exit(130);
        });
    });
}

impl Browser {
    fn launch() -> Result<Self> {
        let binary = find_binary().ok_or_else(|| {
            anyhow!("no Chrome or Chromium found; install one or set VEFR_CHROME to its path")
        })?;
        let profile = std::env::temp_dir().join(format!("vefr-chrome-{}", std::process::id()));
        let mut cmd = Command::new(&binary);
        cmd.args([
            "--headless=new",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-gpu",
            "--disable-extensions",
            "--disable-background-networking",
            "--mute-audio",
            // Desktop layout: many sites hide search boxes and menus when narrow.
            "--window-size=1280,1000",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        if running_as_root() {
            // Chrome refuses to start its sandbox as root (containers, CI).
            cmd.arg("--no-sandbox");
        }
        handle_signals();
        let mut child = cmd
            .spawn()
            .with_context(|| format!("starting {}", binary.display()))?;

        // Chrome prints "DevTools listening on ws://…" to stderr once ready.
        let stderr = child.stderr.take().context("no stderr from browser")?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut sent = false;
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !sent && let Some(i) = line.find("ws://") {
                    let _ = tx.send(line[i..].trim().to_owned());
                    sent = true;
                }
                // Keep draining so the browser never blocks on a full pipe.
            }
        });
        *CHILD.lock().unwrap_or_else(|e| e.into_inner()) = Some((child, profile));
        let ws_url = match rx.recv_timeout(Duration::from_secs(15)) {
            Ok(url) => url,
            Err(_) => {
                kill_child();
                bail!(
                    "{} didn't start (no DevTools URL within 15 s)",
                    binary.display()
                );
            }
        };

        let addr = ws_url
            .trim_start_matches("ws://")
            .split('/')
            .next()
            .context("bad DevTools URL")?
            .to_owned();
        let connect = || -> Result<_> {
            let stream =
                TcpStream::connect(&addr).with_context(|| format!("connecting to {addr}"))?;
            stream.set_read_timeout(Some(Duration::from_millis(250)))?;
            let (ws, _) = tungstenite::client(ws_url.as_str(), stream)
                .map_err(|e| anyhow!("DevTools handshake failed: {e}"))?;
            Ok(ws)
        };
        match connect() {
            Ok(ws) => {
                let mut browser = Browser {
                    ws,
                    next_id: 1,
                    dead: false,
                    events: VecDeque::new(),
                    pages: Vec::new(),
                    next_page: 1,
                    clock: 0,
                    logins: None,
                };
                if LOGINS.load(std::sync::atomic::Ordering::Relaxed) {
                    // Without the store, browse without saved logins rather than fail.
                    if let Ok(store) = crate::store::Store::open() {
                        browser.load_cookies(store)?;
                    }
                }
                Ok(browser)
            }
            Err(e) => {
                kill_child();
                Err(e)
            }
        }
    }

    fn render(&mut self, url: &str, ax: bool) -> Result<Document> {
        self.events.clear();
        let target = self.call(None, "Target.createTarget", json!({ "url": "about:blank" }))?;
        let target_id = target["targetId"]
            .as_str()
            .context("no targetId")?
            .to_owned();
        let result = self.render_in(&target_id, url, ax);
        match result {
            Ok((doc, Some(page))) => {
                self.keep(page);
                let _ = self.save_cookies();
                Ok(doc)
            }
            Ok((doc, None)) => {
                let _ = self.call(None, "Target.closeTarget", json!({ "targetId": target_id }));
                let _ = self.save_cookies();
                Ok(doc)
            }
            Err(e) => {
                let _ = self.call(None, "Target.closeTarget", json!({ "targetId": target_id }));
                Err(e)
            }
        }
    }

    /// Render in a new target; with `ax`, also return it as a live page to keep.
    fn render_in(
        &mut self,
        target_id: &str,
        url: &str,
        ax: bool,
    ) -> Result<(Document, Option<LivePage>)> {
        let attached = self.call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
        )?;
        let session = attached["sessionId"]
            .as_str()
            .context("no sessionId")?
            .to_owned();
        let s = Some(session.as_str());
        self.call(s, "Page.enable", json!({}))?;
        let nav = self.call(s, "Page.navigate", json!({ "url": url }))?;
        if let Some(err) = nav["errorText"].as_str().filter(|e| !e.is_empty()) {
            bail!("{url}: {err}");
        }
        let frame_id = nav["frameId"].as_str().unwrap_or_default().to_owned();

        // Wait for the load event (or give up waiting and use what's there).
        let deadline = Instant::now() + LOAD_TIMEOUT;
        self.wait_for_event(s, "Page.loadEventFired", deadline)?;
        self.settle(s, SETTLE_MAX)?;

        if !ax {
            return Ok((self.snapshot(s, url, None)?, None));
        }
        let page = LivePage {
            id: self.next_page,
            generation: 0,
            target_id: target_id.to_owned(),
            session: session.clone(),
            frame_id,
            last_used: 0,
        };
        self.next_page += 1;
        let live = Live {
            id: page.id,
            generation: 0,
        };
        Ok((self.snapshot(s, url, Some(live))?, Some(page)))
    }

    /// Many apps keep rendering after `load` or after an action: wait until
    /// the text stops changing, for at most `max`.
    fn settle(&mut self, s: Option<&str>, max: Duration) -> Result<()> {
        const LEN: &str = "document.body ? document.body.innerText.length : 0";
        let deadline = Instant::now() + max;
        let mut last = self.eval(s, LEN)?;
        while Instant::now() < deadline {
            std::thread::sleep(SETTLE);
            let now = self.eval(s, LEN)?;
            if now == last && now != json!(0) {
                break;
            }
            last = now;
        }
        Ok(())
    }

    /// The page as it is now. With `live`, include the accessibility tree.
    fn snapshot(&mut self, s: Option<&str>, url: &str, live: Option<Live>) -> Result<Document> {
        let html = self.eval(s, "document.documentElement.outerHTML")?;
        let final_url = self.eval(s, "location.href")?;
        let ax = if live.is_some() {
            let tree = self.call(s, "Accessibility.getFullAXTree", json!({}))?;
            let mut tree = crate::ax::Tree::from_cdp(&tree)?;
            tree.set_passwords(self.password_fields(s).unwrap_or_default());
            Some(tree)
        } else {
            None
        };
        Ok(Document {
            html: html.as_str().unwrap_or_default().to_owned(),
            url: Some(final_url.as_str().unwrap_or(url).to_owned()),
            ax,
            live,
        })
    }

    /// Backend node ids of `<input type=password>` fields, which the
    /// accessibility tree doesn't mark (it only masks their value).
    fn password_fields(&mut self, s: Option<&str>) -> Result<HashSet<i64>> {
        let doc = self.call(s, "DOM.getDocument", json!({ "depth": 0 }))?;
        let found = self.call(
            s,
            "DOM.querySelectorAll",
            json!({ "nodeId": doc["root"]["nodeId"], "selector": "input[type=password]" }),
        )?;
        let mut out = HashSet::new();
        for id in found["nodeIds"].as_array().into_iter().flatten() {
            let node = self.call(s, "DOM.describeNode", json!({ "nodeId": id }))?;
            if let Some(b) = node["node"]["backendNodeId"].as_i64() {
                out.insert(b);
            }
        }
        Ok(out)
    }

    /// Put the saved cookies into the browser.
    fn load_cookies(&mut self, store: crate::store::Store) -> Result<()> {
        let saved = store.cookies().unwrap_or_default();
        let seen = saved.iter().filter_map(cookie_key).collect();
        let params: Vec<Value> = saved.iter().filter_map(cookie_param).collect();
        if !params.is_empty()
            && self
                .call(None, "Storage.setCookies", json!({ "cookies": params }))
                .is_err()
        {
            // One bad cookie fails the batch: set them one by one instead.
            for p in params {
                let _ = self.call(None, "Storage.setCookies", json!({ "cookies": [p] }));
            }
        }
        self.logins = Some(Logins { store, seen });
        Ok(())
    }

    /// Save the browser's cookies, and forget the ones it dropped since the
    /// last save (a logout, an expiry).
    fn save_cookies(&mut self) -> Result<()> {
        if self.logins.is_none() {
            return Ok(());
        }
        let all = self.call(None, "Storage.getCookies", json!({}))?;
        // Partitioned cookies belong to one embedding site; logins don't use them.
        let current: Vec<Value> = all["cookies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c.get("partitionKey").is_none())
            .cloned()
            .collect();
        let keys: HashSet<CookieKey> = current.iter().filter_map(cookie_key).collect();
        let logins = self.logins.as_mut().unwrap();
        let gone: Vec<CookieKey> = logins.seen.difference(&keys).cloned().collect();
        logins
            .store
            .save_cookies(&current, &gone)
            .context("saving cookies")?;
        logins.seen = keys;
        Ok(())
    }

    /// Keep a live page, closing the least recently used beyond [`MAX_LIVE`].
    fn keep(&mut self, mut page: LivePage) {
        self.clock += 1;
        page.last_used = self.clock;
        self.pages.push(page);
        while self.pages.len() > MAX_LIVE {
            let oldest = (0..self.pages.len())
                .min_by_key(|&i| self.pages[i].last_used)
                .unwrap();
            let old = self.pages.remove(oldest);
            let _ = self.call(
                None,
                "Target.closeTarget",
                json!({ "targetId": old.target_id }),
            );
        }
    }

    fn act(&mut self, live: &Live, node: i64, action: &Action) -> Result<Document> {
        let Some(i) = self.pages.iter().position(|p| p.id == live.id) else {
            bail!("the page is no longer open in the browser; reload it");
        };
        if self.pages[i].generation != live.generation {
            bail!("the page has changed since this view of it; reload it");
        }
        self.clock += 1;
        self.pages[i].last_used = self.clock;
        let session = self.pages[i].session.clone();
        let frame_id = self.pages[i].frame_id.clone();
        let s = Some(session.as_str());
        self.events.clear();

        let _ = self.call(
            s,
            "DOM.scrollIntoViewIfNeeded",
            json!({ "backendNodeId": node }),
        );
        match action {
            Action::Click => self.click(s, node)?,
            Action::Type { text, submit } => self.type_text(s, node, text, *submit)?,
            Action::Select { option } => {
                if !self.select(s, node, option)? {
                    // Not a native <select>: a text box with suggestions. Type.
                    self.type_text(s, node, option, false)?;
                }
            }
        }

        // Did that start a navigation? Then wait for the new page.
        let grace = Instant::now() + NAVIGATION_GRACE;
        let navigating = self.wait_for(s, grace, |m| {
            matches!(
                m["method"].as_str(),
                Some("Page.frameStartedLoading" | "Page.frameRequestedNavigation")
            ) && m["params"]["frameId"].as_str() == Some(frame_id.as_str())
        })?;
        if navigating {
            // A same-document change (history.pushState, as in rustdoc's
            // search) also "starts loading" but never fires `load`: stop at
            // whichever comes first.
            self.wait_for(s, Instant::now() + LOAD_TIMEOUT, |m| {
                match m["method"].as_str() {
                    Some("Page.loadEventFired") => true,
                    Some("Page.frameStoppedLoading") => {
                        m["params"]["frameId"].as_str() == Some(frame_id.as_str())
                    }
                    _ => false,
                }
            })?;
            self.settle(s, SETTLE_MAX)?;
        } else {
            self.settle(s, ACTION_SETTLE_MAX)?;
        }

        let page = &mut self.pages[i];
        page.generation += 1;
        let live = Live {
            id: page.id,
            generation: page.generation,
        };
        let doc = self.snapshot(s, "", Some(live))?;
        let _ = self.save_cookies();
        Ok(doc)
    }

    /// A real mouse click in the middle of the element, so pages see the same
    /// events as from a person. Falls back to `element.click()` when the
    /// element has no box (hidden behind a styled label, for example).
    fn click(&mut self, s: Option<&str>, node: i64) -> Result<()> {
        let point = self
            .call(s, "DOM.getBoxModel", json!({ "backendNodeId": node }))
            .ok()
            .and_then(|b| {
                let q: Vec<f64> = b["model"]["border"]
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_f64)
                    .collect();
                (q.len() == 8).then(|| {
                    (
                        (q[0] + q[2] + q[4] + q[6]) / 4.0,
                        (q[1] + q[3] + q[5] + q[7]) / 4.0,
                    )
                })
            });
        let Some((x, y)) = point else {
            self.call_on(s, node, "function() { this.click(); }", json!([]))?;
            return Ok(());
        };
        for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
            self.call(
                s,
                "Input.dispatchMouseEvent",
                json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": 1 }),
            )?;
        }
        Ok(())
    }

    /// Focus the element, select what's in it, and type over it.
    fn type_text(&mut self, s: Option<&str>, node: i64, text: &str, submit: bool) -> Result<()> {
        self.call_on(
            s,
            node,
            "function() {
                this.focus();
                if (typeof this.select === 'function') this.select();
                else if (this.isContentEditable) document.execCommand('selectAll');
            }",
            json!([]),
        )?;
        if text.is_empty() {
            self.call_on(
                s,
                node,
                "function() {
                    if ('value' in this) this.value = '';
                    else if (this.isContentEditable) document.execCommand('delete');
                    this.dispatchEvent(new Event('input', { bubbles: true }));
                }",
                json!([]),
            )?;
        } else {
            self.call(s, "Input.insertText", json!({ "text": text }))?;
        }
        self.call_on(
            s,
            node,
            "function() { this.dispatchEvent(new Event('change', { bubbles: true })); }",
            json!([]),
        )?;
        if submit {
            for kind in ["keyDown", "keyUp"] {
                self.call(
                    s,
                    "Input.dispatchKeyEvent",
                    json!({
                        "type": kind, "key": "Enter", "code": "Enter",
                        "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13,
                        "text": if kind == "keyDown" { "\r" } else { "" },
                    }),
                )?;
            }
        }
        Ok(())
    }

    /// Pick an option of a native `<select>`; `false` if it isn't one.
    fn select(&mut self, s: Option<&str>, node: i64, option: &str) -> Result<bool> {
        let r = self.call_on(
            s,
            node,
            "function(want) {
                if (this.tagName !== 'SELECT') return null;
                const w = want.trim().toLowerCase();
                const opts = [...this.options];
                const text = o => o.text.trim().toLowerCase();
                const pick = opts.find(o => text(o) === w)
                    || opts.find(o => o.value.toLowerCase() === w)
                    || opts.find(o => text(o).startsWith(w))
                    || opts.find(o => text(o).includes(w));
                if (!pick) return { options: opts.map(o => o.text.trim()) };
                this.value = pick.value;
                this.dispatchEvent(new Event('input', { bubbles: true }));
                this.dispatchEvent(new Event('change', { bubbles: true }));
                return { chosen: pick.text.trim() };
            }",
            json!([{ "value": option }]),
        )?;
        if r.is_null() {
            return Ok(false);
        }
        if let Some(options) = r["options"].as_array() {
            let names: Vec<&str> = options.iter().filter_map(Value::as_str).collect();
            bail!(
                "no option matches \"{option}\"; the options are: {}",
                names.join(", ")
            );
        }
        Ok(true)
    }

    /// Call a JavaScript function with the element as `this`; returns its value.
    fn call_on(
        &mut self,
        s: Option<&str>,
        node: i64,
        function: &str,
        args: Value,
    ) -> Result<Value> {
        let resolved = self
            .call(s, "DOM.resolveNode", json!({ "backendNodeId": node }))
            .context("the control is no longer on the page; reload it")?;
        let object = resolved["object"]["objectId"]
            .as_str()
            .context("no object for the control")?
            .to_owned();
        let r = self.call(
            s,
            "Runtime.callFunctionOn",
            json!({
                "objectId": object,
                "functionDeclaration": function,
                "arguments": args,
                "returnByValue": true,
            }),
        )?;
        if let Some(ex) = r.get("exceptionDetails") {
            bail!("script error: {ex}");
        }
        Ok(r["result"]["value"].clone())
    }

    fn eval(&mut self, session: Option<&str>, expression: &str) -> Result<Value> {
        let r = self.call(
            session,
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true }),
        )?;
        if let Some(ex) = r.get("exceptionDetails") {
            bail!("script error: {ex}");
        }
        Ok(r["result"]["value"].clone())
    }

    /// Send a command and wait for its response, skipping events.
    fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        if let Err(e) = self.ws.send(Message::text(msg.to_string())) {
            self.dead = true;
            bail!("sending {method}: {e}");
        }

        let deadline = Instant::now() + LOAD_TIMEOUT;
        loop {
            let Some(reply) = self.next_message(deadline)? else {
                bail!("{method}: no reply from the browser");
            };
            if reply["id"] == json!(id) {
                if let Some(err) = reply.get("error") {
                    bail!("{method}: {}", err["message"].as_str().unwrap_or("error"));
                }
                return Ok(reply["result"].clone());
            }
            if reply.get("method").is_some() {
                if self.events.len() >= MAX_EVENTS {
                    self.events.pop_front();
                }
                self.events.push_back(reply);
            }
        }
    }

    /// Wait for an event on `session`; returns `false` on timeout.
    fn wait_for_event(
        &mut self,
        session: Option<&str>,
        method: &str,
        deadline: Instant,
    ) -> Result<bool> {
        self.wait_for(session, deadline, |m| m["method"] == json!(method))
    }

    /// Wait for an event on `session` that `matches`, looking first at events
    /// that arrived during earlier calls. Returns `false` on timeout.
    fn wait_for(
        &mut self,
        session: Option<&str>,
        deadline: Instant,
        matches: impl Fn(&Value) -> bool,
    ) -> Result<bool> {
        let ours = |m: &Value| m["sessionId"].as_str() == session && matches(m);
        if let Some(i) = self.events.iter().position(ours) {
            self.events.drain(..=i);
            return Ok(true);
        }
        while let Some(msg) = self.next_message(deadline)? {
            if ours(&msg) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The next JSON message, or `None` once `deadline` passes.
    fn next_message(&mut self, deadline: Instant) -> Result<Option<Value>> {
        while Instant::now() < deadline {
            match self.ws.read() {
                Ok(Message::Text(text)) => return Ok(Some(serde_json::from_str(text.as_str())?)),
                Ok(_) => {}
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => {
                    self.dead = true;
                    bail!("browser connection lost: {e}");
                }
            }
        }
        Ok(None)
    }
}

/// A saved cookie as `Storage.setCookies` takes it.
fn cookie_param(c: &Value) -> Option<Value> {
    if c.get("partitionKey").is_some() {
        return None;
    }
    let mut p = json!({
        "name": c["name"].as_str()?,
        "value": c["value"].as_str()?,
        "domain": c["domain"].as_str()?,
        "path": c["path"].as_str().unwrap_or("/"),
        "secure": c["secure"].as_bool().unwrap_or(false),
        "httpOnly": c["httpOnly"].as_bool().unwrap_or(false),
    });
    if !c["session"].as_bool().unwrap_or(false)
        && let Some(e) = c["expires"].as_f64().filter(|e| *e > 0.0)
    {
        p["expires"] = json!(e);
    }
    for k in ["sameSite", "priority", "sourceScheme", "sourcePort"] {
        if let Some(v) = c.get(k) {
            p[k] = v.clone();
        }
    }
    Some(p)
}

#[cfg(unix)]
fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

#[cfg(not(unix))]
fn running_as_root() -> bool {
    false
}

/// Whether a page fetched without JavaScript looks like an empty app shell:
/// scripts present, almost no text in the extracted body.
pub fn looks_script_rendered(html: &str, body_markdown: &str) -> bool {
    let text_len = body_markdown
        .split_whitespace()
        .map(str::len)
        .sum::<usize>();
    if text_len >= 200 || !html.contains("<script") {
        return false;
    }
    // A tiny page with an analytics script isn't an app: look for a sign of
    // one (a mount point, a <noscript> notice, or more markup than a page
    // with this little text needs).
    let lower = html.to_ascii_lowercase();
    let mount = [
        "id=\"app\"",
        "id=\"root\"",
        "id=\"__next\"",
        "id=\"__nuxt\"",
        "id=app",
        "id=root",
    ]
    .iter()
    .any(|m| lower.contains(m));
    mount || lower.contains("<noscript") || html.len() > 1500
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_cookies_become_set_cookie_params() {
        let saved = json!({
            "name": "sid", "value": "x", "domain": ".github.com", "path": "/",
            "expires": 1.9e9, "size": 6, "httpOnly": true, "secure": true,
            "session": false, "sameSite": "Lax", "priority": "Medium",
        });
        let p = cookie_param(&saved).unwrap();
        assert_eq!(p["expires"], json!(1.9e9));
        assert_eq!(p["sameSite"], "Lax");
        assert!(p.get("size").is_none(), "read-only fields are left out");

        let session = json!({ "name": "s", "value": "v", "domain": "a.example", "path": "/",
                              "expires": -1, "session": true });
        assert!(cookie_param(&session).unwrap().get("expires").is_none());
        let partitioned = json!({ "name": "p", "value": "v", "domain": "a.example",
                                  "path": "/", "partitionKey": { "topLevelSite": "https://b.example" } });
        assert!(cookie_param(&partitioned).is_none());
    }

    #[test]
    fn detects_app_shells() {
        let shell =
            r#"<html><body><div id="app"></div><script src="/app.js"></script></body></html>"#;
        assert!(looks_script_rendered(shell, ""));
        assert!(!looks_script_rendered("<p>plain</p>", ""));
        let words = "word ".repeat(100);
        assert!(!looks_script_rendered(shell, &words));
        // example.com: a few lines of text and one small analytics script.
        let tiny = "<html><head><title>Example Domain</title><script src=/s.js></script></head>\
                    <body><h1>Example Domain</h1><p>For use in examples.</p></body></html>";
        assert!(!looks_script_rendered(
            tiny,
            "Example Domain For use in examples."
        ));
        let bundle = format!(
            "<html><head>{}</head><body></body></html>",
            "<script src=/x.js></script>".repeat(60)
        );
        assert!(looks_script_rendered(&bundle, ""));
    }

    /// Needs a real browser; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn renders_a_script_built_page() {
        let html = "<html><body><div id=a></div><script>\
                    document.getElementById('a').textContent = 'built by ' + 'script';\
                    </script></body></html>";
        let path = std::env::temp_dir().join(format!("vefr-js-{}.html", std::process::id()));
        std::fs::write(&path, html).unwrap();
        let doc = render(&format!("file://{}", path.display()), true).unwrap();
        shutdown();
        let _ = std::fs::remove_file(&path);
        assert!(doc.html.contains("built by script"), "{}", doc.html);
        let page = doc.ax.unwrap().page(None);
        assert!(page.body.contains("built by script"), "{}", page.body);
    }

    /// The backend id of the first control of `kind` in a rendered page.
    fn control_id(doc: &Document, kind: &str) -> i64 {
        let body = doc.ax.as_ref().unwrap().page(None).body;
        let at = body
            .find(&format!("vefr:control/{kind}/"))
            .unwrap_or_else(|| panic!("no {kind} in {body}"));
        let rest = &body[at + "vefr:control/".len() + kind.len() + 1..];
        rest[..rest.find(')').unwrap()].parse().unwrap()
    }

    /// Needs a real browser; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn uses_form_controls() {
        let html = "<html><head><title>Form</title></head><body>\
            <form><input name=q aria-label=Query>\
            <select name=c aria-label=Country><option>Norway</option><option>Sweden</option></select>\
            <input type=password name=p aria-label=PIN>\
            <label><input type=checkbox name=x id=x> Extra</label>\
            <button>Go</button><p id=out></p></form>\
            <script>document.querySelector('[name=q]').addEventListener('input', e =>\
              document.getElementById('out').textContent = 'echo:' + e.target.value)</script>\
            </body></html>";
        let path = std::env::temp_dir().join(format!("vefr-form-{}.html", std::process::id()));
        std::fs::write(&path, html).unwrap();
        let doc = render(&format!("file://{}", path.display()), true).unwrap();
        let live = doc.live.clone().unwrap();

        // Typing fires the page's own input handler, in place.
        let field = control_id(&doc, "textbox");
        let typed = Action::Type {
            text: "llamas".into(),
            submit: false,
        };
        let doc = act(&live, field, &typed).unwrap();
        let body = doc.ax.as_ref().unwrap().page(None).body;
        assert!(
            body.contains("⟦Query: llamas⟧") && body.contains("echo:llamas"),
            "{body}"
        );

        // The old snapshot is out of date now.
        assert!(act(&live, field, &typed).is_err());
        let live = doc.live.clone().unwrap();

        let country = control_id(&doc, "combobox");
        let pick = Action::Select {
            option: "swe".into(),
        };
        let doc = act(&live, country, &pick).unwrap();
        let live = doc.live.clone().unwrap();
        let wrong = Action::Select {
            option: "Peru".into(),
        };
        let err = act(&live, country, &wrong).unwrap_err().to_string();
        assert!(err.contains("Norway, Sweden"), "{err}");

        let pin = control_id(&doc, "password");
        let doc = act(
            &live,
            pin,
            &Action::Type {
                text: "1234".into(),
                submit: false,
            },
        )
        .unwrap();
        let live = doc.live.clone().unwrap();
        let checkbox = control_id(&doc, "checkbox");
        let doc = act(&live, checkbox, &Action::Click).unwrap();
        let body = doc.ax.as_ref().unwrap().page(None).body;
        assert!(
            body.contains("⟦Country: Sweden ▾⟧") && body.contains("☑ Extra"),
            "{body}"
        );
        assert!(!body.contains("1234"), "{body}");

        // Enter submits the form: a navigation with the values in the URL.
        let live = doc.live.clone().unwrap();
        let field = control_id(&doc, "textbox");
        let submit = Action::Type {
            text: "tea".into(),
            submit: true,
        };
        let doc = act(&live, field, &submit).unwrap();
        shutdown();
        let _ = std::fs::remove_file(&path);
        let url = doc.url.unwrap();
        assert!(
            url.contains("q=tea") && url.contains("c=Sweden") && url.contains("x=on"),
            "{url}"
        );
    }
}
