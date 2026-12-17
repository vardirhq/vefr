# Roadmap

Each stage should be useful by itself.

## 0.1: `vefr read` ✅

- [x] Fetch URLs, local files and stdin
- [x] Readability extraction, with a whole-page fallback (`--full`)
- [x] Markdown output; styled terminal output when interactive
- [x] Meta-refresh redirects, absolute links in full mode
- [ ] Inline image references as terminal images (Kitty / Sixel / Unicode blocks)
- [ ] Pager when output is taller than the terminal
- [x] `--json` output (title, metadata, Markdown, links) for scripts and agents
- [x] `vefr mcp`: MCP server so AI agents can browse (`open`, `follow`, `section`, `more`, `find`, `back`)
- [x] Outlines for long pages, size-capped parts, `urls=false` ([benchmark](benchmarks/2026-12-agent-browsing.md))

## 0.2: interactive reader (Ratatui) ✅

- [x] Scrollable view with vim keys (`j`/`k`, `d`/`u`, `gg`/`G`)
- [x] Search with `/`, `n`, `N`
- [x] Link hints: `f` labels visible links; typing a label follows it
- [x] Back/forward history (in memory), reload
- [x] Open/edit URL prompt (`o` / `O`)
- [x] Toggle reader and full-page view without refetching
- [x] Load pages in the background; `Esc` cancels
- [x] Highlight search matches
- [x] Same-page anchors (`#section` links), also when opening a URL with a fragment
- [x] Mouse: wheel scrolling and clickable links
- [x] Persistent history and bookmarks in SQLite (`B`, `gh`, `gb`, `vefr history`, `vefr bookmarks`)
- [x] Tabs (`t`, `x`, `gt`/`gT`, `F`, middle-click, tab bar, `vefr url1 url2`)

## 0.3: the heavy path (headless Chromium over CDP)

- [x] Launch and manage headless Chromium (`--js`, `J`, MCP `js=true`)
- [x] Render the accessibility tree as widgets (`--ax`, `A`, MCP `mode: "ax"`; see [ARCHITECTURE.md](ARCHITECTURE.md))
- [x] Forms: clicking, typing, choosing, submitting (MCP `click`, `type`, `select`)
- [x] Cookies and persistent sessions (stay logged in: `vefr logins`, `--private`, `vefr mcp --logins`)
- [x] Detect when a page needs JavaScript and suggest the heavy path

## Releases

- [x] v0.3.0: binaries for Linux, macOS and Windows from a tag, crates.io,
  `cargo binstall`, a Homebrew formula ([RELEASING.md](RELEASING.md))
- [x] A second benchmark: interactive tasks (search, forms, multi-step flows)
  ([write-up](benchmarks/2026-12-interactive-tasks.md))

## Later, maybe

- Send saved cookies on the fast path too (logins without `--js`)

- Command palette (`:`)
- Pipe the selection or page into a shell command
- Per-site preferences (always reader mode, always JavaScript, ...)
- TOML config and custom keybindings
- Workspaces and saved sessions

## Not planned

- **Pixel-faithful "visual mode".** [Carbonyl](https://github.com/fathyb/carbonyl)
  already does this well.
- **Our own layout or rendering engine.**
