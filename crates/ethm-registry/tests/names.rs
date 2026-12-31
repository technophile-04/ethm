//! A name that live writes cannot tell from another one, and the contract's
//! own getter can.

mod common;

use std::{fs, sync::Arc};

use alloy_primitives::{Address, address};
use common::{Scratch, fixtures};
use ethm_eip8317::{ContradictionKind, Layout, LayoutEnvelope, NameGrade};
use ethm_registry::{Converted, LocalTree, Said, check_names, note_names, plan};
use ethm_state::{BlockId, FixtureBackend, Network, RecordedHead, State, StatePoint, Store};
use serde_json::json;

const WETH: Address = address!("c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2");

/// Both mappings of WETH start with an address, so every write of either
/// agrees with the other's name. This layout calls the balances, in slot 3,
/// allowances.
#[test]
fn a_wrong_name_that_every_write_agrees_with_is_found_and_loses_its_grade() {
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
    let identity = state.code_identity(WETH, at, &rules).unwrap();
    let calls = plan(&fs::read(recording.join("recording.json")).unwrap()).unwrap();
    let calls = calls.into_iter().find(|(contract, _)| *contract == WETH);
    let calls = calls.unwrap().1;

    let value = |label: &str, kind: &str, bytes: &str| json!({ "encoding": "inplace", "decodeAs": kind, "label": label, "numberOfBytes": bytes });
    let file = json!({
        "compiler": { "language": "Solidity", "version": "0.4.19" },
        "context": { "codeHashes": [identity.code_hash] },
        "storage": [
            { "label": "_allowances", "slot": "3", "type": "t_mapping" },
            { "label": "decimals", "slot": "2", "type": "t_uint8" },
        ],
        "types": {
            "t_address": value("address", "address", "20"),
            "t_uint8": value("uint8", "uint", "1"),
            "t_uint256": value("uint256", "uint", "32"),
            "t_mapping": { "encoding": "mapping", "label": "mapping(address => uint256)",
                "numberOfBytes": "32", "key": "t_address", "value": "t_uint256" },
        },
    });
    let file = file.to_string().into_bytes();
    let layout = Layout::parse(&file).unwrap();
    let live = json!({ "live": { "writes": 900, "blocks": 90, "contradictions": 0 } });
    let envelope = json!({
        "envelope": 1, "layout": layout.id().0, "code_hash": identity.code_hash,
        "part": "account", "status": "active",
        "entries": { "_allowances": live, "decimals": live },
    });
    let envelope = LayoutEnvelope::parse(envelope.to_string().as_bytes()).unwrap();
    tree.add(&Converted {
        file: file.clone(),
        layout: layout.clone(),
        envelope,
    })
    .unwrap();

    let checks = check_names(&state, &header, &identity, &layout, &calls, "").unwrap();
    let said: Vec<(&str, bool)> = checks
        .iter()
        .map(|check| (&*check.entry, check.said == Said::Agrees))
        .collect();
    assert_eq!(said, [("_allowances", false), ("decimals", true)]);
    assert!(matches!(checks[0].said, Said::Differs(_)), "{checks:?}");

    let note = || {
        let at = (1, &header, WETH);
        note_names(&tree, at, identity.code_hash, &layout, &checks).unwrap()
    };
    assert_eq!(note(), ["_allowances"]);
    let files = scratch.files();
    assert!(note().is_empty());
    assert_eq!(scratch.files(), files);

    let kept = tree.candidates(identity.code_hash).unwrap().remove(0);
    assert_eq!(
        kept.envelope.contradictions()[0].kind,
        ContradictionKind::GetterMismatch
    );
    assert!(kept.envelope.name_grades("_allowances").is_empty());
    let right = kept.envelope.name_grades("decimals");
    assert!(right.contains(NameGrade::Tested));

    // What was shown before, in another way, is no reason to leave it out. A
    // compiler's name stays, also while a twin takes the grade from it.
    let shown = |kind: &str| {
        json!([{ "kind": kind, "entry": "_allowances", "block": 1, "idx": 1,
            "account": WETH, "slot": "0x3", "mask": "0x0" }])
    };
    let exact = json!({ "source": "sourcify", "match": "exact" });
    for (build, before, noted) in [
        (None, "unexplained_bits", &["_allowances"][..]),
        (Some(&exact), "twin", &[]),
    ] {
        let scratch = Scratch::new();
        let tree = LocalTree::new(&scratch.0);
        let mut envelope = json!({
            "envelope": 1, "layout": layout.id().0, "code_hash": identity.code_hash,
            "part": "account", "status": "contradicted", "contradictions": shown(before),
        });
        if let Some(build) = build {
            envelope["build"] = build.clone();
        }
        tree.add(&Converted {
            file: file.clone(),
            layout: layout.clone(),
            envelope: LayoutEnvelope::parse(envelope.to_string().as_bytes()).unwrap(),
        })
        .unwrap();
        let note = || {
            let at = (1, &header, WETH);
            note_names(&tree, at, identity.code_hash, &layout, &checks).unwrap()
        };
        assert_eq!(note(), noted, "{before}");
        assert!(note().is_empty(), "{before}");
    }
}
