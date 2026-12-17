# Vefr

**The web, without the window.**

Vefr (Old Norse for *web* or *fabric*) is a terminal-first web browser. It doesn't
squeeze a graphical page into a grid of characters. It works out what a page
*means* (its article, headings, links and forms) and shows that the way a
terminal shows things best.

> **Status: early.** Vefr has a keyboard-driven reader (`vefr <url>`), a
> converter that turns pages into Markdown (`vefr read <url>`), and an MCP
> server for AI agents (`vefr mcp`). Pages are fetched without JavaScript by
> default; `--js` renders them in headless Chrome, and `--ax` shows a page as
> the browser's accessibility tree, form controls included. See the
> [roadmap](docs/ROADMAP.md).

## Install

**Prebuilt binaries** for Linux (x86_64, arm64; static, no dependencies),
macOS (Intel, Apple silicon) and Windows (x86_64) are on the
[releases page](https://github.com/vardirhq/vefr/releases). Unpack the archive
and put `vefr` on your `PATH`.

**Homebrew** (macOS and Linux):

```sh
brew install vardirhq/tap/vefr
```

**Cargo:**

```sh
cargo binstall vefr    # downloads the release binary
cargo install vefr     # builds from source (Rust 1.88 or newer)
```

Or build from a checkout with `cargo build --release`.

Pages that need JavaScript (`--js`, `--ax`, forms, logins) also need Chrome,
Chromium or Edge. Vefr finds them on your `PATH` and in the usual install
locations on macOS and Windows; set `VEFR_CHROME` to use another one.
Everything else works without a browser.

## Usage

### Browse

```sh
vefr https://blog.rust-lang.org/      # open the interactive reader
vefr news.ycombinator.com --full      # start in full-page view
vefr lobste.rs news.ycombinator.com   # one tab per URL
vefr                                  # start empty; press `o` to open a URL
```

| Key                         | Action                                             |
| --------------------------- | -------------------------------------------------- |
| `j` / `k`, `↓` / `↑`        | Scroll one line                                    |
| `d` / `u` (or `Ctrl-d/u`)   | Scroll half a page                                 |
| `Space` / `b`, `PgDn`/`PgUp`| Scroll a full page                                 |
| `gg` / `G`, `Home` / `End`  | Top / bottom                                       |
| `f`                         | Label visible links; type a label to follow it     |
| `F`                         | Same, but open the link in a new background tab    |
| `t` / `x`                   | New tab (starts at the URL prompt) / close tab     |
| `gt` / `gT`, `Tab` / `Shift-Tab` | Next / previous tab                           |
| `H` / `L`, `←` / `→`, `Backspace` | Back / forward                               |
| `o` / `O`                   | Open a URL / edit the current URL                  |
| `/`, then `n` / `N`         | Search (matches are highlighted); next / previous  |
| `B`                         | Bookmark this page, or remove its bookmark (★ in the title bar) |
| `gh` / `gb`                 | Open history / bookmarks                           |
| `J`                         | Reload the page with JavaScript on or off (headless Chrome) |
| `A`                         | Accessibility view on or off: the whole page with buttons, fields and checkboxes |
| `f`, then a control's hint  | In the accessibility view: click a button or checkbox, fill in a field (`Enter`; `Alt-Enter` also submits), or pick an option |
| `r`                         | Switch between reader view and full page (no refetch) |
| `R`                         | Reload                                             |
| `?`                         | Show key summary                                   |
| `q`, `Ctrl-c`               | Quit                                               |
| `Esc`                       | Cancel a page load, prompt or link hints           |
| Mouse wheel / click         | Scroll / follow the link under the pointer         |
| Middle-click                | Open a link in a new tab; on the tab bar, close the tab |

Links to `#sections` jump to that part of the page, including when you open a
URL that ends in one. The mouse is captured for scrolling and clicking, so to
select text hold Shift (Option on macOS) while dragging.

Every page you open is saved to your history. History and bookmarks are
ordinary pages inside the reader (`vefr:history`, `vefr:bookmarks`), so link
hints, search and the mouse all work there.

With more than one tab open, a tab bar appears at the top; click a tab to
switch to it. Each tab has its own history, scroll position and search.

Pages load in the background: you can keep reading, and a spinner in the
status bar shows progress until the new page arrives.

When stdout isn't a terminal, `vefr <url>` prints Markdown like
`vefr read --markdown`, so `vefr example.com > page.md` works.

### Read and convert

```sh
# Read an article in the terminal
vefr read https://blog.rust-lang.org/2024/11/28/Rust-1.83.0.html

# Save a page as Markdown (piped output is Markdown automatically)
vefr read https://example.com/post > post.md

# Bare hosts work; https is assumed
vefr read example.com

# Convert the whole page, not just the main content
vefr read news.ycombinator.com --full

# Read local HTML, or HTML from stdin
vefr read saved-page.html
curl -s https://example.com | vefr read - --base https://example.com
```

### `vefr read` options

| Option            | What it does                                                                     |
| ----------------- | -------------------------------------------------------------------------------- |
| `<target>`        | A URL, a bare host (`example.com`), a local HTML file, or `-` for stdin.          |
| `-m, --markdown`  | Print Markdown. This is the default when stdout isn't a terminal.                |
| `--json`          | Print JSON: url, title, byline, site name, Markdown and numbered links.          |
| `--styled`        | Print styled terminal output even when piped (for example into `less -R`).       |
| `--full`          | Skip article extraction and convert the whole page.                              |
| `--js`            | Render the page in headless Chrome/Chromium first, so JavaScript runs.           |
| `--ax`            | Show the whole page from the browser's accessibility tree, with form controls. Implies `--js`. |
| `-w, --width <N>` | Wrap styled output at `N` columns. Defaults to terminal width, capped at 100.    |
| `--base <URL>`    | Base URL for resolving relative links when reading a file or stdin.              |

The output starts with the page title, then a line with the byline, site name
and source URL (when known), then the content.

### For AI agents

Web pages are mostly markup. Vefr hands a model just the content: a VG news
article is 242 KB of HTML and 2.5 KB through `vefr read`.

**JSON output** for scripts and tools:

```sh
vefr read --json https://example.com/post
```

```json
{
  "url": "https://example.com/post",
  "title": "…", "byline": "…", "site_name": "…",
  "markdown": "…",
  "links": [{ "id": 1, "text": "the docs", "url": "https://…" }]
}
```

**MCP server**: `vefr mcp` speaks the [Model Context Protocol](https://modelcontextprotocol.io)
on stdin/stdout and gives an agent a small text browser:

| Tool     | What it does                                                                 |
| -------- | ---------------------------------------------------------------------------- |
| `open`    | Open a URL (`mode`: `reader`, the default, `full`, or `ax`; `js: true` to run JavaScript) and return it as Markdown |
| `follow`  | Open link `[n]` from the current page                                       |
| `section` | Read section `n` from a long page's outline                                 |
| `more`    | Next part of the page (parts are at most ~20,000 characters, links included) |
| `find`    | Search the whole current page; matching lines with context                  |
| `click`   | Click control `[n]` (button, checkbox, radio button, tab) on a page opened with `mode: "ax"` |
| `type`    | Replace the text in field `[n]`; `submit: true` presses Enter afterwards     |
| `select`  | Pick an option in drop-down `[n]` by its text (the link list shows the options) |
| `back`    | Return to the previous page                                                 |

Pages show links as `[text][n]` with the URLs listed once after the text, so
long URLs aren't repeated inline and the agent can follow a link by its number.
Pass `urls: false` to `open` or `follow` to leave the URL list out entirely,
which helps on link-heavy listings. Pages that would cost more than 8,000
characters open as an **outline** of numbered sections plus the opening text,
so the agent reads only the section it needs.
Only `http`/`https` URLs can be opened (no local files). Agent browsing isn't
saved to your history.

Add it to Claude Code:

```sh
claude mcp add vefr -- vefr mcp
```

Or to any MCP client that takes a JSON config (Claude Desktop, …):

```json
{ "mcpServers": { "vefr": { "command": "vefr", "args": ["mcp"] } } }
```

The agent's browser starts with no cookies. To let it use the sites you're
logged in to in Vefr (and keep logins it makes), run `vefr mcp --logins`
instead. It then acts as you on those sites, so only do that for agents you
trust with your accounts.

#### Benchmark

Claude answered six questions twice: with its usual web-fetch tool, and with
`vefr mcp`. The questions were registered in advance and every answer was
checked against the page source.
[Full write-up](docs/benchmarks/2026-12-agent-browsing.md).

|                                  | Usual web-fetch tool | Vefr          |
| -------------------------------- | -------------------- | ------------- |
| Correct answers                  | 5 / 6                | 5 / 6         |
| Text entering the agent's context | ~5.7k chars         | 34k chars     |
| Hidden model tokens spent        | 96,625               | 0             |
| Total wall time                  | ~50 s                | ~4 s          |

Both missed the one page that needs JavaScript. Since then, `js=true` has been
added, and Vefr answers that question too (6/6; 4 calls, 2.6k characters,
1.9 s). The usual tool shows the agent
less text because a second model reads each page and summarizes it, which
costs about 10× more tokens overall and leaves the agent with no way to check
the summary against the page. Vefr gives the page text itself, about 12×
faster. The first round found three Vefr problems (oversized parts, no way to
skip to the relevant section, link-heavy listings). They were fixed before the
second round, which cut Vefr's text from 77k to 34k characters.

A second round tested doing things: site searches, a login, "Load more", a
two-step order form. Vefr typed and clicked its way through all six (6/6,
19 s in total). The usual tool can't type or click, so it went around the
pages instead, through APIs and hand-made `curl` requests (6/6, 37 s and
82k hidden tokens on the public pages). On the benchmark's simple local
forms, `curl` used less text. The bugs Vefr hit there are fixed.
[Write-up](docs/benchmarks/2026-12-interactive-tasks.md).

### Pages that need JavaScript

Most pages work without JavaScript, and that's fast and light. Some pages
(single-page apps such as crates.io) are empty until their scripts run. For
those, Vefr can render the page in headless Chrome or Chromium:

```sh
vefr read --js https://crates.io/crates/ratatui
vefr --js https://crates.io/crates/ratatui     # or press J on any page
```

When a page comes back as an empty shell, Vefr says so: `vefr read` prints a
hint on stderr, the reader shows "press J", and `vefr mcp` tells the agent to
retry with `js=true`. Pages rendered this way show `[JS]` in the title bar,
and links you follow from them are rendered the same way.

Vefr uses `$VEFR_CHROME` if set, otherwise the first of `chromium`,
`chromium-browser`, `google-chrome`, `google-chrome-stable`, `chrome` or
`microsoft-edge` on your `PATH` (and Chrome's usual location on macOS). The
browser starts on first use with a temporary profile and is shut down when
Vefr exits, including on Ctrl-C, `kill`, or a closed terminal.

### The accessibility view

Browsers keep a second description of every page for screen readers: the
accessibility tree. It lists what each thing *is* (heading, link, button, text
field, checkbox) with its name and state, and leaves out what's hidden.
`--ax` (or `A` in the reader, or `mode: "ax"` over MCP) renders the page from
that tree, with JavaScript, so form controls show up as widgets:

```text
$ vefr read --ax github.com/login
# Sign in to GitHub · GitHub

⟦Username or email address⟧

⟦Password⟧ Forgot password?

⟨Sign in⟩
```

| Control                     | Shown as                         |
| --------------------------- | -------------------------------- |
| Button, tab, menu item      | `⟨Sign in⟩`                      |
| Text or search field        | `⟦Name: Bob⟧` (label: value)     |
| Drop-down                   | `⟦Country: Norway ▾⟧`            |
| Checkbox, switch            | `☑ Remember me` / `☐ Remember me` |
| Radio button                | `◉ Small` / `○ Large`            |

The view always shows the whole page, so `r` doesn't apply; reader mode is
still the better choice for articles. The title bar shows `[AX]`.

#### Filling in forms

The page stays open in the browser, so its controls work. In the reader,
pick a control with `f` and its hint, or click it:

- **Buttons, checkboxes, radio buttons, tabs** are clicked.
- **Fields** open a prompt with the current text. `Enter` fills the field in;
  `Alt-Enter` fills it in and presses Enter, which submits most forms and
  search boxes. Password fields show `•` as you type, and their values are
  never shown on the page.
- **Drop-downs** list their options in the prompt. Type an option, or the
  start of one (`oo` picks Oolong).

The page updates in place, or becomes a new page if the form navigated. A
view you went back to (`H`) is out of date once the page has changed, and
vefr says so instead of acting on the wrong page: press `R` to reload it.

Over MCP, controls are numbered like links and listed by kind, drop-downs with
their options:

```text
[4]: (search field)
[5]: (drop-down; options: Norway | Sweden)
[6]: (button)
```

Use them with `type` (`{"control": 4, "text": "terminal browsers", "submit": true}`),
`select` and `click`. Each returns the page afterwards.

Clicks are real mouse events at the middle of the element, and typing goes
through the browser's text input, so pages see the same events as from a
person. The six most recently used live pages stay open; older ones are
closed and need a reload.

### Staying logged in

Log in to a site once, in the reader or with `vefr read --ax`, and you stay
logged in: Vefr saves the browser's cookies when they change and loads them
the next time it starts Chrome. Logging out removes them again.

```sh
vefr logins                         # sites with saved logins: domain<TAB>cookies<TAB>expires
vefr logins --remove github.com     # forget one site (and its subdomains)
vefr logins --clear                 # forget them all
vefr --private https://example.com  # this run: no saved logins, nothing saved
```

- **Which commands use them:** the reader and `vefr read` use saved logins
  unless you pass `--private`. `vefr mcp` doesn't, unless you pass
  `--logins` (see [For AI agents](#for-ai-agents)).
- **Only with the browser:** they apply to pages rendered with `--js` or
  `--ax`. The fast path without JavaScript doesn't send cookies.
- **Session cookies are kept too:** cookies that a normal browser drops on
  exit stay until the site removes them, because many logins use them.
- **Where they're stored:** in `vefr.db` next to your history, readable only
  by you (mode 600), but not encrypted. Treat that file like a password store.
- **Several vefr processes at once** (the reader and an agent, say) share
  logins.

### History and bookmarks from the shell

```sh
vefr history              # recent pages: when<TAB>url<TAB>title
vefr history -n 10
vefr history --clear      # delete all history
vefr bookmarks            # list bookmarks, same format
vefr bookmarks --remove https://example.com/
```

The output is tab-separated, so it pipes into `cut`, `fzf` and friends:

```sh
vefr "$(vefr bookmarks | fzf | cut -f2)"
```

Data is stored in SQLite at `~/.local/share/vefr/vefr.db` on Linux
(`~/Library/Application Support/vefr/vefr.db` on macOS). Set `VEFR_DATA_DIR` to
use a different directory. If the database can't be opened, the reader still
works without history and bookmarks.

## How it works

Both modes share the same pipeline:

1. **Load**: fetch over HTTPS (following HTTP and `<meta refresh>` redirects),
   or read a file or stdin.
2. **Extract**: a Readability port ([`dom_smoothie`]) finds the main content.
   If it can't, or with `--full`, the whole page is cleaned up and used instead.
3. **Convert**: a tidy-up pass removes hidden elements (dialogs, `hidden`,
   `aria-hidden`), SVG icons, images without alt text, empty links and empty
   list items, and flattens links that wrap block elements (a timestamp and a
   headline, say) into one line of text. Then [`htmd`] turns the HTML into
   Markdown.
4. **Render**: the Markdown is printed as is, or laid out by Vefr's own
   renderer ([`pulldown-cmark`] → [Ratatui] lines). The interactive reader
   draws those lines, and knows where every link is on screen; styled
   `vefr read` output prints the same lines with ANSI escapes.

No JavaScript runs. Pages that build their content in the browser (many single-page
apps) will come out empty or thin for now. See the
[roadmap](docs/ROADMAP.md) for the Chromium-backed path that fixes this.

More detail: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Development

```sh
cargo test
cargo clippy
cargo run -- read https://example.com
cargo run -- https://example.com      # interactive
cargo test -- --ignored               # tests that need Chrome or Chromium
```

Publishing a release on GitHub builds and attaches the binaries; see
[docs/RELEASING.md](docs/RELEASING.md) and the [changelog](CHANGELOG.md).

## License

[MIT](LICENSE)

[`dom_smoothie`]: https://crates.io/crates/dom_smoothie
[`htmd`]: https://crates.io/crates/htmd
[`pulldown-cmark`]: https://crates.io/crates/pulldown-cmark
[Ratatui]: https://ratatui.rs
