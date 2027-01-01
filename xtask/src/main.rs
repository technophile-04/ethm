//! Repo tasks, run as `cargo xtask <task>`.

#![forbid(unsafe_code)]

mod bench;
mod bench_live;
mod bench_state;
mod chain;
mod guardrails;
mod mutants;
mod probe;
mod rebuild;
mod record;
mod record_rpc;
mod wasm;
mod wasm_simulation;

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "cargo xtask", about = "Repo tasks for ethm")]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Check the dependency rules, the size of AGENTS.md and the stored mutants.
    Guardrails,
    /// Build ethm-wasm, report its size raw and gzipped, and hold it to its limit.
    WasmSize(wasm::SizeArgs),
    /// Run the browser module in Node on recorded blocks and hold every byte of
    /// its answers against those of the native build. The same for a simulation
    /// that ran here.
    WasmTest,
    /// Record one live block as a fixture, after checking it against its header.
    Record(record::Args),
    /// Record a stretch of a live chain, from its recording.json.
    RecordChain(chain::Args),
    /// Ask live providers what the tests ask, and record what they say.
    RecordRpc(record_rpc::Args),
    /// Print what the getters of a recording say about slots.
    Probe(probe::Args),
    /// Measure the key search on recorded blocks kept outside the repo.
    Bench(bench::Args),
    /// Measure each verb on the public nodes of mainnet and three other chains.
    /// It needs a network, so no test runs it.
    BenchLive(bench_live::Args),
    /// Measure the work of a warm daemon on the recorded chains.
    BenchState,
}

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let result = match Cli::parse().task {
        Task::Guardrails => guardrails::run(),
        Task::WasmSize(args) => wasm::size(&args),
        Task::WasmTest => wasm::test(),
        Task::Record(args) => record::run(&args),
        Task::RecordChain(args) => chain::run(&args),
        Task::RecordRpc(args) => record_rpc::run(&args),
        Task::Probe(args) => probe::run(&args),
        Task::Bench(args) => bench::run(&args),
        Task::BenchLive(args) => bench_live::run(&args),
        Task::BenchState => bench_state::run(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The workspace root, which is the parent of this crate.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the workspace")
        .into()
}
