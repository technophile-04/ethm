//! The `ethm` binary.
//!
//! This crate owns the argument grammar, the text renderer and its budget,
//! JSON output, exit codes, and the embedded skills. Everything about a live
//! chain is asked of the daemon, which knows nothing of how it is printed.

#![forbid(unsafe_code)]

mod args;
mod ask;
mod block;
mod cards;
mod failure;
mod json;
mod line;
mod scope;
mod skills;
mod text;
mod why;
mod words;

use std::{
    io::{ErrorKind, Write},
    path::Path,
    process::{self, ExitCode},
};

use alloy_primitives::B256;
use clap::Parser;
use ethm_core::{HintSet, Prestate, decode};
use ethm_daemon::{Build, Home, SourceWant};

use crate::{
    args::{Cli, Command, Daemon, Given, Globals, Skills},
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

/// `ethm diff` on a recorded block. It needs no daemon and no network.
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
    let stream = decode(
        &block.input,
        &layouts,
        &HintSet::default(),
        &Prestate::empty(),
    );
    let scope = Scope::recorded(&block, &layouts, &stream, tx);

    let refusal = scope::refusal([&scope], globals.strict);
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
            cap: (!globals.all).then_some(globals.max_chars),
            only: None,
        };
        let lines = text::block(&scope, limits, Vec::new());
        emit(&line::write(&lines, &[], globals.color.decorate()));
    }
    refusal.map_or(Ok(()), |failure| Err(Reported::After(failure)))
}

fn run(command: Command, globals: &Globals) -> Result<(), Reported> {
    match command {
        Command::Show {
            target,
            check_slot,
            given,
        } => Ask::new(globals)?.show(&target, check_slot, &given.layout),
        Command::Tail {
            contracts,
            from,
            follow,
            only,
            given,
        } => Ask::new(globals)?.tail(&contracts, from, only, follow, &given.layout),
        Command::Diff {
            target,
            range,
            last,
            tx,
            given,
        } => {
            // A target that names something on a chain is never a file.
            let file = Path::new(&target);
            if args::target(&target).is_err() || file.exists() {
                if range.is_some() || last.is_some() {
                    return Err(Failure::usage(
                        "a recorded block is one block, so no range and not --last".into(),
                    )
                    .into());
                }
                return recorded(file, tx.as_deref(), &given, globals);
            }
            if tx.is_some() {
                return Err(Failure::usage(
                    "--tx is for a recorded block; `ethm show <hash>` shows a transaction".into(),
                )
                .into());
            }
            Ask::new(globals)?.diff(&target, range.as_deref(), last, &given.layout)
        }
        Command::Inspect { handle, given } => Ask::new(globals)?.inspect(&handle, &given.layout),
        Command::Why {
            target,
            function,
            args,
            given,
        } => Ask::new(globals)?.why(&target, function.as_deref(), &args, &given.layout),
        Command::Source {
            contract,
            file,
            abi,
            layout,
            lines,
        } => {
            let want = match (file, abi, layout) {
                (Some(file), ..) => SourceWant::File(file),
                (None, true, _) => SourceWant::Abi,
                (None, false, true) => SourceWant::Layout,
                (None, false, false) => SourceWant::Files,
            };
            Ask::new(globals)?.source(&contract, want, lines)
        }
        Command::Skills { command } => {
            let text = match command {
                Skills::List => skills::list(),
                Skills::Get { topic, full } => skills::get(&topic, full)?,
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
    let Cli { command, globals } = Cli::parse();
    let (failure, written) = match run(command, &globals) {
        Ok(()) => return ExitCode::SUCCESS,
        Err(Reported::Before(failure)) => (failure, false),
        Err(Reported::After(failure)) => (failure, true),
    };
    // With `--json` stdout is one object and the error is in it: the object
    // of the answer, or this one when there is none. Text goes to stderr, so
    // it cannot pass for a line of the answer.
    if !globals.json {
        eprintln!("error: {}\nhint: {}", failure.message, failure.hint);
    } else if !written {
        emit(&json::line(&json::error(&failure)));
    }
    ExitCode::from(failure.exit)
}
