//! Measures the key search on recorded blocks kept outside the repo.
//!
//! The benchmark blocks are tens of megabytes, so they are not fixtures. The
//! task reads them where they are, checks each block's transactions and
//! receipts against its header, decodes it with no layout and no hint, and
//! counts how many storage writes got a place. It decodes them twice, on one
//! thread and on every core, and the two must give the same bytes. Both times
//! cover decoding alone: the bytes are written and hashed off the clock. The
//! last hash it prints covers every stream, so two machines compare one line.

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Instant,
};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_core::{
    BlockInput, FIXED_BELOW, FactStream, HintSet, LayoutSet, PlaceGrade, Prestate, RawBlock,
    Recipe, Recipes, prepare,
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
    /// A directory of recipes to search with after the profile. The time and
    /// the stream hashes are then those with the recipes.
    #[arg(long, value_name = "DIR")]
    recipes: Option<PathBuf>,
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

fn recipes(dir: &PathBuf) -> Result<Recipes> {
    let mut recipes = Vec::new();
    for file in fs::read_dir(dir)? {
        let path = file?.path();
        let recipe = Recipe::parse(&fs::read(&path)?);
        recipes.push(recipe.map_err(|error| format!("{}: {error}", path.display()))?);
    }
    Ok(Recipes::new(recipes)?)
}

/// Reads and checks every block, so a pass over them measures decoding and
/// nothing else.
fn blocks(args: &Args) -> Result<Vec<BlockInput>> {
    let change_lists: Value = serde_json::from_slice(&fs::read(args.blocks.join("bals.json"))?)?;
    let blocks: Vec<Value> = serde_json::from_slice(&fs::read(args.blocks.join("rc.json"))?)?;
    let mut inputs = Vec::new();
    for entry in &blocks {
        let number = entry[0].as_str().ok_or("a block has no number")?;
        let mut header = entry[1].clone();
        let transactions = header["transactions"].take();
        let hash: B256 = serde_json::from_value(header["hash"].clone())?;
        let header_rlp = ethm_core::wire::header_rlp(&serde_json::to_vec(&header)?)?;
        let (input, _) = RawBlock {
            chain_id: args.chain_id,
            hash,
            header_rlp: &header_rlp,
            change_list: &serde_json::to_vec(&change_lists[number])?,
            transactions: &serde_json::to_vec(&transactions)?,
            receipts: &serde_json::to_vec(&entry[2])?,
        }
        .check()?;
        inputs.push(input);
    }
    Ok(inputs)
}

/// Decodes every block on as many threads as the machine has, each block on
/// one, and gives the streams in block order.
fn on_every_core(
    inputs: &[BlockInput],
    decode: impl Fn(&BlockInput) -> FactStream + Sync,
) -> Vec<FactStream> {
    let next = AtomicUsize::new(0);
    let streams = Mutex::new(BTreeMap::new());
    let threads = thread::available_parallelism().map_or(1, usize::from);
    thread::scope(|scope| {
        for _ in 0..threads.min(inputs.len()) {
            scope.spawn(|| {
                while let Some((position, input)) = {
                    let position = next.fetch_add(1, Ordering::Relaxed);
                    inputs.get(position).map(|input| (position, input))
                } {
                    let stream = decode(input);
                    streams
                        .lock()
                        .expect("no thread panicked")
                        .insert(position, stream);
                }
            });
        }
    });
    streams
        .into_inner()
        .expect("no thread panicked")
        .into_values()
        .collect()
}

pub(crate) fn run(args: &Args) -> Result {
    let inputs = blocks(args)?;
    let prestate = match &args.codes {
        Some(file) => prestate(file)?,
        None => Prestate::empty(),
    };
    let (layouts, hints) = (LayoutSet::empty(), HintSet::default());
    let recipes = match &args.recipes {
        Some(dir) => recipes(dir)?,
        None => Recipes::default(),
    };
    let decode = |input: &BlockInput| {
        let prepared = prepare(input, &layouts, &hints);
        let computed = prepared.unplaced().recipe_hints(&recipes);
        prepared.hinted(computed).decode(&prestate)
    };

    let mut total = Tally::default();
    // (block, account, slot) of every write, and whether it got a place.
    let mut placed: BTreeMap<(u64, Address, U256), bool> = BTreeMap::new();
    let mut hashes = Vec::new();
    let (mut seconds, mut slowest) = (0.0_f64, 0.0_f64);
    for input in &inputs {
        let clock = Instant::now();
        let stream = decode(input);
        let took = clock.elapsed().as_secs_f64();
        seconds += took;
        slowest = slowest.max(took);
        hashes.push(stream.hash());

        let mut tally = Tally::default();
        for fact in &stream.facts {
            let Some(storage) = fact.storage() else {
                continue;
            };
            let hashed = storage.place() == PlaceGrade::Hash;
            let fixed = !hashed && storage.slot < U256::from(FIXED_BELOW);
            tally.writes += 1;
            tally.hashed += u64::from(hashed);
            tally.fixed += u64::from(fixed);
            placed.insert(
                (input.number(), fact.account, storage.slot),
                hashed || fixed,
            );
        }
        println!("{}  {took:5.3} s  {}", input.number(), tally.line());
        total.writes += tally.writes;
        total.hashed += tally.hashed;
        total.fixed += tally.fixed;
    }
    println!("total  {}", total.line());
    println!("one thread:   {seconds:.3} s, slowest block {slowest:.3} s");

    let clock = Instant::now();
    let again = on_every_core(&inputs, decode);
    println!(
        "every core:   {:.3} s on {} threads",
        clock.elapsed().as_secs_f64(),
        thread::available_parallelism().map_or(1, usize::from)
    );
    if !again
        .iter()
        .map(FactStream::hash)
        .eq(hashes.iter().copied())
    {
        return Err("decoding the same blocks twice gave different bytes".into());
    }
    println!("stream hashes: {}", keccak256(hashes.concat()));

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
