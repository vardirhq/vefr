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

/// How long a page may take to load before we read what's there.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// After `load`, how long the page text must stay unchanged to count as settled.
const SETTLE: Duration = Duration::from_millis(400);
/// Longest we wait for the page to settle after `load`.
const SETTLE_MAX: Duration = Duration::from_secs(5);

static BROWSER: Mutex<Option<Browser>> = Mutex::new(None);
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
    if result.is_err() {
        // The browser may have died; start a fresh one next time.
        *slot = None;
    }
    result
}

/// Stop the shared browser, if one was started.
pub fn shutdown() {
    let mut slot = BROWSER.lock().unwrap_or_else(|e| e.into_inner());
    *slot = None;
}

/// Find a Chrome or Chromium binary: `$VEFR_CHROME`, then common names on
/// `PATH`, then the usual macOS install location.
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
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for name in NAMES {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mac = PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
    mac.is_file().then_some(mac)
}

struct Browser {
    ws: WebSocket<TcpStream>,
    next_id: u64,
}

impl Drop for Browser {
    fn drop(&mut self) {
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
            Ok(ws) => Ok(Browser { ws, next_id: 1 }),
            Err(e) => {
                kill_child();
                Err(e)
            }
        }
    }

    fn render(&mut self, url: &str, ax: bool) -> Result<Document> {
        let target = self.call(None, "Target.createTarget", json!({ "url": "about:blank" }))?;
        let target_id = target["targetId"]
            .as_str()
            .context("no targetId")?
            .to_owned();
        let result = self.render_in(&target_id, url, ax);
        let _ = self.call(None, "Target.closeTarget", json!({ "targetId": target_id }));
        result
    }

    fn render_in(&mut self, target_id: &str, url: &str, ax: bool) -> Result<Document> {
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

        // Wait for the load event (or give up waiting and use what's there).
        let deadline = Instant::now() + LOAD_TIMEOUT;
        self.wait_for_event(s, "Page.loadEventFired", deadline)?;

        // Many apps keep rendering after `load`: wait until the text stops changing.
        let settle_deadline = Instant::now() + SETTLE_MAX;
        let mut last = self.eval(s, "document.body ? document.body.innerText.length : 0")?;
        while Instant::now() < settle_deadline {
            std::thread::sleep(SETTLE);
            let now = self.eval(s, "document.body ? document.body.innerText.length : 0")?;
            if now == last && now != json!(0) {
                break;
            }
            last = now;
        }

        let html = self.eval(s, "document.documentElement.outerHTML")?;
        let final_url = self.eval(s, "location.href")?;
        let ax = if ax {
            let tree = self.call(s, "Accessibility.getFullAXTree", json!({}))?;
            Some(crate::ax::Tree::from_cdp(&tree)?)
        } else {
            None
        };
        Ok(Document {
            html: html.as_str().unwrap_or_default().to_owned(),
            url: Some(final_url.as_str().unwrap_or(url).to_owned()),
            ax,
        })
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
        self.ws
            .send(Message::text(msg.to_string()))
            .with_context(|| format!("sending {method}"))?;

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
        }
    }

    /// Wait for an event on `session`; returns `false` on timeout.
    fn wait_for_event(
        &mut self,
        session: Option<&str>,
        method: &str,
        deadline: Instant,
    ) -> Result<bool> {
        while let Some(msg) = self.next_message(deadline)? {
            if msg["method"] == json!(method) && msg["sessionId"].as_str() == session {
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
                Err(e) => bail!("browser connection lost: {e}"),
            }
        }
        Ok(None)
    }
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
    text_len < 200 && html.contains("<script")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_app_shells() {
        let shell =
            r#"<html><body><div id="app"></div><script src="/app.js"></script></body></html>"#;
        assert!(looks_script_rendered(shell, ""));
        assert!(!looks_script_rendered("<p>plain</p>", ""));
        let words = "word ".repeat(100);
        assert!(!looks_script_rendered(shell, &words));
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
}
