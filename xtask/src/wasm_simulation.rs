//! A simulation that ran here, as a wallet hands its own to `ethm-wasm`.
//!
//! The module has no EVM. A wallet runs a transaction with its own and gives
//! what was written and what was hashed to `decodeSimulated`, which is there
//! for that. `cargo xtask wasm-test` does the same with a run of `ethm-views`.

use std::{collections::BTreeMap, fs, sync::Arc};

use alloy_primitives::{Address, B256, U256, hex};
use ethm_core::{LayoutSet, decode, json as projection};
use ethm_eip8317::{Layout, LayoutEnvelope};
use ethm_providers::{
    BlockRef, ETH, MAINNET, NextBlock, Pinned, ReplayRpc, Rpc, StateOverrides, Unsent,
};
use ethm_views::{Basis, BlockEnv, Outcome, Simulation, ToldState, simulate};
use serde_json::{Value, json};

use crate::{Result, root};

const RECORDING: &str = "fixtures/rpc/mainnet-sim.json.gz";
/// The names of USDC, whose proxy has the state.
const LAYOUT: &str = "fixtures/layouts/eip-8317/example-usdc-v2-2.json";
const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";

/// What the module is given, and what the native build says of the same run.
pub(crate) fn case() -> Result<Value> {
    let (ran, sent) = run()?;
    let file = fs::read(root().join(LAYOUT))?;
    let envelope = fs::read(root().join(LAYOUT).with_extension("envelope.json"))?;
    let account: Address = USDC.parse()?;
    let layouts = LayoutSet::empty().assign(
        account,
        0,
        Layout::parse(&file)?,
        [LayoutEnvelope::parse(&envelope)?],
    )?;
    let (input, hints, prestate) = ran.decodable(MAINNET.chain_id, &sent);
    let stream = decode(&input, &layouts, &hints, &prestate);

    let preimages = ran.runs.iter().flat_map(|run| &run.preimages);
    Ok(json!({
        "simulated": {
            "chain_id": MAINNET.chain_id,
            "change_list": change_list(&ran),
            "transactions": transactions(&ran, &sent),
        },
        "given": {
            "layouts": [{
                "account": account,
                "file": serde_json::from_slice::<Value>(&file)?,
                "envelope": serde_json::from_slice::<Value>(&envelope)?,
            }],
            "preimages": preimages.collect::<Vec<_>>(),
            "prestate": { "slots": before(&ran) },
        },
        "native": {
            "stream_rlp": hex::encode_prefixed(stream.encode()),
            "projection": projection::stream(&stream),
        },
    }))
}

/// An allowance and the swap that uses it, on the state of a recorded block.
fn run() -> Result<(Simulation, Vec<Unsent>)> {
    let replay = Arc::new(ReplayRpc::open(&root().join(RECORDING))?);
    let recording = replay.recording();
    let at = Pinned {
        number: recording.block,
        hash: recording.block_hash.parse()?,
    };
    // The calls as they went to the node, which are the ones it has state for.
    let asked = recording.exchanges.iter().filter_map(|it| {
        let calls = it.params[0]["blockStateCalls"][0]["calls"].as_array()?;
        (it.method == "eth_simulateV1" && calls.len() == 2).then_some(calls)
    });
    let calls = asked.into_iter().next().ok_or("no bundle is recorded")?;
    let sent = calls.iter().map(unsent).collect::<Result<Vec<_>>>()?;

    let rpc = Rpc::new(replay.clone(), None);
    let head = rpc.head(BlockRef::Hash(at.hash))?;
    let next = NextBlock::after(
        head.number,
        head.timestamp,
        head.gas_limit,
        head.beneficiary,
    );
    let env = BlockEnv::told_after(&MAINNET, at, next).ok_or("mainnet has known rules")?;
    let state = ToldState::new(rpc, at);
    let ran = simulate(Basis::Told(&state), &env, &StateOverrides::default(), &sent)?;
    let is_done = |outcome: &Outcome| matches!(outcome, Outcome::Returned(_));
    if ran.runs.len() != sent.len() || !ran.runs.iter().all(|it| is_done(&it.outcome)) {
        return Err(format!("the recorded swap did not go through: {:?}", ran.runs).into());
    }
    Ok((ran, sent))
}

fn unsent(call: &Value) -> Result<Unsent> {
    let text = |name: &str| call[name].as_str().ok_or(format!("a call has no {name}"));
    Ok(Unsent {
        from: text("from")?.parse()?,
        to: Some(text("to")?.parse()?),
        value: text("value")?.parse()?,
        data: text("input")?.parse()?,
        ..Unsent::default()
    })
}

/// The writes in the shape of `eth_getBlockAccessList`.
fn change_list(ran: &Simulation) -> Value {
    let mut accounts: BTreeMap<Address, BTreeMap<U256, Vec<Value>>> = BTreeMap::new();
    for (index, run) in (1..).zip(&ran.runs) {
        for it in &run.writes {
            let change = json!({ "index": format!("{index:#x}"), "value": B256::from(it.after) });
            let slots = accounts.entry(it.account).or_default();
            slots.entry(it.slot).or_default().push(change);
        }
    }
    let account = |(address, slots): (Address, BTreeMap<U256, Vec<Value>>)| {
        let slot = |(slot, changes)| json!({ "key": B256::from(slot), "changes": changes });
        json!({
            "address": address,
            "storageChanges": slots.into_iter().map(slot).collect::<Vec<_>>(),
            "storageReads": [],
            "balanceChanges": [],
            "nonceChanges": [],
            "codeChanges": [],
        })
    };
    accounts.into_iter().map(account).collect()
}

fn transactions(ran: &Simulation, sent: &[Unsent]) -> Value {
    let one = |(run, sent): (&ethm_views::Ran, &Unsent)| {
        let logs = run.logs.iter().filter(|it| it.address != ETH);
        let log = |it: &ethm_providers::SimulatedLog| json!({ "address": it.address, "topics": it.topics, "data": it.data });
        json!({ "to": sent.to, "input": sent.data, "logs": logs.map(log).collect::<Vec<_>>() })
    };
    ran.runs.iter().zip(sent).map(one).collect()
}

/// What each slot held before the first write to it.
fn before(ran: &Simulation) -> Value {
    let mut slots: BTreeMap<Address, BTreeMap<String, String>> = BTreeMap::new();
    for it in ran.runs.iter().flat_map(|run| &run.writes) {
        let account = slots.entry(it.account).or_default();
        let slot = format!("{:#x}", it.slot);
        account.entry(slot).or_insert(format!("{:#x}", it.before));
    }
    json!(slots)
}
