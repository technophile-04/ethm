//! The `ethm` binary.
//!
//! This crate owns the argument grammar, the text renderer and its budget,
//! JSON output, exit codes, the embedded skills and the MCP server.

#![forbid(unsafe_code)]

use clap::Parser;

/// Reads live Ethereum state as named, graded facts.
#[derive(Parser)]
#[command(name = "ethm", version)]
struct Cli {}

fn main() {
    Cli::parse();
}
