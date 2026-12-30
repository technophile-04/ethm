//! The `ethm` binary.
//!
//! This crate owns the argument grammar, the text renderer and its budget,
//! JSON output, exit codes, the embedded skills and the MCP server.

#![forbid(unsafe_code)]

mod block;
mod json;
mod text;

use std::{collections::BTreeSet, fmt::Display, io::Write, path::PathBuf, process::ExitCode};

use alloy_primitives::B256;
use clap::{Parser, Subcommand, ValueEnum};
use ethm_core::{Class, Fact, FactStream, HintSet, LayoutSet, Prestate, ValueGrade, decode};
use ethm_eip8317::{Contradiction, Layout, LayoutId};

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
    /// proven name, dark or located (`unnamed`), or a value the header does
    /// not commit to (`unverified`). Each policy checks that one thing.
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
    /// Every failure is made here, so every message is escaped once: no
    /// byte from a file or an argument reaches stderr or a JSON string as a
    /// control character or a new line.
    fn new(exit: u8, code: &'static str, message: &str, hint: &'static str) -> Self {
        Self {
            exit,
            code,
            message: text::escaped(message),
            hint,
        }
    }

    fn usage(message: String) -> Self {
        Self::new(2, "usage", &message, "ethm diff --help")
    }

    fn strict(message: String) -> Self {
        Self::new(
            3,
            "strict",
            &message,
            "the answer is complete; drop --strict to accept it",
        )
    }

    fn check(error: impl Display) -> Self {
        Self::new(
            4,
            "check_failed",
            &error.to_string(),
            "the data does not match what the block committed to; nothing from it was printed",
        )
    }

    fn contradiction(message: String) -> Self {
        Self::new(
            4,
            "layout_contradiction",
            &message,
            "a write of this block shows the layout wrong; its names are not printed",
        )
    }

    fn missing(message: String) -> Self {
        Self::new(5, "not_available", &message, "check the path")
    }
}

/// What a command looked at: one block, or one transaction of it.
struct Scope<'a> {
    block: &'a block::Block,
    stream: &'a FactStream,
    /// The transaction asked for, as its index in the block.
    tx: Option<u32>,
    /// What the block showed wrong about the layouts used in the scope.
    contradictions: Vec<(LayoutId, &'a Contradiction)>,
}

impl<'a> Scope<'a> {
    fn new(
        block: &'a block::Block,
        layouts: &LayoutSet,
        stream: &'a FactStream,
        tx: Option<u32>,
    ) -> Self {
        let mut scope = Self {
            block,
            stream,
            tx,
            contradictions: Vec::new(),
        };
        // One write that shows an entry wrong takes its names out of the
        // whole block, and the stream keeps the first such write. So a
        // transaction that wrote under the same layout is told about it,
        // whichever transaction it was.
        let used: BTreeSet<LayoutId> = scope
            .facts()
            .filter(|fact| fact.storage().is_some())
            .filter_map(|fact| layouts.at(fact.account, fact.at.idx))
            .flat_map(Layout::parts)
            .copied()
            .collect();
        scope.contradictions = stream
            .contradictions
            .iter()
            .filter(|(layout, _)| used.contains(layout))
            .map(|(layout, contradiction)| (*layout, contradiction))
            .collect();
        scope
    }

    /// The block access index a transaction index maps to: index 0 of the
    /// Change List is what runs before the first transaction.
    fn idx(&self) -> Option<u32> {
        self.tx.map(|tx| tx + 1)
    }

    fn holds(&self, idx: u32) -> bool {
        self.idx().is_none_or(|scope| scope == idx)
    }

    fn facts(&self) -> impl Iterator<Item = &'a Fact> {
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
            "no transaction {} in this block of {count} transactions",
            text::quoted(wanted)
        ))
    })
}

/// What the answer itself gives to fail on, if anything: a layout the block
/// shows wrong, then the reader's `--strict` policy.
///
/// Each policy is one predicate over the scope. `dark` asks for no Dark
/// Write, `unnamed` for no write without a proven name, which is the dark
/// and the located ones, and `unverified` for no value the header does not
/// commit to. `unverified` says nothing about names, so a checked block
/// passes it with any number of dark writes.
fn refusal(scope: &Scope, policy: Option<Strict>) -> Option<Failure> {
    let shown = &scope.contradictions;
    if let Some((_, first)) = shown.first() {
        return Some(Failure::contradiction(format!(
            "{}: {}",
            match shown.len() {
                1 => "a layout contradiction".into(),
                count => format!("{count} layout contradictions, the first"),
            },
            text::contradiction(scope, first),
        )));
    }
    let count = |class: Class| {
        scope
            .facts()
            .filter(|fact| fact.class() == Some(class))
            .count()
    };
    let (dark, located) = (count(Class::Dark), count(Class::Located));
    let unverified = scope
        .facts()
        .filter(|fact| fact.value != ValueGrade::Chain)
        .count();
    let message = match policy? {
        Strict::Dark if dark > 0 => format!("{dark} dark writes in scope"),
        Strict::Unnamed if dark + located > 0 => format!(
            "{} writes in scope have no proven name: {dark} dark, {located} located",
            dark + located
        ),
        Strict::Unverified if unverified > 0 => format!(
            "{unverified} values in scope are not committed to: the header commits to no Change List"
        ),
        _ => return None,
    };
    Some(Failure::strict(message))
}

fn diff(args: &Diff) -> Result<(), Reported> {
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
    let scope = Scope::new(&block, &layouts, &stream, tx);

    let refusal = refusal(&scope, args.strict);
    if args.json {
        // One object, whatever happened. A policy turns down an answer that
        // is whole, so its error sits beside the data. A contradicted layout
        // is a failed check, and a failed check prints no data.
        let answer = match &refusal {
            Some(failure) if failure.exit != 3 => json::error(failure),
            refusal => json::diff(&scope, refusal.as_ref()),
        };
        emit(&format!("{answer}\n"));
    } else {
        let cap = (!args.all).then_some(args.max_chars);
        emit(&text::diff(&scope, cap));
    }
    match refusal {
        Some(failure) => Err(Reported::After(failure)),
        None => Ok(()),
    }
}

/// A failure, and whether the answer was already written when it happened.
enum Reported {
    /// Nothing was written: the error is the whole answer.
    Before(Failure),
    /// The answer is on stdout. With `--json` the error is in that object.
    After(Failure),
}

impl From<Failure> for Reported {
    fn from(failure: Failure) -> Self {
        Self::Before(failure)
    }
}

/// Writes the answer. A reader that stops early, such as `head`, closes the
/// pipe, and that is not an error of this program.
fn emit(text: &str) {
    let _ = std::io::stdout().lock().write_all(text.as_bytes());
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let Command::Diff(args) = &cli.command;
    let (failure, written) = match diff(args) {
        Ok(()) => return ExitCode::SUCCESS,
        Err(Reported::Before(failure)) => (failure, false),
        Err(Reported::After(failure)) => (failure, true),
    };
    // With `--json` stdout is one object and the error is in it: the object
    // `diff` wrote, or this one when it wrote nothing. Text goes to stderr,
    // so it cannot pass for a line of the answer.
    if !args.json {
        eprintln!("error: {}\nhint: {}", failure.message, failure.hint);
    } else if !written {
        emit(&format!("{}\n", json::error(&failure)));
    }
    ExitCode::from(failure.exit)
}
