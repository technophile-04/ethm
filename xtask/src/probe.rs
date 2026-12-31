//! Asks a contract's getters which slots they return, on a live chain or a
//! recorded one.

use std::{path::Path, sync::Arc};

use alloy_primitives::{Address, B256};
use ethm_state::{
    BlockId, DelegationRules, FixtureBackend, Network, RecordedHead, RpcUntrusted, Sourcify, State,
    StatePoint, Store, VerifiedRpc,
};
use ethm_views::{BlockEnv, ViewCall, function, probe_getter, probe_layout};
use serde_json::Value;

use crate::{Result, root};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// A recording in fixtures/chains with `probes`.
    name: String,
}

/// Prints what the probes of a recording say, from the recording alone.
pub(crate) fn run(args: &Args) -> Result {
    let dir = root().join("fixtures/chains").join(&args.name);
    let plan: Value = serde_json::from_slice(&std::fs::read(dir.join("recording.json"))?)?;
    recorded(&plan, &dir)
}

/// Runs the probes on a recording.
pub(crate) fn recorded(plan: &Value, dir: &Path) -> Result {
    let network: Network = plan["network"].as_str().ok_or("no `network`")?.parse()?;
    let chain = Arc::new(FixtureBackend::open(dir, network)?);
    let trust = Arc::new(RecordedHead(chain.clone()));
    // Nothing is kept, so it reads the recording and nothing else.
    let nowhere = Store::new(Path::new("/nowhere"));
    probe(
        plan,
        &State::new(network, chain.clone(), trust, chain, nowhere),
        BlockId::Latest,
    )
}

/// Runs the probes on the node of a plan, and keeps what it served in
/// `cache`.
pub(crate) fn live(plan: &Value, cache: &Path, latest: B256) -> Result {
    let network: Network = plan["network"].as_str().ok_or("no `network`")?.parse()?;
    let rpc = plan["rpc"].as_str().ok_or("no `rpc`")?;
    let state = State::new(
        network,
        Arc::new(VerifiedRpc::new(network, rpc, None)),
        Arc::new(RpcUntrusted),
        Arc::new(Sourcify::default()),
        Store::new(cache),
    );
    probe(plan, &state, BlockId::Hash(latest))
}

fn probe(plan: &Value, state: &State, at: BlockId) -> Result {
    let header = state.find(at)?;
    let number = header.number();
    let env = BlockEnv::of(state, &header)?;
    let reader = state.at(StatePoint::end(header.hash()))?;
    for one in plan["probes"].as_array().into_iter().flatten() {
        let contract: Address = one["contract"].as_str().ok_or("no `contract`")?.parse()?;
        println!("{} {contract} at block {number}", state.network());
        let mut calls = Vec::new();
        for call in one["calls"].as_array().into_iter().flatten() {
            let mut words = call.as_str().ok_or("a call is not text")?.split(' ');
            let signature = words.next().unwrap_or_default();
            let args: Vec<String> = words.map(str::to_owned).collect();
            let function = function(signature, args.len(), None)?;
            calls.push(ViewCall::new(contract, function, &args)?);
        }
        for call in &calls {
            let probe = probe_getter(reader, &env, &call.spec)?;
            let said = match &probe.getter {
                Ok(getter) => format!(
                    "getter of slot {:#x}, bits {}-{}: {:?}",
                    getter.slot,
                    getter.lo,
                    getter.lo + getter.bits - 1,
                    getter.path
                ),
                Err(reason) => format!("only a View: {reason}"),
            };
            println!("  {}  {said}", call.function.signature());
        }
        let identity =
            state.code_identity(contract, reader.point(), &DelegationRules::default())?;
        let probed = probe_layout(reader, &env, &identity, &calls)?;
        for (function, reason) in &probed.left_out {
            println!("  not in the layout: {function}, because {reason}");
        }
        println!("  layout {}", String::from_utf8_lossy(&probed.file));
        println!(
            "  envelope {}",
            String::from_utf8_lossy(&probed.envelope.to_json())
        );
    }
    Ok(())
}
