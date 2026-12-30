//! Records a stretch of a live chain, for `--rpc fixture:<directory>`.
//!
//! The daemon keeps every byte a node served, in the form a recording has.
//! So a recording is made by asking a live node what the tests will ask, and
//! copying what was kept. `recording.json` in the directory says what to ask,
//! and a recording can be made again from it alone.

use std::{collections::BTreeSet, fs, path::Path, process::Command};

use alloy_primitives::B256;
use ethm_core::{verify, wire};
use ethm_state::Network;
use serde_json::{Value, json};

use crate::{Result, record::call, root};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The directory in fixtures/chains.
    name: String,
}

pub(crate) fn run(args: &Args) -> Result {
    let dir = root().join("fixtures/chains").join(&args.name);
    let plan: Value = serde_json::from_slice(&fs::read(dir.join("recording.json"))?)?;
    let text = |name: &str| plan[name].as_str().ok_or(format!("no `{name}`"));
    let number = |name: &str| plan[name].as_u64().ok_or(format!("no `{name}`"));
    let network: Network = text("network")?.parse()?;
    let rpc = text("rpc")?;

    let built = Command::new("cargo")
        .args(["build", "--quiet", "--package", "ethm-cli"])
        .current_dir(root())
        .status()?;
    if !built.success() {
        return Err("ethm-cli does not build".into());
    }
    let home = std::env::temp_dir().join(format!("ethm-record-{}", std::process::id()));
    let ethm = |args: &[&str]| -> Result<String> {
        let ran = Command::new(root().join("target/debug/ethm"))
            .args(args)
            .env("ETHM_HOME", &home)
            .output()?;
        if ran.status.success() {
            return Ok(String::from_utf8(ran.stdout)?);
        }
        let problem = String::from_utf8_lossy(&ran.stderr).into_owned();
        Err(format!("ethm {}: {problem}", args.join(" ")).into())
    };
    let ask = || -> Result {
        for command in plan["commands"].as_array().ok_or("no `commands`")? {
            let mut args: Vec<&str> = command
                .as_str()
                .ok_or("a command is not a string")?
                .split_whitespace()
                .collect();
            println!("ethm {}", args.join(" "));
            args.extend([
                "--network",
                network.name(),
                "--rpc",
                rpc,
                "--beacon",
                "none",
            ]);
            ethm(&args)?;
            // The next command must not find in memory what a reader who
            // starts with it would have to fetch.
            ethm(&["daemon", "stop"])?;
        }
        Ok(())
    };
    let asked = ask();
    let _ = ethm(&["daemon", "stop"]);
    asked?;

    // A recording's head is a block of the past, and the node says which.
    let head = |number: u64| -> Result<B256> {
        let block = call(
            rpc,
            "eth_getBlockByNumber",
            json!([format!("{number:#x}"), false]),
        )?;
        let hash: B256 = serde_json::from_value(block["hash"].clone())?;
        verify::header(&wire::header_rlp(&serde_json::to_vec(&block)?)?, hash)?;
        Ok(hash)
    };
    let (latest, finalized) = (head(number("latest")?)?, head(number("finalized")?)?);
    let kept = home.join("cache").join(network.name());
    let whole: BTreeSet<u64> = plan["blocks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect();
    let size = copy(&kept, &dir, &whole)?;
    fs::write(
        dir.join("HEAD"),
        json!({ "latest": latest, "finalized": finalized }).to_string(),
    )?;
    fs::remove_dir_all(&home)?;
    println!("{}: {:.0} KB", dir.display(), size as f64 / 1024.0);
    Ok(())
}

/// Copies what the daemon kept in place of what was recorded before. Only
/// the blocks in `whole` keep their bodies.
fn copy(from: &Path, to: &Path, whole: &BTreeSet<u64>) -> Result<u64> {
    let mut size = 0;
    for kind in ["blocks", "proofs", "code", "sources", "calls"] {
        let (from, to) = (from.join(kind), to.join(kind));
        if to.exists() {
            fs::remove_dir_all(&to)?;
        }
        if !from.exists() {
            continue;
        }
        fs::create_dir_all(&to)?;
        for file in fs::read_dir(&from)? {
            let file = file?;
            let mut bytes = fs::read(file.path())?;
            if kind == "blocks" {
                let block: Value = serde_json::from_slice(&bytes)?;
                let rlp = alloy_primitives::hex::decode(
                    block["header_rlp"]
                        .as_str()
                        .ok_or("a block has no header")?,
                )?;
                let hash = alloy_primitives::keccak256(&rlp);
                if !whole.contains(&verify::header(&rlp, hash)?.number()) {
                    bytes = json!({ "header_rlp": block["header_rlp"] })
                        .to_string()
                        .into_bytes();
                }
            }
            size += bytes.len() as u64;
            fs::write(to.join(file.file_name()), bytes)?;
        }
    }
    Ok(size)
}
