//! Builds `ethm-wasm` for the browser: its size, and whether it gives the
//! bytes the native build gives.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use alloy_primitives::{Address, B256, Bytes, U256, hex};
use ethm_core::{
    BlockInput, ChangeList, FactStream, HintSet, LayoutSet, Prestate, RawBlock, TxView, decode,
    json, verify::Log, wire,
};
use ethm_eip8317::{Layout, LayoutEnvelope};
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use wasm_bindgen_cli_support::Bindgen;

use crate::{Result, root, wasm_simulation};

/// The most the module may weigh, raw and gzipped. A change that needs more
/// raises these in the same diff, so the growth is seen.
const LIMIT: Size = Size {
    raw: 1_300_000,
    gzipped: 400_000,
};

#[derive(clap::Args)]
pub(crate) struct SizeArgs {
    /// Also build this git ref and report the change against it.
    #[arg(long, value_name = "REF")]
    against: Option<String>,
}

#[derive(Clone, Copy)]
struct Size {
    raw: usize,
    gzipped: usize,
}

impl Size {
    fn of(module: &Path) -> Result<Self> {
        let bytes = fs::read(module)?;
        let mut gzip = GzEncoder::new(Vec::new(), Compression::best());
        gzip.write_all(&bytes)?;
        Ok(Self {
            raw: bytes.len(),
            gzipped: gzip.finish()?.len(),
        })
    }

    fn over(self, limit: Self) -> Option<String> {
        let one = |what: &str, size: usize, limit: usize| {
            (size > limit)
                .then(|| format!("{what} {} is over the limit of {}", kb(size), kb(limit)))
        };
        one("raw", self.raw, limit.raw).or_else(|| one("gzipped", self.gzipped, limit.gzipped))
    }
}

pub(crate) fn size(args: &SizeArgs) -> Result {
    let size = Size::of(&build(&root())?)?;
    let base = match &args.against {
        Some(base_ref) => Some((base_ref, size_at(base_ref)?)),
        None => None,
    };
    let line = |what: &str, of: fn(&Size) -> usize| {
        let now = of(&size);
        let mut line = format!("ethm_wasm.wasm {what}: {} ({now} bytes)", kb(now));
        if let Some((base_ref, base)) = &base {
            let base = of(base);
            let change = (now as f64 - base as f64) / base as f64 * 100.0;
            line += &format!(", {change:+.1}% against {} at {base_ref}", kb(base));
        }
        line
    };
    let report = [
        line("raw", |size| size.raw),
        line("gzipped", |size| size.gzipped),
    ]
    .join("\n");
    println!("{report}");
    if let Some(summary) = std::env::var_os("GITHUB_STEP_SUMMARY") {
        let mut summary = fs::OpenOptions::new().append(true).open(summary)?;
        writeln!(summary, "{}", report.replace('\n', "  \n"))?;
    }
    match size.over(LIMIT) {
        Some(problem) => Err(format!("ethm_wasm.wasm: {problem}").into()),
        None => Ok(()),
    }
}

/// The size of the module at another commit, built in a checkout of its own.
fn size_at(base_ref: &str) -> Result<Size> {
    let checkout = root().join("target/wasm-size-base");
    let path = checkout.to_string_lossy();
    let _ = git(&["worktree", "remove", "--force", &path]);
    git(&["worktree", "add", "--detach", &path, base_ref])?;
    let size = build(&checkout).and_then(|module| Size::of(&module));
    git(&["worktree", "remove", "--force", &path])?;
    size
}

/// Builds the module in `checkout` and says where it is.
fn build(checkout: &Path) -> Result<PathBuf> {
    let built = Command::new(env!("CARGO"))
        .args(["build", "--locked", "--package", "ethm-wasm"])
        .args(["--profile", "wasm", "--target", "wasm32-unknown-unknown"])
        .args(["--target-dir", "target"])
        .current_dir(checkout)
        .status()?;
    if !built.success() {
        return Err(format!("ethm-wasm did not build in {}", checkout.display()).into());
    }
    Ok(checkout.join("target/wasm32-unknown-unknown/wasm/ethm_wasm.wasm"))
}

/// P2: the module a browser loads gives the bytes the native build gives.
///
/// The package is left in `target/ethm-wasm`, for anything that imports it.
pub(crate) fn test() -> Result {
    let package = root().join("target/ethm-wasm");
    let _ = fs::remove_dir_all(&package);
    Bindgen::new()
        .input_path(build(&root())?)
        .web(true)?
        .typescript(true)
        .generate(&package)?;
    let manifest = json!({
        "name": "ethm-wasm",
        "version": env!("CARGO_PKG_VERSION"),
        "type": "module",
        "main": "ethm_wasm.js",
        "types": "ethm_wasm.d.ts",
    });
    fs::write(package.join("package.json"), manifest.to_string())?;

    let native = root().join("target/ethm-wasm-native.json");
    let tests = root().join("crates/ethm-wasm/tests");
    let cases: Vec<Value> = serde_json::from_slice(&fs::read(tests.join("cases.json"))?)?;
    let answers = cases.iter().map(answer).collect::<Result<Vec<_>>>()?;
    fs::write(&native, serde_json::to_vec(&answers)?)?;
    let simulation = root().join("target/ethm-wasm-simulation.json");
    fs::write(&simulation, wasm_simulation::case()?.to_string())?;

    let ran = Command::new("node")
        .args(["--test", "--test-reporter=spec"])
        .arg(tests.join("identical.test.mjs"))
        .arg(root().join("xtask/tests/simulation.test.mjs"))
        .env("ETHM_WASM", &package)
        .env("ETHM_NATIVE", &native)
        .env("ETHM_SIMULATION", &simulation)
        .current_dir(root())
        .status()
        .map_err(|error| format!("node: {error}"))?;
    if ran.success() {
        Ok(())
    } else {
        Err("the browser module and the native build do not agree".into())
    }
}

/// What the native build answers to one case, straight from `ethm-core`.
fn answer(case: &Value) -> Result<Value> {
    let stream = native(case).map_err(|error| format!("{}: {error}", case["name"]))?;
    Ok(json!({
        "stream_rlp": hex::encode_prefixed(stream.encode()),
        "projection": json::stream(&stream),
    }))
}

fn parsed<T: std::str::FromStr>(value: &Value) -> Result<T> {
    let text = value.as_str().ok_or("not a string")?;
    text.parse()
        .map_err(|_| format!("cannot read {text}").into())
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn native(case: &Value) -> Result<FactStream> {
    let fixtures = root().join("fixtures");
    let input = match case["block"].as_str() {
        Some(name) => recorded(&fixtures.join("blocks").join(name), &case["trusted"])?,
        None => simulated(&case["simulated"])?,
    };
    let mut layouts = LayoutSet::empty();
    for given in list(&case["layouts"]) {
        let file = fixtures.join(given["file"].as_str().ok_or("a layout has no file")?);
        let layout = Layout::parse(&fs::read(&file)?)?;
        let envelope = LayoutEnvelope::parse(&fs::read(file.with_extension("envelope.json"))?)?;
        layouts = layouts.assign(parsed(&given["account"])?, 0, layout, [envelope])?;
    }
    let preimages = list(&case["preimages"])
        .iter()
        .map(parsed)
        .collect::<Result<Vec<Bytes>>>()?;
    let mut prestate = Prestate::empty();
    for (account, slots) in case["prestate"]["slots"].as_object().into_iter().flatten() {
        for (slot, value) in slots.as_object().into_iter().flatten() {
            let account: Address = account.parse()?;
            prestate = prestate.with_slot(account, slot.parse::<U256>()?, parsed(value)?);
        }
    }
    let hints = HintSet::from_preimages(&input, &preimages);
    Ok(decode(&input, &layouts, &hints, &prestate))
}

fn recorded(file: &Path, trusted: &Value) -> Result<BlockInput> {
    let block: Value = serde_json::from_slice(&fs::read(file)?)?;
    let part = |name: &str| serde_json::to_vec(&block[name]);
    let (input, _) = RawBlock {
        chain_id: block["chain_id"].as_u64().ok_or("no chain id")?,
        hash: parsed(&block["block_hash"])?,
        header_rlp: &parsed::<Bytes>(&block["header_rlp"])?,
        change_list: &part("change_list")?,
        transactions: &part("transactions")?,
        receipts: &part("receipts")?,
    }
    .check()?;
    Ok(match trusted.as_bool() {
        Some(true) => input,
        _ => input.untrusted(),
    })
}

fn simulated(given: &Value) -> Result<BlockInput> {
    let rlp = wire::change_list_rlp(&serde_json::to_vec(&given["change_list"])?)?;
    let mut txs = Vec::new();
    for tx in list(&given["transactions"]) {
        let mut logs = Vec::new();
        for log in list(&tx["logs"]) {
            logs.push(Log {
                address: parsed(&log["address"])?,
                topics: list(&log["topics"])
                    .iter()
                    .map(parsed)
                    .collect::<Result<Vec<B256>>>()?,
                data: parsed(&log["data"])?,
            });
        }
        txs.push(TxView {
            to: Some(parsed(&tx["to"])?),
            input: parsed(&tx["input"])?,
            logs,
        });
    }
    Ok(BlockInput::simulated(
        given["chain_id"].as_u64().ok_or("no chain id")?,
        ChangeList::unverified(&rlp)?,
        txs,
    ))
}

fn git(args: &[&str]) -> Result {
    let ran = Command::new("git")
        .args(args)
        .current_dir(root())
        .output()?;
    if ran.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&ran.stderr).into())
    }
}

fn kb(bytes: usize) -> String {
    format!("{:.1} KB", bytes as f64 / 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_one_byte_over_a_limit_is_caught() {
        let limit = Size {
            raw: 2048,
            gzipped: 1024,
        };
        assert_eq!(limit.over(limit), None);
        let raw = Size { raw: 2049, ..limit };
        assert_eq!(
            raw.over(limit).as_deref(),
            Some("raw 2.0 KB is over the limit of 2.0 KB")
        );
        let gzipped = Size {
            gzipped: 1025,
            ..limit
        };
        assert!(gzipped.over(limit).is_some());
    }
}
