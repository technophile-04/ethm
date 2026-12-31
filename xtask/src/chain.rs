//! Records a stretch of a live chain, for `--rpc fixture:<directory>`.
//!
//! The daemon keeps every byte a node served, in the form a recording has.
//! So a recording is made by asking a live node what the tests will ask, and
//! copying what was kept. `recording.json` in the directory says what to ask:
//! `commands` of the binary, `probes` of getters, and blocks to have `traces`
//! of, from the node in `trace_rpc`. With `"proofs": "latest"` it holds the
//! state before and after its last block alone: a card of a busy contract reads
//! that of the blocks before it too, and it is most of the size. It names the
//! blocks too,
//! and a recording can be made again from it alone. A block in `rebuilt` has a
//! Change List no node served, see [`crate::rebuild`].

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use alloy_primitives::{B256, Bytes};
use ethm_core::{verify, wire};
use ethm_registry::{LocalTree, TraceNode, TraceSource, collect_hints};
use ethm_state::{BlockId, Endpoints, Network};
use serde_json::{Value, json};

use crate::{Result, probe, rebuild, record::call, root};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The directory in fixtures/chains.
    name: String,
}

/// What a recording holds besides `recording.json` and `HEAD`.
const KINDS: [&str; 6] = ["blocks", "proofs", "code", "sources", "calls", "traces"];

/// A directory of this run alone, which goes when it ends.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn run(args: &Args) -> Result {
    let dir = root().join("fixtures/chains").join(&args.name);
    let plan: Value = serde_json::from_slice(&fs::read(dir.join("recording.json"))?)?;
    let text = |name: &str| plan[name].as_str().ok_or(format!("no `{name}`"));
    let number = |name: &str| plan[name].as_u64().ok_or(format!("no `{name}`"));
    let network: Network = text("network")?.parse()?;
    let rpc = text("rpc")?;
    let commands: Vec<&str> = plan["commands"]
        .as_array()
        .ok_or("no `commands`")?
        .iter()
        .map(|command| command.as_str().ok_or("a command is not a string"))
        .collect::<std::result::Result<_, _>>()?;

    let built = Command::new("cargo")
        .args(["build", "--quiet", "--package", "ethm-cli"])
        .current_dir(root())
        .status()?;
    if !built.success() {
        return Err("ethm-cli does not build".into());
    }
    let home = Scratch(std::env::temp_dir().join(format!("ethm-record-{}", std::process::id())));
    let kept = home.0.join("live/cache").join(network.name());
    let numbers = |name: &str| -> Vec<u64> {
        let list = plan[name].as_array().into_iter().flatten();
        list.filter_map(Value::as_u64).collect()
    };
    // A block no node has a list for is put where the daemon keeps what it
    // was served, so it asks for everything else about it as usual.
    for number in numbers("rebuilt_checked_on") {
        rebuild::check(rpc, number)?;
    }
    for number in numbers("rebuilt") {
        let (hash, block) = rebuild::block(rpc, number)?;
        fs::create_dir_all(kept.join("blocks"))?;
        fs::write(kept.join(format!("blocks/{hash}.json")), block.to_string())?;
    }
    ask(&commands, network, rpc, &home.0.join("live"))?;

    // A recording's head is a block of the past, and the node says which.
    let head = |number: u64| -> Result<(B256, B256)> {
        let block = call(
            rpc,
            "eth_getBlockByNumber",
            json!([format!("{number:#x}"), false]),
        )?;
        let hash: B256 = serde_json::from_value(block["hash"].clone())?;
        let header = verify::header(&wire::header_rlp(&serde_json::to_vec(&block)?)?, hash)?;
        Ok((hash, header.parent_hash()))
    };
    let (latest, before) = head(number("latest")?)?;
    let (finalized, _) = head(number("finalized")?)?;
    probe::live(&plan, &kept, latest)?;
    score(network, rpc, &kept, &numbers("scores"))?;
    let traced = numbers("traces");
    if !traced.is_empty() {
        trace(network, rpc, text("trace_rpc")?, &kept, &traced)?;
    }
    let whole: BTreeSet<u64> = numbers("blocks").into_iter().collect();

    // The new recording is made beside the old one, and takes its place only
    // once it answers everything it was made for. A run that fails halfway
    // leaves the old one as it was.
    let stage = Scratch(dir.with_file_name(format!(".{}.new", args.name)));
    let _ = fs::remove_dir_all(&stage.0);
    fs::create_dir_all(&stage.0)?;
    fs::copy(dir.join("recording.json"), stage.0.join("recording.json"))?;
    fs::write(
        stage.0.join("HEAD"),
        json!({ "latest": latest, "finalized": finalized }).to_string(),
    )?;
    let proofs_at = match plan["proofs"].as_str() {
        None => None,
        Some("latest") => Some([before, latest]),
        Some(other) => return Err(format!("`proofs` is latest, not {other}").into()),
    };
    let size = copy(&kept, &stage.0, &whole, proofs_at)?;
    let staged = format!("fixture:{}", stage.0.display());
    ask(&commands, network, &staged, &home.0.join("staged"))
        .map_err(|error| format!("the new recording was not used: {error}"))?;
    probe::recorded(&plan, &stage.0)?;
    let nowhere = home.0.join("unused");
    score(network, &staged, &nowhere, &numbers("scores"))?;
    swap(&stage.0, &dir)?;
    println!("{}: {:.0} KB", dir.display(), size as f64 / 1024.0);
    Ok(())
}

/// Scores blocks, which reads the code of every account they wrote to. Each
/// is read with nothing in memory: what one block proves about the next would
/// not be asked for, and so not be in the recording.
fn score(network: Network, rpc: &str, kept: &Path, blocks: &[u64]) -> Result {
    let endpoints = Endpoints {
        rpc: Some(rpc.into()),
        beacon: Some("none".into()),
        ..Endpoints::default()
    };
    for number in blocks {
        println!("score {number}");
        let state = endpoints.open(network, kept)?;
        let block = state.block(state.find(BlockId::Number(*number))?.hash())?;
        let row = ethm_registry::score(&state, None, &block)?;
        if row.unread > 0 {
            return Err(format!("{} accounts of block {number} were not read", row.unread).into());
        }
    }
    Ok(())
}

/// A node whose answers are kept.
struct Keeping(TraceNode, PathBuf);

impl TraceSource for Keeping {
    fn name(&self) -> String {
        self.0.name()
    }

    fn hash_inputs(
        &self,
        transaction: B256,
    ) -> std::result::Result<Vec<Bytes>, ethm_state::BackendError> {
        let inputs = self.0.hash_inputs(transaction)?;
        let file = self.1.join(format!("{transaction}.json"));
        fs::write(file, json!(inputs).to_string())
            .map_err(|error| ethm_state::BackendError::NotFound(error.to_string()))?;
        Ok(inputs)
    }
}

/// Keeps a run of every transaction that wrote a slot its block does not
/// place, so with and without recipes there is one for each that is asked.
fn trace(network: Network, rpc: &str, trace_rpc: &str, kept: &Path, blocks: &[u64]) -> Result {
    let endpoints = Endpoints {
        rpc: Some(rpc.into()),
        beacon: Some("none".into()),
        ..Endpoints::default()
    };
    let traces = kept.join("traces");
    fs::create_dir_all(&traces)?;
    let node = Keeping(TraceNode::new(trace_rpc), traces);
    let state = endpoints.open(network, kept)?;
    let unused = Scratch(std::env::temp_dir().join(format!("ethm-traces-{}", std::process::id())));
    for number in blocks {
        println!("trace {number}");
        let block = state.block(state.find(BlockId::Number(*number))?.hash())?;
        let tree = LocalTree::new(&unused.0);
        let done = collect_hints(&tree, None, &node, &block.input, &block.transactions)?;
        if let Some(problem) = done.missing.first() {
            return Err(format!("block {number} was not traced: {problem}").into());
        }
    }
    Ok(())
}

/// Asks a node or a recording everything in a plan.
fn ask(commands: &[&str], network: Network, rpc: &str, home: &Path) -> Result {
    let ethm = |args: &[&str]| -> Result {
        let ran = Command::new(root().join("target/debug/ethm"))
            .args(args)
            .env("ETHM_HOME", home)
            .output()?;
        if ran.status.success() {
            return Ok(());
        }
        let problem = String::from_utf8_lossy(&ran.stderr).into_owned();
        Err(format!("ethm {}: {problem}", args.join(" ")).into())
    };
    let read = |command: &str| -> Result {
        let mut args: Vec<&str> = command.split_whitespace().collect();
        args.extend([
            "--network",
            network.name(),
            "--rpc",
            rpc,
            "--beacon",
            "none",
        ]);
        ethm(&args)
    };
    for command in commands {
        println!("ethm {command}");
        let answered = read(command);
        // The next command must not find in memory what a reader who starts
        // with it would have to fetch.
        ethm(&["daemon", "stop"])?;
        answered?;
    }
    Ok(())
}

/// Puts a directory in the place of another. If that fails the old one is
/// back where it was.
fn swap(new: &Path, old: &Path) -> Result {
    let aside = new.with_extension("old");
    fs::rename(old, &aside)?;
    if let Err(error) = fs::rename(new, old) {
        fs::rename(&aside, old)?;
        return Err(error.into());
    }
    fs::remove_dir_all(&aside)?;
    Ok(())
}

/// Copies what the daemon kept. Only the blocks in `whole` keep their bodies,
/// and with `proofs_at` only proofs of the state of those are copied.
fn copy(
    from: &Path,
    to: &Path,
    whole: &BTreeSet<u64>,
    proofs_at: Option<[B256; 2]>,
) -> Result<u64> {
    let mut size = 0;
    for kind in KINDS {
        let (from, to) = (from.join(kind), to.join(kind));
        if !from.exists() {
            continue;
        }
        fs::create_dir_all(&to)?;
        for file in fs::read_dir(&from)? {
            let file = file?;
            // The name of a proof starts with the hash of its block.
            let is_of = |at: B256| {
                file.file_name()
                    .to_string_lossy()
                    .starts_with(&at.to_string())
            };
            if kind == "proofs" && proofs_at.is_some_and(|all| !all.into_iter().any(is_of)) {
                continue;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_is_replaced_whole_or_not_at_all() {
        let scratch =
            Scratch(std::env::temp_dir().join(format!("ethm-swap-{}", std::process::id())));
        let (new, old) = (scratch.0.join(".a.new"), scratch.0.join("a"));
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("HEAD"), "old").unwrap();
        assert!(swap(&new, &old).is_err());
        assert_eq!(fs::read_to_string(old.join("HEAD")).unwrap(), "old");

        fs::create_dir_all(&new).unwrap();
        fs::write(new.join("HEAD"), "new").unwrap();
        swap(&new, &old).unwrap();
        assert_eq!(fs::read_to_string(old.join("HEAD")).unwrap(), "new");
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
    }
}
