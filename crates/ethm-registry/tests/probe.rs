//! When a contract is asked for its own getters though a compiler already
//! gave a layout for its code.

mod common;

use std::{collections::BTreeMap, fs, sync::Arc};

use alloy_primitives::{Address, B256, address};
use common::{Scratch, fixtures};
use ethm_eip8317::{NameGrade, Status};
use ethm_registry::{LocalTree, Probed, from_source, plan, probe, seal};
use ethm_state::{
    BlockId, FixtureBackend, Network, RecordedHead, Source, SourceMatch, State, StatePoint, Store,
};
use serde_json::{Value, json};

const WETH: Address = address!("c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2");

/// Source that calls the first slot `name`.
fn source(code_hash: B256, name: &str) -> Source {
    Source {
        code_hash,
        matched: SourceMatch::Exact,
        name: "WETH9".into(),
        language: "Solidity".into(),
        compiler: "0.4.19".into(),
        abi: Value::Null,
        storage_layout: Some(json!({
            "storage": [{ "label": name, "slot": "0", "offset": 0, "type": "t_uint256" }],
            "types": { "t_uint256": {
                "encoding": "inplace", "label": "uint256", "numberOfBytes": "32" } },
        })),
        files: BTreeMap::new(),
    }
}

/// Two sources match the code exactly and say different things (sourcify
/// issue 2961). The contract itself can say more than either.
#[test]
fn a_getter_settles_what_twins_cannot() {
    let recording = fixtures().join("chains/mainnet-legacy");
    let chain = Arc::new(FixtureBackend::open(&recording, Network::Mainnet).unwrap());
    let state = State::new(
        Network::Mainnet,
        chain.clone(),
        Arc::new(RecordedHead(chain.clone())),
        chain,
        Store::new("/nowhere"),
    );
    let header = state.find(BlockId::Latest).unwrap();
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let rules = tree.rules().unwrap();
    let at = StatePoint::end(header.hash());
    let code_hash = state.code_identity(WETH, at, &rules).unwrap().code_hash;
    let calls = plan(&fs::read(recording.join("recording.json")).unwrap()).unwrap();
    let calls = calls.into_iter().find(|(contract, _)| *contract == WETH);
    let calls = calls.unwrap().1;
    let probe = || probe(&state, &header, WETH, &calls, "", &rules, &tree).unwrap();

    // One compiler layout with nothing against it says more than getters do.
    let one = from_source(&source(code_hash, "name")).unwrap();
    tree.add(&one).unwrap();
    assert_eq!(probe(), Probed::Known(one.layout.id()));

    tree.add(&from_source(&source(code_hash, "title")).unwrap())
        .unwrap();
    let Probed::Kept { layout, .. } = probe() else {
        panic!("the contract was not probed");
    };
    seal(&tree).unwrap();
    let pinned = scratch.read().unwrap();
    let chosen = pinned.layout(1, WETH, code_hash).unwrap().unwrap();
    assert_eq!(chosen.layout.id(), layout);
    assert_eq!(chosen.envelope.status(), Status::Active);
    let grades = chosen.envelope.name_grades("balanceOf");
    assert!(grades.contains(NameGrade::Getter));
}
