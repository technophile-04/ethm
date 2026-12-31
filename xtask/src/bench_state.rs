//! Measures what a warm daemon spends its time on, on recorded chains.
//!
//! Every number is the median of many runs on one thread with everything
//! already in memory, so no disk and no network is in it. Each task also
//! prints a line that a faster build must not change.

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, U256, address, keccak256};
use ethm_core::{ChangeList, Fact, HintSet, LayoutSet, Prestate, prepare_for, wire};
use ethm_state::{
    BlockId, Chain, DelegationRules, FixtureBackend, Journal, Listed, ProofBudget, RecordedHead,
    State, StateError, StatePoint, Store,
};
use ethm_views::{
    BlockEnv, ViewCall, ViewError, eval_at, follow, function, probe_getter, probe_layout,
};
use serde_json::{Value, json};

use crate::{Result, root};

/// The token of the recorded Hoodi blocks, and one holder of it.
const TOKEN: Address = address!("79a6e25e15181f8593b6f0c77e63665429d39312");
const HOLDER: &str = "0x1b4b1811f172ef5c313228a1046f0264bc361c8c";
/// The recorded Hoodi block in which its balance moves.
const MOVED: u64 = 4_320_594;
/// The journal at scale: twice what it keeps, so half of the blocks push an
/// older one out.
const BLOCKS: u64 = 512;
const SLOTS: u64 = 1_000;

fn state(name: &str, chain: Chain) -> Result<State> {
    let dir = root().join("fixtures/chains").join(name);
    let recording = Arc::new(FixtureBackend::open(dir, chain)?);
    let trust = Arc::new(RecordedHead(recording.clone()));
    let nowhere = Store::new(Path::new("/nowhere"));
    Ok(State::new(
        chain,
        recording.clone(),
        trust,
        recording,
        nowhere,
    ))
}

/// The median time of `work` over `runs`, after one run that is not counted.
fn median<T>(runs: usize, mut work: impl FnMut() -> Result<T>) -> Result<(Duration, T)> {
    let mut last = work()?;
    let mut times = Vec::with_capacity(runs);
    for _ in 0..runs {
        let clock = Instant::now();
        last = work()?;
        times.push(clock.elapsed());
    }
    times.sort_unstable();
    Ok((times[runs / 2], last))
}

fn print(what: &str, took: Duration, same: impl std::fmt::Display) {
    println!("{what:<44} {:>10.3} ms   {same}", took.as_secs_f64() * 1e3);
}

fn call(target: Address, text: &str) -> Result<ViewCall> {
    let mut words = text.split(' ');
    let signature = words.next().unwrap_or_default();
    let args: Vec<String> = words.map(str::to_owned).collect();
    Ok(ViewCall::new(
        target,
        function(signature, args.len(), None)?,
        &args,
    )?)
}

fn probes() -> Result {
    let dir = root().join("fixtures/chains/mainnet-legacy");
    let plan: Value = serde_json::from_slice(&std::fs::read(dir.join("recording.json"))?)?;
    let state = state("mainnet-legacy", Chain::Mainnet)?;
    let header = state.find(BlockId::Latest)?;
    let env = BlockEnv::of(&state, &header)?;
    let at = StatePoint::end(header.hash());
    let mut contracts = Vec::new();
    for one in plan["probes"].as_array().into_iter().flatten() {
        let contract: Address = one["contract"].as_str().ok_or("no `contract`")?.parse()?;
        let calls: Vec<ViewCall> = one["calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|text| call(contract, text.as_str().unwrap_or_default()))
            .collect::<Result<_>>()?;
        contracts.push((contract, calls));
    }
    let count: usize = contracts.iter().map(|(_, calls)| calls.len()).sum();
    let (took, said) = median(25, || {
        let mut said = String::new();
        for call in contracts.iter().flat_map(|(_, calls)| calls) {
            let probe = probe_getter(state.at(at)?, &env, &call.spec)?;
            said += &format!("{:?}", probe.getter);
        }
        Ok(keccak256(said))
    })?;
    print(&format!("probe_getter, {count} functions"), took, said);
    let rules = DelegationRules::default();
    let (took, said) = median(25, || {
        let mut files = Vec::new();
        for (contract, calls) in &contracts {
            let identity = state.code_identity(*contract, at, &rules)?;
            let probed = probe_layout(state.at(at)?, &env, &identity, calls)?;
            files.extend(probed.file);
            files.extend(probed.envelope.to_json());
        }
        Ok(keccak256(files))
    })?;
    print(
        &format!("probe_layout, {} contracts", contracts.len()),
        took,
        said,
    );
    Ok(())
}

/// Decodes a block for the writes of some accounts, as the daemon does.
fn facts(
    state: &State,
    block: &Listed,
    asked: &[Address],
) -> std::result::Result<Vec<Fact>, StateError> {
    let (layouts, hints) = (LayoutSet::empty(), HintSet::default());
    let block = state.block(block.header.hash())?;
    let prepared = prepare_for(&block.input, &layouts, &hints, asked);
    let prestate = state.prestate(&block, &prepared.needs(), asked, ProofBudget::ASKED)?;
    Ok(prepared.decode(&prestate).facts)
}

#[derive(Debug, thiserror::Error)]
enum Failed {
    #[error(transparent)]
    View(#[from] ViewError),
    #[error(transparent)]
    State(#[from] StateError),
}

fn views() -> Result {
    let state = state("hoodi-views", Chain::Hoodi)?;
    let last = state.find(BlockId::Latest)?;
    let chain = state.range(last.number() - 7, &last)?;
    let tokens = call(TOKEN, &format!("balanceOf(address)(uint256) {HOLDER}"))?;
    let first = eval_at(&state, &chain[0], &tokens.spec)?;
    let blocks = state.lists(&chain[1..])?;
    let (took, said) = median(101, || {
        let followed = follow(
            &state,
            &tokens.spec,
            first.clone(),
            &blocks,
            |block, accounts| {
                let asked: Vec<Address> = accounts.iter().copied().collect();
                facts(&state, block, &asked).map_err(Failed::from)
            },
        )?;
        Ok(keccak256(serde_json::to_vec(&followed.deltas)?))
    })?;
    print(&format!("follow, {} blocks", blocks.len()), took, said);

    let moved = blocks
        .iter()
        .find(|block| block.header.number() == MOVED)
        .ok_or("the block is not recorded")?;
    let moved = state.block(moved.header.hash())?;
    let (took, count) = median(101, || {
        let (layouts, hints) = (LayoutSet::empty(), HintSet::default());
        let said = prepare_for(&moved.input, &layouts, &hints, &[TOKEN]);
        let said = said.decode(&Prestate::empty());
        let ids: Vec<B256> = said.facts.iter().map(Fact::id).collect();
        Ok(keccak256(ids.concat()))
    })?;
    print("decode, one contract of a block", took, count);
    Ok(())
}

/// A block that writes `SLOTS` slots: half of them are written in every
/// block, and nobody wrote the others before.
fn list(number: u64) -> Result<ChangeList> {
    let slots: Vec<Value> = (0..SLOTS)
        .map(|slot| {
            let slot = if slot < SLOTS / 2 {
                slot
            } else {
                number * SLOTS + slot
            };
            json!({ "slot": format!("{slot:#x}"), "slotChanges": [
                { "blockAccessIndex": "0x1", "postValue": format!("{number:#x}") }
            ]})
        })
        .collect();
    let list = json!([{
        "address": Address::ZERO, "storageChanges": slots, "storageReads": [],
        "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
    }]);
    let rlp = wire::change_list_rlp(&serde_json::to_vec(&list)?)?;
    Ok(ChangeList::unverified(&rlp)?)
}

fn journal() -> Result {
    let hash = |number: u64| B256::from(U256::from(number));
    let mut journal = Journal::new();
    let mut times = Vec::new();
    for number in 1..=BLOCKS {
        let list = list(number)?;
        let clock = Instant::now();
        journal.advance(number, hash(number), hash(number - 1), &list);
        if number > BLOCKS / 2 {
            times.push(clock.elapsed());
        }
    }
    times.sort_unstable();
    print(
        &format!("Journal::advance, {SLOTS} slots a block"),
        times[times.len() / 2],
        format!("{} blocks held", journal.blocks().count()),
    );
    Ok(())
}

pub(crate) fn run() -> Result {
    probes()?;
    views()?;
    journal()
}
