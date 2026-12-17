# Changelog

All notable changes to Vefr. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/) (before 1.0, minor versions may
change behaviour).

## [Unreleased]

## [0.3.0] - 2026-12-17

The heavy path: pages that need JavaScript, forms, and logins, through
headless Chrome or Chromium. This is the first published release.

### Added

- `--js`, `J` in the reader, and `js: true` over MCP: render pages with
  headless Chrome/Chromium so JavaScript runs. Vefr notices empty app shells
  and suggests it, instead of starting a browser on its own.
- The accessibility view (`--ax`, `A`, MCP `mode: "ax"`): the whole page as
  the browser's accessibility tree, with buttons `⟨…⟩`, fields `⟦…⟧`,
  drop-downs, checkboxes and radio buttons shown as widgets.
- Forms: click, type, choose and submit, in the reader (`f` and a control's
  hint; `Alt-Enter` submits) and over MCP (`click`, `type`, `select`).
- Saved logins: browser cookies are kept between runs and shared between
  vefr processes. `vefr logins` lists and forgets them; `--private` runs
  without them; `vefr mcp --logins` lets an agent use them.
- Browser discovery on Windows and for Chromium and Edge on macOS.
- Release binaries for Linux, macOS and Windows; `cargo install vefr`,
  `cargo binstall vefr` and a Homebrew formula.

### Fixed

- Closing the terminal (or Ctrl-C, or `kill`) while Chrome was running left
  the browser behind.
- The "built by JavaScript" hint no longer fires for tiny pages with an
  analytics script, such as example.com.

### Fixed

Found by the second agent benchmark
([write-up](https://github.com/vardirhq/vefr/blob/main/docs/benchmarks/2026-12-interactive-tasks.md)).

- Typing into a search that only changes the URL (`history.pushState`, as in
  rustdoc) no longer waits 20 s for a page load that never comes.
- Accessibility view: links placed straight inside a list (rustdoc's search
  results) are list items with working links, not plain text.
- Accessibility view: numbers in table cells and headings no longer get a
  stray backslash (`2\.9.3`).
- MCP `find` also matches text inside links (`fn wrap` in `fn [wrap][20]`).
- MCP `follow` keeps the current page's `urls` setting.

## [0.2.0]

The interactive reader. Not published as a release.

### Added

- `vefr <url>`: a keyboard-driven reader with Vimium-style link hints,
  search with highlighting, `#anchors`, mouse support, and background loading.
- Tabs (`t`, `x`, `gt`/`gT`).
- History and bookmarks in SQLite, with built-in pages (`gh`, `gb`) and the
  `vefr history` and `vefr bookmarks` commands.
- `vefr read --json` and `vefr mcp`, an MCP server for AI agents, with
  outlines and size-capped parts for long pages.
- An agent browsing benchmark (see `docs/benchmarks`).

## [0.1.0]

The converter. Not published as a release.

### Added

- `vefr read <url>`: fetch a page, extract the article with readability, and
  print it as Markdown or styled terminal text.

[Unreleased]: https://github.com/vardirhq/vefr/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/vardirhq/vefr/releases/tag/v0.3.0
