//! Measures the key search on recorded blocks kept outside the repo.
//!
//! The benchmark blocks are tens of megabytes, so they are not fixtures. The
//! task reads them where they are, checks each block's transactions and
//! receipts against its header, decodes it with no layout and no hint, and
//! counts how many storage writes got a place.

use std::{collections::BTreeMap, fs, path::PathBuf, time::Instant};

use alloy_primitives::{Address, B256, Bytes, U256};
use alloy_rlp::Encodable;
use ethm_core::{
    BlockInput, ChangeList, HintSet, LayoutSet, Prestate, Subject, decode, verify, wire,
};
use serde_json::Value;

use crate::Result;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// A directory with `bals.json` (block number to `eth_getBlockAccessList`
    /// result) and `rc.json` (a list of `[number, full block, receipts]`).
    #[arg(long, value_name = "DIR")]
    blocks: PathBuf,
    /// Contract code to search for namespace bases: `{"contracts": {address:
    /// {"code", "targets"}}, "impls": {address: code}}`.
    #[arg(long, value_name = "FILE")]
    codes: Option<PathBuf>,
    /// Writes an earlier measurement left without a place, as a list of
    /// `{"n", "addr", "slot", "rung"}`, to report how many of each rung are
    /// placed now.
    #[arg(long, value_name = "FILE")]
    residual: Option<PathBuf>,
    /// Write every write that got no place here, one `block account slot`
    /// per line.
    #[arg(long, value_name = "FILE")]
    unplaced: Option<PathBuf>,
    /// The chain the blocks are from.
    #[arg(long, default_value_t = 1)]
    chain_id: u64,
}

/// A slot below this counts as a fixed position: a place by itself, with no
/// hash to check. The key search uses the same line.
const FIXED_BELOW: u64 = 1 << 32;

#[derive(Default)]
struct Tally {
    writes: u64,
    hashed: u64,
    fixed: u64,
}

impl Tally {
    fn line(&self) -> String {
        let share = |part: u64| 100.0 * part as f64 / self.writes.max(1) as f64;
        let unplaced = self.writes - self.hashed - self.fixed;
        format!(
            "{} writes: {} behind a checked hash ({:.2}%), {} at a fixed slot ({:.2}%), {} unplaced ({:.2}%), placed {:.2}%",
            self.writes,
            self.hashed,
            share(self.hashed),
            self.fixed,
            share(self.fixed),
            unplaced,
            share(unplaced),
            share(self.hashed + self.fixed),
        )
    }
}

fn prestate(file: &PathBuf) -> Result<Prestate> {
    let codes: Value = serde_json::from_slice(&fs::read(file)?)?;
    let code = |value: &Value| -> Result<Bytes> { Ok(serde_json::from_value(value.clone())?) };
    let mut prestate = Prestate::empty();
    let contracts = codes["contracts"]
        .as_object()
        .ok_or("the codes file has no contracts")?;
    for (address, contract) in contracts {
        // A proxy runs its implementation's code, and the namespaces are in
        // that code.
        let runs = contract["targets"]
            .as_array()
            .and_then(|targets| targets.last())
            .and_then(|target| target[1].as_str())
            .map(|target| &codes["impls"][target])
            .filter(|code| code.is_string())
            .unwrap_or(&contract["code"]);
        prestate = prestate.with_code(address.parse::<Address>()?, code(runs)?);
    }
    Ok(prestate)
}

pub(crate) fn run(args: &Args) -> Result {
    let change_lists: Value = serde_json::from_slice(&fs::read(args.blocks.join("bals.json"))?)?;
    let blocks: Vec<Value> = serde_json::from_slice(&fs::read(args.blocks.join("rc.json"))?)?;
    let prestate = match &args.codes {
        Some(file) => prestate(file)?,
        None => Prestate::empty(),
    };

    let mut total = Tally::default();
    // (block, account, slot) of every write that got a place.
    let mut placed: BTreeMap<(u64, Address, U256), bool> = BTreeMap::new();
    let mut slowest = 0.0_f64;
    let started = Instant::now();
    for entry in &blocks {
        let number = entry[0].as_str().ok_or("a block has no number")?;
        let mut header = entry[1].clone();
        let transactions = header["transactions"].take();
        let hash: B256 = serde_json::from_value(header["hash"].clone())?;
        let mut header_rlp = Vec::new();
        serde_json::from_value::<alloy_consensus::Header>(header)?.encode(&mut header_rlp);
        let header = verify::header(&header_rlp, hash)?;
        let transactions = verify::transactions(
            &wire::transactions_2718(&serde_json::to_vec(&transactions)?)?,
            &header,
        )?;
        let receipts = verify::receipts(
            &wire::receipts_2718(&serde_json::to_vec(&entry[2])?)?,
            &header,
        )?;
        let rlp = wire::change_list_rlp(&serde_json::to_vec(&change_lists[number])?)?;
        let input = match header.change_list_hash() {
            Some(_) => BlockInput::checked(
                args.chain_id,
                &header,
                verify::change_list(&rlp, &header)?,
                &transactions,
                &receipts,
            )?,
            None => BlockInput::unverified(
                args.chain_id,
                &header,
                ChangeList::unverified(&rlp)?,
                &transactions,
                &receipts,
            )?,
        };

        let clock = Instant::now();
        let stream = decode(&input, &LayoutSet::empty(), &HintSet::default(), &prestate);
        let seconds = clock.elapsed().as_secs_f64();
        slowest = slowest.max(seconds);

        let mut tally = Tally::default();
        for fact in &stream.facts {
            let Subject::Storage(slot) = fact.subject else {
                continue;
            };
            tally.writes += 1;
            let hashed = fact.path.as_ref().is_some_and(|path| path.has_hash_step());
            // A fixed slot is a low position. With no layout a Fact has a
            // path only when a hash leads to its slot, so nothing else is
            // counted as placed.
            let fixed = !hashed && slot < U256::from(FIXED_BELOW);
            tally.hashed += u64::from(hashed);
            tally.fixed += u64::from(fixed);
            placed.insert((header.number(), fact.account, slot), hashed || fixed);
        }
        println!("{number}  {seconds:5.2} s  {}", tally.line());
        total.writes += tally.writes;
        total.hashed += tally.hashed;
        total.fixed += tally.fixed;
    }
    println!(
        "total  {:5.2} s (slowest block {slowest:.2} s)  {}",
        started.elapsed().as_secs_f64(),
        total.line()
    );

    if let Some(file) = &args.unplaced {
        let lines: Vec<String> = placed
            .iter()
            .filter(|(_, placed)| !**placed)
            .map(|((block, account, slot), _)| format!("{block} {account:#x} {slot:#066x}"))
            .collect();
        fs::write(file, lines.join("\n") + "\n")?;
    }
    println!(
        "distinct slots: {} of {} placed ({:.2}%)",
        placed.values().filter(|placed| **placed).count(),
        placed.len(),
        100.0 * placed.values().filter(|placed| **placed).count() as f64
            / placed.len().max(1) as f64
    );

    if let Some(file) = &args.residual {
        let rows: Vec<Value> = serde_json::from_slice(&fs::read(file)?)?;
        let mut rungs: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
        for row in &rows {
            let key = (
                row["n"]
                    .as_str()
                    .ok_or("a row has no block")?
                    .parse::<u64>()?,
                row["addr"]
                    .as_str()
                    .ok_or("a row has no account")?
                    .parse::<Address>()?,
                row["slot"]
                    .as_str()
                    .ok_or("a row has no slot")?
                    .parse::<U256>()?,
            );
            let rung = rungs.entry(row["rung"].as_u64().unwrap_or(0)).or_default();
            rung.0 += 1;
            rung.1 += u64::from(placed.get(&key).copied().unwrap_or(false));
        }
        for (rung, (rows, placed)) in rungs {
            println!("residual rung {rung}: {placed} of {rows} placed");
        }
    }
    Ok(())
}
