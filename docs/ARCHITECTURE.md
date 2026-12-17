# Architecture

## Today: the light path

Both commands share one pipeline and differ only at the end:

```
target ──► source::load ──► reader::extract ──► render::to_markdown ──► stdout
           (URL/file/stdin)  (readability or      (title, meta line,     (Markdown, or
                              whole-page cleanup)  body)                  ANSI-styled lines)
                                                         │
                                                         └──► layout::layout ──► tui (Ratatui)
                                                              (wrapped lines +    `vefr [url]`
                                                               link positions)
```

| Module          | Responsibility                                                                                     |
| --------------- | -------------------------------------------------------------------------------------------------- |
| `src/main.rs`   | CLI (clap). Chooses Markdown or styled output, depending on flags and whether stdout is a terminal. |
| `src/source.rs` | Loads HTML: `reqwest` (rustls, gzip/brotli, charset detection), files, stdin. Follows `<meta refresh>` up to 5 hops. |
| `src/reader.rs` | `extract()` produces a `Page`. Reader mode uses `dom_smoothie`. Full mode removes `<head>`, scripts and empty links, and makes links absolute. |
| `src/render.rs` | Builds the Markdown document; turns laid-out lines into ANSI text for styled `vefr read`. Removes a duplicated title heading. |
| `src/layout.rs` | Lays out Markdown as wrapped, styled Ratatui `Line`s for a given width, and records each link's line and column. Re-run when the terminal is resized. |
| `src/store.rs`  | SQLite history, bookmarks and saved cookies (`rusqlite`, bundled SQLite), and the Markdown for the built-in list pages. |
| `src/links.rs`  | Numbered links: rewrites Markdown links as `[text][n]` (same URL, same number) using pulldown-cmark source offsets, and lists them. |
| `src/mcp.rs`    | `vefr mcp`: newline-delimited JSON-RPC 2.0 over stdio (MCP). Tools `open`, `follow`, `more`, `find`, `back` over a per-session page history. |
| `src/chrome.rs` | The heavy path: a small CDP client for headless Chrome (see [Two engines](#two-engines)). |
| `src/ax.rs`     | The accessibility view: parses `Accessibility.getFullAXTree` and renders it as Markdown, with form controls as `vefr:control/<kind>/<id>` links. |
| `src/tui.rs`    | The interactive reader: history, scrolling, link hints, prompts, search, reader/full toggle.        |

Design choices:

- **Markdown is the internal format.** Every output, styled terminal text
  included, is rendered from the same Markdown, so `vefr read url > file.md`
  gives exactly what you saw on screen.
- **Piping changes the default.** Interactive use gets styling, while scripts and
  redirects get plain Markdown, like `ls` and `git` do.
- **Our own layout for the TUI.** Link hints need to know exactly where each
  link lands after wrapping, and an off-the-shelf Markdown renderer doesn't
  expose that. `layout.rs` is small and only covers what `htmd` produces.
- **Loads run on a worker thread.** Each load gets an id and sends its result
  back over a channel. The UI only accepts the result whose id matches the
  load in flight, so cancelling (`Esc`) or starting another load makes older
  results stale; they're dropped when they arrive. The event loop polls input
  every 80 ms to animate the spinner and collect results.
- **Anchors are found by text.** Markdown conversion drops element ids, so to
  follow `#x` Vefr finds the element with `id="x"` (or `<a name="x">`, or the
  element after an empty anchor) in the stored HTML, takes the start of its
  text, and scrolls to the first laid-out line that contains it.
- **Links know their full extent.** `layout.rs` records every on-screen piece
  of every link (`LinkArea`), including pieces wrapped onto later lines, so a
  mouse click anywhere on a link follows it.
- **Built-in pages are just Markdown.** `vefr:history` and `vefr:bookmarks` are
  generated as Markdown link lists and shown as normal history entries, so
  hints, search, mouse and back/forward work on them with no extra code. `R`
  regenerates them. They're never recorded in history or bookmarked.
- **Persistence is optional.** The store is opened once at start-up. If that
  fails, the reader shows why in the status bar and carries on without it.
- **Tabs swap state in and out.** `App`'s own fields hold the active tab
  (history, scroll, layout, search, load in flight); the other tabs wait as
  `TabState`s and `swap_active` exchanges them on switch, so the rest of the
  reader only ever deals with "the current tab". A load that finishes in a
  background tab briefly swaps that tab in to apply its result.
- **History keeps the HTML.** Each history entry stores the fetched document,
  so back/forward and the reader/full toggle never refetch. `R` reloads.
- **One renderer.** Styled `vefr read` output and the interactive reader use
  the same layout, so they look the same.
- **Tidy before converting.** `reader::tidy` runs on the HTML of both views:
  it drops what a browser wouldn't show (hidden elements, dialogs, SVG icons,
  images without alt text) and what would come out as noise (empty links,
  empty list items such as ad slots), and flattens links wrapping block
  elements, which would otherwise run their pieces together
  ("kl. 17:38Tripletex").
- **Agents get the same pipeline as people.** `vefr mcp` and `--json` reuse
  extraction and tidying, then number the links. Agent output puts link URLs
  in one list after the text, so a page full of long URLs costs fewer tokens.
  Every response is fitted to a budget with its link list included
  (~20,000 characters per part; parts end at line breaks and shrink on
  link-dense text). Pages that would cost more than 8,000 characters open as
  an outline of Markdown headings (each spanning to the next heading of the
  same or higher level) plus the opening; `section` reads one, `find`
  searches the whole page. These came out of the
  [agent browsing benchmark](benchmarks/2026-12-agent-browsing.md).
- **The MCP server is hand-written.** It's ~150 lines over `serde_json`
  (initialize, ping, tools/list, tools/call), with no SDK and no async
  runtime. The page loader is injected, so tests run a full browsing session
  against fake pages.
- **Agents can only reach the web.** `vefr mcp` refuses anything but
  `http(s)` URLs and bare hosts: no `file://`, no paths, no stdin.
- **Fall back instead of failing.** If readability can't find an article, Vefr
  converts the whole page and doesn't error.

## Two engines

A full headless browser costs hundreds of MB per instance, and most reading
doesn't need one. So Vefr will keep two paths:

- **Light path** (today): plain HTTP and HTML parsing, no JavaScript. Fast and
  small. Enough for docs, articles, blogs and forums.
- **Heavy path** (`--js`, `J`, `js=true`): headless Chrome/Chromium driven
  over the Chrome DevTools Protocol by `src/chrome.rs`, a small CDP client
  over a blocking websocket (`tungstenite`), with no async runtime and no
  automation framework. One browser is launched on first use
  (`--remote-debugging-port=0`, temporary profile, `--no-sandbox` only when
  running as root) and shared. Each page gets its own target: navigate, wait
  for `load`, then wait until `innerText` stops changing (up to 5 s), take
  `outerHTML`, and close the target. The HTML then goes through the same
  extraction and tidying as the light path. `chrome::shutdown()` runs on
  every exit path, and a signal handler (`ctrlc`, with SIGTERM and SIGHUP)
  kills the browser on Ctrl-C, `kill` or a closed terminal, so no browser
  processes or profiles are left behind.
- **Detection, not auto-switching.** When the light path returns almost no
  text from a page that has scripts (`looks_script_rendered`), Vefr says so
  instead of silently starting a browser: the user or agent decides whether
  it's worth the cost.

## The accessibility view: the tree, not the DOM

Modern markup is mostly anonymous `<div>`s, so turning the DOM into terminal
widgets means a lot of guesswork. Browsers already compute a semantic view of
every page for screen readers: the **accessibility tree**, made of nodes with
roles (`button`, `link`, `textbox`, `heading`, `table`, `checkbox`), names and
states. CDP exposes it through the `Accessibility` domain
(`Accessibility.getFullAXTree`).

With `--ax` (`A`, `mode: "ax"`), `src/chrome.rs` fetches that tree after the
page settles, and `src/ax.rs` renders it. Rather than build a second renderer,
it renders to **Markdown**, so the reader, styled output, `--json` and MCP all
work unchanged:

| AX role                                  | Markdown                                         |
| ---------------------------------------- | ------------------------------------------------ |
| `heading` (with `level`)                 | `#` heading; links inside are kept               |
| `paragraph`, `generic` and other containers | Paragraphs: runs of inline content between blocks |
| `StaticText`, `LineBreak`                | Text (escaped), hard breaks                      |
| `link` (with `url`)                      | `[name](url)`                                    |
| `list` / `listitem` (`ListMarker`)       | `-` or `1.` items, nested by indent              |
| `table`, `row`, `cell`, `columnheader`   | GFM table                                        |
| `LayoutTable*`                           | Not a table: cells flow as text                  |
| button, field, checkbox, radio, …        | A link to `vefr:control/<role>/<backendDOMNodeId>` whose text looks like a widget (`⟨Send⟩`, `⟦Name: Bob⟧`, `☑ Remember`) |

Details that matter on real pages:

- **Ignored nodes are transparent.** `<span>`, `<b>` and most wrappers are
  `ignored` in the tree; their children are rendered in their place. Hidden
  content (`display: none`, `aria-hidden`) has no unignored descendants, so
  nothing leaks out.
- **Preformatted text.** The tree collapses whitespace everywhere except
  `<pre>`, so a run of text containing a newline becomes a fenced code block.
- **No duplicate labels.** A visible label right before a control that has the
  same name ("Password ⟦Password⟧") is dropped; inside `<label>`, the text is
  skipped in favour of the control's name.
- **Controls are links.** That gives them hints, mouse clicks and numbering
  for free. The layout gives `vefr:control/` links their own style, the
  reader and MCP intercept them before navigating, and plain Markdown output
  unwraps them to text.

### Forms: live pages

A page rendered for the accessibility view isn't closed: it stays open in
Chrome as a **live page**, and `Document.live` holds a `Live { id,
generation }` handle. `chrome::act(live, node, action)` uses a control by its
backend DOM node id (the `<id>` in `vefr:control/<kind>/<id>`):

| Action   | CDP                                                                 |
| -------- | ------------------------------------------------------------------- |
| `Click`  | `DOM.scrollIntoViewIfNeeded`, `DOM.getBoxModel`, then `Input.dispatchMouseEvent` (moved, pressed, released) at the centre of the border box. With no box (a visually hidden input behind a styled label), `element.click()` instead. |
| `Type`   | `DOM.resolveNode`, then `Runtime.callFunctionOn` to focus and select the contents, `Input.insertText` (or clear), a `change` event, and with `submit` an Enter key press (`Input.dispatchKeyEvent`). |
| `Select` | For a native `<select>`, set the option whose text matches (exact, value, prefix, then substring) and fire `input` and `change`; the error lists the options when none match. For anything else (an ARIA combo box), type instead. |

Then it waits: if the main frame starts loading within 500 ms
(`Page.frameStartedLoading`, `Page.frameRequestedNavigation`), it waits for
`load` and settles as for a new page; otherwise it settles for at most 3 s.
Finally it takes a new snapshot: HTML, URL and tree.

- **Generations, not guesses.** Every action bumps the live page's
  generation. Acting through an older snapshot (a page you went back to) is
  refused with "reload it" instead of clicking whatever is at that node now.
- **Events are buffered.** Command replies and events share one websocket;
  events that arrive while waiting for a reply are kept (up to 1,000), so a
  navigation that starts before `Input.dispatchMouseEvent` replies isn't missed.
- **Bounded.** At most six live pages stay open; the least recently used is
  closed. The browser is only replaced when the connection itself fails, not
  when a page or an action errors.
- **Passwords.** The tree masks password values but doesn't mark the fields,
  so the snapshot also asks `DOM.querySelectorAll('input[type=password]')`
  for their backend ids. Those controls get the kind `password`: the reader
  masks typing, and values are never shown.
- **The window is desktop-sized** (`--window-size=1280,1000`): at Chrome's
  headless default of 800×600, sites such as Wikipedia hide their search box.

The reader runs actions on a worker thread like page loads. The result
replaces the current entry (keeping the scroll position) when the URL didn't
change, and is pushed as a new entry when it did. MCP does the same with its
history.

### Saved logins: cookies in SQLite, not a Chrome profile

The obvious way to stay logged in is a persistent `--user-data-dir`. But
Chrome allows one running instance per profile: a second vefr (an MCP server
while the reader is open) would hand its window to the first Chrome and
exit. So the profile stays temporary, and cookies live in the `cookies`
table of `vefr.db`, as the JSON objects CDP returns, keyed by name, domain
and path:

- **Loading.** When the browser starts with saved logins on
  (`chrome::use_saved_logins`), `Storage.setCookies` gets every unexpired
  saved cookie (falling back to one at a time if the batch is rejected).
  Partitioned cookies are skipped: they're tied to one embedding site, and
  logins don't use them.
- **Saving.** After every page, every action and at shutdown,
  `Storage.getCookies` gives the browser's cookies; they're upserted. Saving
  is best-effort: a busy database never fails a page load.
- **Forgetting.** Each process remembers which cookies it saw at its last
  save. One that has gone since (a logout, an expiry) is deleted from the
  table. Cookies other processes saved are never touched, so processes
  running at once merge instead of overwriting each other.
- **Who uses them.** The reader and `vefr read` by default (`--private` to
  opt out); `vefr mcp` only with `--logins`, because an agent with your
  cookies acts as you.
- **The file** is set to mode 600 on open, and SQLite waits up to 3 s for a
  lock, since several processes share it.

A side effect: sites with good accessibility will look good in Vefr, and sites
without it won't.
