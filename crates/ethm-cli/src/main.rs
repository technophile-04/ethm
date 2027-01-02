//! The `ethm` binary.
//!
//! This crate owns the argument grammar, the text renderer and its budget,
//! JSON output, exit codes, the embedded skills and the MCP server. Everything
//! about a live chain is asked of the daemon, which knows nothing of how it is
//! printed.

#![forbid(unsafe_code)]

mod args;
mod ask;
mod block;
mod bounded;
mod cards;
mod export;
mod failure;
mod json;
mod line;
mod mcp;
mod scope;
mod skills;
mod source;
mod text;
mod told;
mod why;
mod words;

use std::{
    io::{ErrorKind, Write},
    path::Path,
    process::{self, ExitCode},
};

use alloy_primitives::B256;
use ethm_core::{HintSet, Prestate, prepare};
use ethm_daemon::{Build, Home};

use crate::{
    args::{Cli, Command, Daemon, Given, Globals, Reading, Skills},
    ask::Ask,
    failure::{Failure, Reported},
    scope::Scope,
    text::Limits,
};

fn transaction(wanted: &str, block: &block::Block) -> Result<u32, Failure> {
    let count = block.transactions.len();
    let found = match wanted.parse::<B256>() {
        Ok(hash) => block.transactions.iter().position(|tx| *tx == hash),
        Err(_) => wanted.parse::<usize>().ok().filter(|index| *index < count),
    };
    found.map(|index| index as u32).ok_or_else(|| {
        Failure::missing(format!(
            "no transaction {} in this block of {count} transactions",
            words::quoted(wanted)
        ))
    })
}

/// Whether a target of `diff` is a file. One that names something on a chain
/// is only when there is a file of that name.
fn is_recorded(target: &str) -> bool {
    args::target(target).is_err() || Path::new(target).exists()
}

/// `ethm diff` on a recorded block. It needs no daemon, and no network but
/// for a registry on one.
fn recorded(
    file: &Path,
    tx: Option<&str>,
    given: &Given,
    globals: &Globals,
) -> Result<(), Reported> {
    if globals.delta || globals.block.is_some() {
        return Err(Failure::usage(
            "a recorded block is one block, so not --delta or --block".into(),
        )
        .into());
    }
    let block = block::load(file)?;
    let layouts = block::layouts(&given.layout, &block)?;
    let tx = tx.map(|wanted| transaction(wanted, &block)).transpose()?;
    let none = HintSet::default();
    let mut prepared = prepare(&block.input, &layouts, &none);
    // Only one that was asked for here. The one of the environment names a
    // live block, and may not be there where a file is read.
    if globals.registry.is_some() {
        let supplied = ask::pinned(globals)?.supplied(&prepared.unplaced())?;
        prepared = prepared.hinted(supplied);
    }
    let stream = prepared.decode(&Prestate::empty());
    let scope = Scope::recorded(&block, &layouts, &stream, tx);

    let refusal = scope::refusal([&scope], None, globals.strict);
    if globals.json {
        // One object, whatever happened. A policy turns down an answer that
        // is whole, so its error sits beside the data. A contradicted layout
        // is a failed check, and a failed check prints no data.
        let answer = match &refusal {
            Some(failure) if failure.withholds() => json::error(failure),
            refusal => json::recorded(&scope, stream.hash(), refusal.as_ref()),
        };
        emit(&json::line(&answer));
    } else {
        let limits = Limits {
            cap: (!globals.all).then_some(globals.most_chars()),
            only: None,
        };
        let mut lines = text::block(&scope, limits, Vec::new());
        if globals.all {
            lines = line::in_full(lines);
        }
        emit(&line::write(&lines, &[], globals.color.decorate()));
    }
    refusal.map_or(Ok(()), |failure| Err(Reported::After(failure)))
}

fn run(command: Command, globals: &Globals) -> Result<(), Reported> {
    match command {
        Command::Read(Reading::Diff {
            target,
            range,
            last,
            tx,
            named,
            given,
            // It has nothing but writes.
            writes: _,
        }) if is_recorded(&target) => {
            if range.is_some() || last.is_some() || !named.abi.is_empty() {
                return Err(Failure::usage(
                    "a recorded block is one block and has writes alone, so no range, not --last and not --abi".into(),
                )
                .into());
            }
            recorded(Path::new(&target), tx.as_deref(), &given, globals)
        }
        Command::Read(reading @ Reading::Show { .. }) => ask::show(globals, reading),
        Command::Read(reading) => Ask::new(globals)?.answer(reading),
        Command::Decode(it) => Err(it.of_decode().into()),
        Command::History(it) => Err(it.of_history().into()),
        Command::Skills { command } => {
            let text = match command {
                None | Some(Skills::List) => skills::list(),
                Some(Skills::Get { topic, full }) => skills::get(&topic, full)?,
            };
            if globals.json {
                let data = serde_json::json!({ "text": text });
                emit(&json::line(&json::done(data)));
            } else {
                emit(&text);
            }
            Ok(())
        }
        Command::Daemon { command } => {
            match command {
                Daemon::Status => ask::status(globals)?,
                Daemon::Stop => ask::stop(globals)?,
            }
            Ok(())
        }
        Command::Mcp { tools } => {
            mcp::over_stdio(&mcp::Server::new(tools, globals));
            Ok(())
        }
        Command::Serve => Ok(serve()?),
    }
}

/// Runs the daemon in this process. What it says goes to its log.
fn serve() -> Result<(), Failure> {
    let served = || -> Result<(), Box<dyn std::error::Error>> {
        ethm_daemon::serve(Home::from_env()?, &Build::this()?.id)?;
        Ok(())
    };
    served().map_err(|error| Failure::daemon(&error.to_string()))
}

/// Writes a piece of the answer. A reader that stops early, such as `head`,
/// closes the pipe. That is not an error of this program, and there is
/// nobody left to write to.
fn emit(text: &str) {
    let mut stdout = std::io::stdout().lock();
    let written = stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush());
    if written.is_err_and(|error| error.kind() == ErrorKind::BrokenPipe) {
        process::exit(0);
    }
}

fn main() -> ExitCode {
    let Cli { command, globals } = Cli::of_user();
    let (failure, written) = match run(command, &globals) {
        Ok(()) => return ExitCode::SUCCESS,
        Err(Reported::Before(failure)) => (failure, false),
        Err(Reported::After(failure)) => (failure, true),
    };
    // With `--json` stdout is one object and the error is in it: the object
    // of the answer, or this one when there is none. Text goes to stderr, so
    // it cannot pass for a line of the answer.
    if !globals.json {
        eprintln!("{}", failure.text());
    } else if !written {
        emit(&json::line(&json::error(&failure)));
    }
    ExitCode::from(failure.exit)
}
