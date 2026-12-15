# Vefr

**The web, without the window.**

Vefr (Old Norse for *web* or *fabric*) is a terminal-first web browser. It doesn't
squeeze a graphical page into a grid of characters. It works out what a page
*means* (its article, headings, links and forms) and shows that the way a
terminal shows things best.

> **Status: early.** Vefr does one thing today: `vefr read`, which turns a web
> page into clean Markdown or styled terminal text. The interactive browser is
> on the [roadmap](docs/ROADMAP.md).

## Install

Needs a recent stable Rust toolchain (Rust 1.88 or newer).

```sh
cargo install --git https://github.com/vardirhq/vefr
```

Or from a checkout:

```sh
cargo build --release
./target/release/vefr --help
```

## Usage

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
| `--styled`        | Print styled terminal output even when piped (for example into `less -R`).       |
| `--full`          | Skip article extraction and convert the whole page.                              |
| `-w, --width <N>` | Wrap styled output at `N` columns. Defaults to terminal width, capped at 100.    |
| `--base <URL>`    | Base URL for resolving relative links when reading a file or stdin.              |

The output starts with the page title, then a line with the byline, site name
and source URL (when known), then the content.

## How it works

1. **Load**: fetch over HTTPS (following HTTP and `<meta refresh>` redirects),
   or read a file or stdin.
2. **Extract**: a Readability port ([`dom_smoothie`]) finds the main content.
   If it can't, or with `--full`, the whole page is cleaned up and used instead.
3. **Convert**: [`htmd`] turns HTML into Markdown.
4. **Render**: Markdown is printed as is, or styled for the terminal with
   [`termimad`].

No JavaScript runs. Pages that build their content in the browser (many single-page
apps) will come out empty or thin for now. See the
[roadmap](docs/ROADMAP.md) for the Chromium-backed path that fixes this.

More detail: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Development

```sh
cargo test
cargo clippy
cargo run -- read https://example.com
```

## License

Not yet chosen.

[`dom_smoothie`]: https://crates.io/crates/dom_smoothie
[`htmd`]: https://crates.io/crates/htmd
[`termimad`]: https://crates.io/crates/termimad
