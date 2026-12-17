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
| `src/store.rs`  | SQLite history and bookmarks (`rusqlite`, bundled SQLite), and the Markdown for the built-in list pages. |
| `src/links.rs`  | Numbered links: rewrites Markdown links as `[text][n]` (same URL, same number) using pulldown-cmark source offsets, and lists them. |
| `src/mcp.rs`    | `vefr mcp`: newline-delimited JSON-RPC 2.0 over stdio (MCP). Tools `open`, `follow`, `more`, `find`, `back` over a per-session page history. |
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
  every exit path, so no browser processes are left behind.
- **Detection, not auto-switching.** When the light path returns almost no
  text from a page that has scripts (`looks_script_rendered`), Vefr says so
  instead of silently starting a browser: the user or agent decides whether
  it's worth the cost.

## Planned: render the accessibility tree, not the DOM

Modern markup is mostly anonymous `<div>`s, so turning the DOM into terminal
widgets means a lot of guesswork. Browsers already compute a semantic view of
every page for screen readers: the **accessibility tree**, made of nodes with
roles (`button`, `link`, `textbox`, `heading`, `table`, `checkbox`), names and
states. CDP exposes it through the `Accessibility` domain
(`Accessibility.getFullAXTree`).

The heavy path will render that tree directly as Ratatui widgets:

| AX role                      | Terminal widget                                  |
| ---------------------------- | ------------------------------------------------ |
| `heading`                    | Styled heading line                              |
| `link`                       | Hint-labelled link (Vimium-style `f` to follow)  |
| `button`                     | `[ Label ]`, activatable                          |
| `textbox` / `searchbox`      | Inline input field                               |
| `checkbox` / `radio`         | `[x]` / `(•)`                                    |
| `table`, `row`, `cell`       | Ratatui `Table`                                  |
| `list`, `listitem`           | Bulleted list                                    |
| `img` with a name            | Alt text, or an inline image (Kitty/Sixel)       |

Actions go back through CDP (`DOM.focus`, `Input.dispatchKeyEvent`, clicks on
the node's backend ID), and a re-fetched tree updates the view as the page
changes.

A side effect: sites with good accessibility will look good in Vefr, and sites
without it won't.
