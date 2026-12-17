//! vefr — the web, without the window.

mod ax;
mod chrome;
mod layout;
mod links;
mod mcp;
mod reader;
mod render;
mod source;
mod store;
mod tui;

use std::io::{IsTerminal, Write};

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "vefr",
    version,
    about = "The web, without the window.",
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    browse: BrowseArgs,
}

/// `vefr [target]`: open the interactive reader.
#[derive(clap::Args)]
struct BrowseArgs {
    /// URLs or local HTML files, one tab each. Omit to start with an empty page.
    targets: Vec<String>,

    /// Start in full-page view instead of reader view.
    #[arg(long)]
    full: bool,

    /// Render pages with headless Chrome/Chromium so JavaScript runs.
    #[arg(long)]
    js: bool,

    /// Start in the accessibility view: the whole page as the browser's
    /// accessibility tree, with form controls. Implies --js.
    #[arg(long)]
    ax: bool,

    /// Don't use or save logins: start the browser with no cookies and keep
    /// none of the ones it gets.
    #[arg(long)]
    private: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Fetch a page and show its main content as readable text.
    Read(ReadArgs),
    /// List recently visited pages (newest first): `when<TAB>url<TAB>title`.
    History {
        /// How many pages to list.
        #[arg(short = 'n', long, default_value_t = 50)]
        limit: usize,
        /// Delete all history instead of listing it.
        #[arg(long)]
        clear: bool,
    },
    /// Run an MCP server on stdin/stdout, so AI agents can browse with Vefr.
    Mcp {
        /// Let the agent use your saved logins (and save new ones). Off by
        /// default: the agent's browser starts with no cookies.
        #[arg(long)]
        logins: bool,
    },
    /// List sites with saved logins (browser cookies): `domain<TAB>cookies<TAB>expires`.
    Logins {
        /// Forget the logins for this domain and its subdomains.
        #[arg(long, value_name = "DOMAIN", conflicts_with = "clear")]
        remove: Option<String>,
        /// Forget all saved logins.
        #[arg(long)]
        clear: bool,
    },
    /// List bookmarks (newest first): `when<TAB>url<TAB>title`.
    Bookmarks {
        /// Remove the bookmark for this URL instead of listing.
        #[arg(long, value_name = "URL")]
        remove: Option<String>,
    },
}

#[derive(clap::Args)]
struct ReadArgs {
    /// URL, local HTML file, or `-` for HTML on stdin.
    target: String,

    /// Print Markdown instead of styled terminal output.
    /// This is the default when stdout is not a terminal.
    #[arg(short, long)]
    markdown: bool,

    /// Force styled terminal output, even when piped.
    #[arg(long, conflicts_with = "markdown")]
    styled: bool,

    /// Print JSON: url, title, byline, site_name, markdown and numbered links.
    #[arg(long, conflicts_with_all = ["markdown", "styled", "width"])]
    json: bool,

    /// Convert the whole page instead of extracting the main content.
    #[arg(long)]
    full: bool,

    /// Render the page with headless Chrome/Chromium so JavaScript runs.
    /// Uses $VEFR_CHROME, or chromium / google-chrome on PATH.
    #[arg(long)]
    js: bool,

    /// Render the whole page from the browser's accessibility tree, showing
    /// buttons, fields and other form controls. Implies --js.
    #[arg(long, conflicts_with = "full")]
    ax: bool,

    /// Don't use or save logins: start the browser with no cookies and keep
    /// none of the ones it gets.
    #[arg(long)]
    private: bool,

    /// Wrap styled output at this many columns (default: terminal width, max 100).
    #[arg(short, long)]
    width: Option<usize>,

    /// Base URL for resolving relative links when reading a file or stdin.
    #[arg(long)]
    base: Option<String>,
}

fn main() {
    if let Err(err) = run(Cli::parse()) {
        // `vefr read url | head` closes the pipe early; that's not an error.
        let broken_pipe = err.chain().any(|e| {
            e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe)
        });
        if broken_pipe {
            std::process::exit(0);
        }
        eprintln!("vefr: {err:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Some(Command::Read(args)) => {
            chrome::use_saved_logins(!args.private);
            let result = read(args);
            chrome::shutdown();
            result
        }
        Some(Command::Mcp { logins }) => {
            chrome::use_saved_logins(logins);
            let result = mcp::serve();
            chrome::shutdown();
            result
        }
        Some(Command::History { limit, clear }) => {
            let store = store::Store::open()?;
            if clear {
                let n = store.clear_history()?;
                eprintln!("Deleted {n} history entries.");
                return Ok(());
            }
            print_items(&store.history(limit)?);
            Ok(())
        }
        Some(Command::Bookmarks { remove }) => {
            let store = store::Store::open()?;
            if let Some(url) = remove {
                if !store.remove_bookmark(&url)? {
                    anyhow::bail!("no bookmark for {url}");
                }
                return Ok(());
            }
            print_items(&store.bookmarks()?);
            Ok(())
        }
        Some(Command::Logins { remove, clear }) => {
            let store = store::Store::open()?;
            if clear {
                let n = store.clear_logins()?;
                eprintln!("Forgot {}.", cookies(n));
            } else if let Some(domain) = remove {
                match store.remove_logins(&domain)? {
                    0 => anyhow::bail!("no saved logins for {domain}"),
                    n => eprintln!("Forgot {} for {domain}.", cookies(n)),
                }
            } else {
                for site in store.logins()? {
                    let expires = site.expires.as_deref().unwrap_or("session");
                    println!("{}\t{}\t{expires}", site.domain, site.cookies);
                }
            }
            Ok(())
        }
        None => {
            chrome::use_saved_logins(!cli.browse.private);
            browse(cli.browse)
        }
    }
}

fn cookies(n: usize) -> String {
    if n == 1 {
        "1 cookie".into()
    } else {
        format!("{n} cookies")
    }
}

fn print_items(items: &[store::Item]) {
    for item in items {
        println!("{}\t{}\t{}", item.when, item.url, item.title);
    }
}

fn browse(args: BrowseArgs) -> Result<()> {
    // Not on a terminal (piped or redirected): behave like `vefr read --markdown`,
    // one page after another.
    if !std::io::stdout().is_terminal() {
        if args.targets.is_empty() {
            anyhow::bail!(
                "no URL given (stdout is not a terminal, so there is no interactive mode)"
            );
        }
        let result = args
            .targets
            .into_iter()
            .enumerate()
            .try_for_each(|(i, target)| {
                if i > 0 {
                    writeln!(std::io::stdout(), "\n---\n")?;
                }
                read(ReadArgs {
                    target,
                    markdown: true,
                    styled: false,
                    json: false,
                    full: args.full,
                    js: args.js,
                    ax: args.ax,
                    private: args.private,
                    width: None,
                    base: None,
                })
            });
        chrome::shutdown();
        return result;
    }
    if args.targets.iter().any(|t| t == "-") {
        anyhow::bail!("reading stdin isn't supported in interactive mode; use `vefr read -`");
    }
    tui::run(args.targets, args.full, args.js, args.ax)
}

fn read(args: ReadArgs) -> Result<()> {
    let doc = source::load_with(&args.target, args.js, args.ax)?;
    let base = args.base.as_deref().or(doc.url.as_deref());
    let page = match &doc.ax {
        Some(tree) => tree.page(base),
        None => reader::extract(&doc.html, base, !args.full)?,
    };
    if !args.js && !args.ax && chrome::looks_script_rendered(&doc.html, &page.body) {
        eprintln!("vefr: this page seems to be built by JavaScript; try --js");
    }
    if args.json {
        let body = render::body(&page);
        let json = serde_json::json!({
            "url": page.url,
            "title": page.title,
            "byline": page.byline,
            "site_name": page.site_name,
            "markdown": body,
            "links": links::collect(body),
        });
        let mut stdout = std::io::stdout().lock();
        serde_json::to_writer_pretty(&mut stdout, &json)?;
        writeln!(stdout)?;
        return Ok(());
    }
    let markdown = render::to_markdown(&page);

    let styled = args.styled || (!args.markdown && std::io::stdout().is_terminal());
    let output = if styled {
        render::styled(&markdown, args.width)
    } else {
        // Control destinations only mean something inside vefr.
        ax::unlink_controls(&markdown)
    };
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(output.as_bytes())?;
    stdout.flush()?;
    Ok(())
}
