//! The `ethm` binary.
//!
//! This crate owns the argument grammar, the text renderer and its budget,
//! JSON output, exit codes, the embedded skills and the MCP server.

#![forbid(unsafe_code)]

mod block;
mod json;
mod text;

use std::{fmt::Display, io::Write, path::PathBuf, process::ExitCode};

use alloy_primitives::B256;
use clap::{Parser, Subcommand, ValueEnum};
use ethm_core::{Class, Fact, FactStream, HintSet, Prestate, decode};

/// Reads live Ethereum state as named, graded facts.
#[derive(Parser)]
#[command(name = "ethm", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// What one recorded block changed: every write with its place, its name
    /// and the grade each has earned.
    Diff(Diff),
}

#[derive(clap::Args)]
struct Diff {
    /// A block recorded by `cargo xtask record`.
    #[arg(value_name = "FIXTURE")]
    fixture: PathBuf,
    /// Only this transaction: its index in the block, or its hash.
    #[arg(long, value_name = "INDEX|HASH")]
    tx: Option<String>,
    /// Add a Layout File (EIP-8317). Evidence is read from
    /// `<name>.envelope.json` beside it. Repeatable.
    #[arg(long, value_name = "FILE")]
    layout: Vec<PathBuf>,
    /// One typed object on stdout, never truncated.
    #[arg(long)]
    json: bool,
    /// Print every line: no character cap.
    #[arg(long, conflicts_with = "max_chars")]
    all: bool,
    /// The most characters of text to print.
    #[arg(long, value_name = "N", default_value_t = text::MAX_CHARS)]
    max_chars: usize,
    /// Exit 3 when the scope has a Dark Write (`dark`), a write with no
    /// proven name (`unnamed`), or a value the header does not commit to
    /// (`unverified`).
    #[arg(
        long,
        value_name = "POLICY",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "dark"
    )]
    strict: Option<Strict>,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Strict {
    Dark,
    Unnamed,
    Unverified,
}

/// Why a command did not succeed, with the exit code that says which kind.
struct Failure {
    exit: u8,
    code: &'static str,
    message: String,
    hint: &'static str,
}

impl Failure {
    fn usage(message: String) -> Self {
        Self {
            exit: 2,
            code: "usage",
            message,
            hint: "ethm diff --help",
        }
    }

    fn strict(message: String) -> Self {
        Self {
            exit: 3,
            code: "strict",
            message,
            hint: "the output above is complete; drop --strict to accept it",
        }
    }

    fn check(error: impl Display) -> Self {
        Self {
            exit: 4,
            code: "check_failed",
            message: error.to_string(),
            hint: "the data does not match what the block committed to; nothing from it was printed",
        }
    }

    fn contradiction(message: String) -> Self {
        Self {
            exit: 4,
            code: "layout_contradiction",
            message,
            hint: "a write of this block shows the layout wrong; its names lost their grades",
        }
    }

    fn missing(message: String) -> Self {
        Self {
            exit: 5,
            code: "not_available",
            message,
            hint: "check the path",
        }
    }
}

/// What a command looked at: one block, or one transaction of it.
struct Scope<'a> {
    block: &'a block::Block,
    stream: &'a FactStream,
    /// The transaction asked for, as its index in the block.
    tx: Option<u32>,
}

impl Scope<'_> {
    /// The block access index a transaction index maps to: index 0 of the
    /// Change List is what runs before the first transaction.
    fn idx(&self) -> Option<u32> {
        self.tx.map(|tx| tx + 1)
    }

    fn holds(&self, idx: u32) -> bool {
        self.idx().is_none_or(|scope| scope == idx)
    }

    fn facts(&self) -> impl Iterator<Item = &Fact> {
        self.stream
            .facts
            .iter()
            .filter(|fact| self.holds(fact.at.idx))
    }
}

fn transaction(wanted: &str, block: &block::Block) -> Result<u32, Failure> {
    let count = block.transactions.len();
    let found = match wanted.parse::<B256>() {
        Ok(hash) => block.transactions.iter().position(|tx| *tx == hash),
        Err(_) => wanted.parse::<usize>().ok().filter(|index| *index < count),
    };
    found.map(|index| index as u32).ok_or_else(|| {
        Failure::missing(format!(
            "no transaction `{wanted}` in this block of {count} transactions"
        ))
    })
}

fn diff(args: &Diff) -> Result<(), Failure> {
    let block = block::load(&args.fixture)?;
    let layouts = block::layouts(&args.layout, &block)?;
    let tx = args
        .tx
        .as_deref()
        .map(|wanted| transaction(wanted, &block))
        .transpose()?;
    let stream = decode(
        &block.input,
        &layouts,
        &HintSet::default(),
        &Prestate::empty(),
    );
    let scope = Scope {
        block: &block,
        stream: &stream,
        tx,
    };

    if args.json {
        emit(&format!("{}\n", json::diff(&scope)));
    } else {
        let cap = (!args.all).then_some(args.max_chars);
        emit(&text::diff(&scope, cap));
    }

    // A layout the block shows wrong is a failed check, and the output above
    // already has its names without their grades.
    let shown: Vec<_> = stream
        .contradictions
        .iter()
        .filter(|(_, contradiction)| scope.holds(contradiction.idx))
        .collect();
    if let Some((_, first)) = shown.first() {
        return Err(Failure::contradiction(format!(
            "{} layout contradiction{}, the first at entry `{}`",
            shown.len(),
            if shown.len() == 1 { "" } else { "s" },
            text::quoted(&first.entry),
        )));
    }
    if let Some(policy) = args.strict {
        let count = |class: Class| {
            scope
                .facts()
                .filter(|fact| fact.class() == Some(class))
                .count()
        };
        let (dark, located) = (count(Class::Dark), count(Class::Located));
        if dark > 0 {
            return Err(Failure::strict(format!("{dark} dark writes in scope")));
        }
        if policy == Strict::Unnamed && located > 0 {
            return Err(Failure::strict(format!(
                "{located} writes in scope have no proven name"
            )));
        }
        if policy == Strict::Unverified && !block.committed() {
            return Err(Failure::strict(
                "the header does not commit to this block's Change List".into(),
            ));
        }
    }
    Ok(())
}

/// Writes the answer. A reader that stops early, such as `head`, closes the
/// pipe, and that is not an error of this program.
fn emit(text: &str) {
    let _ = std::io::stdout().lock().write_all(text.as_bytes());
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let Command::Diff(args) = &cli.command;
    match diff(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            // A failed check prints nothing else, so the error is the answer
            // and goes where the answer goes. Otherwise the answer is already
            // on stdout and the error must not corrupt it.
            if args.json && failure.exit != 3 && failure.code != "layout_contradiction" {
                emit(&format!("{}\n", json::error(&failure)));
            } else {
                eprintln!("error: {}\nhint: {}", failure.message, failure.hint);
            }
            ExitCode::from(failure.exit)
        }
    }
}
