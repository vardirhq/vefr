//! vefr — the web, without the window.

mod reader;
mod render;
mod source;

use std::io::IsTerminal;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "vefr", version, about = "The web, without the window.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Fetch a page and show its main content as readable text.
    Read(ReadArgs),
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

    /// Convert the whole page instead of extracting the main content.
    #[arg(long)]
    full: bool,

    /// Wrap styled output at this many columns (default: terminal width, max 100).
    #[arg(short, long)]
    width: Option<usize>,

    /// Base URL for resolving relative links when reading a file or stdin.
    #[arg(long)]
    base: Option<String>,
}

fn main() {
    if let Err(err) = run(Cli::parse()) {
        eprintln!("vefr: {err:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Read(args) => read(args),
    }
}

fn read(args: ReadArgs) -> Result<()> {
    let doc = source::load(&args.target)?;
    let base = args.base.as_deref().or(doc.url.as_deref());
    let page = reader::extract(&doc.html, base, !args.full)?;
    let markdown = render::to_markdown(&page);

    let styled = args.styled || (!args.markdown && std::io::stdout().is_terminal());
    if styled {
        render::print_styled(&markdown, args.width);
    } else {
        print!("{markdown}");
    }
    Ok(())
}
