//! Which layouts nobody compiled earn `tested`: one that says what a token
//! keeps does, and those made to explain every bit do not.

mod common;

use std::{fs, process::Command};

use alloy_primitives::{Address, B256, Bytes, U256, address, keccak256};
use common::{Scratch, fixtures};
use ethm_core::Prestate;
use ethm_eip8317::{HashOrder, NameGrade, SlotPath};
use ethm_registry::{Gate, Judged, LocalTree, Proposal, Reason, seal};
use ethm_state::{HeaderFrom, Network, RecordedBlock, ServedBlock};
use serde_json::{Value, json};

const TOKEN: Address = address!("1519199eeb1bcc4b09b3ed5ed65a03280d6ceb53");
const CODE: &[u8] = &[0x60, 0x00];

fn holder(n: u64) -> Address {
    Address::from_word(keccak256(n.to_be_bytes()))
}

fn word(of: Address) -> U256 {
    U256::from_be_slice(of.as_slice())
}

/// The slot of a value in a mapping.
fn keyed(slot: u64, key: U256) -> U256 {
    let path = SlotPath::slot(U256::from(slot));
    path.word_key(key, HashOrder::KeySlot).eval()
}

/// Block `n` of a chain with one contract in it. Each `(slot, values)` is
/// written once by each of its transactions.
fn block(n: u64, parent: B256, writes: &[(U256, Vec<U256>)]) -> RecordedBlock {
    let mut writes = writes.to_vec();
    writes.sort();
    let slots: Vec<Value> = writes
        .iter()
        .map(|(slot, values)| {
            let changes = values.iter().enumerate().map(|(at, value)| {
                json!({ "blockAccessIndex": format!("{:#x}", at + 1), "postValue": value })
            });
            json!({ "slot": slot, "changes": changes.collect::<Vec<_>>() })
        })
        .collect();
    // The first two holders send a transaction each, and the others are only
    // looked at. That is what shows their addresses.
    let sends = |who: Address| match (0..2).find(|n| holder(*n) == who) {
        Some(n) => json!([{ "blockAccessIndex": format!("{:#x}", n + 1), "postNonce": "0x1" }]),
        None => json!([]),
    };
    let mut accounts: Vec<Value> = (0..4)
        .map(|n| (holder(n), Vec::new()))
        .chain([(TOKEN, slots)])
        .map(|(account, slots)| {
            json!({ "address": account, "storageChanges": slots, "storageReads": [],
                "balanceChanges": [], "nonceChanges": sends(account), "codeChanges": [] })
        })
        .collect();
    accounts.sort_by_key(|account| account["address"].as_str().unwrap().to_lowercase());
    let list = serde_json::to_vec(&accounts).unwrap();
    let header = alloy_consensus::Header {
        number: n,
        parent_hash: parent,
        // A header has no field without those before it.
        base_fee_per_gas: Some(7),
        withdrawals_root: Some(B256::ZERO),
        blob_gas_used: Some(0),
        excess_blob_gas: Some(0),
        parent_beacon_block_root: Some(B256::ZERO),
        requests_hash: Some(B256::ZERO),
        block_access_list_hash: Some(keccak256(ethm_core::wire::change_list_rlp(&list).unwrap())),
        ..Default::default()
    };
    let header_rlp = alloy_rlp::encode(&header);
    RecordedBlock {
        network: Network::Sepolia,
        hash: keccak256(&header_rlp),
        header_from: HeaderFrom::LightClient,
        served: ServedBlock {
            header_rlp: header_rlp.into(),
            change_list: list,
            transactions: b"[]".to_vec(),
            receipts: b"[]".to_vec(),
        },
    }
}

/// `count` blocks of a token. In each, two holders send each other a part of
/// what they have, the owner changes, the supply grows and a blob is written.
/// The token has 18 decimals, so its amounts have more than 64 bits.
fn chain(count: u64) -> Vec<(RecordedBlock, B256)> {
    let mut parent = B256::ZERO;
    let mut blocks = Vec::new();
    for n in 1..=count {
        let unit = U256::from(10).pow(U256::from(18));
        let number = |base: u64| {
            let both = [base + n, base + n + 100];
            both.map(|whole| U256::from(whole) * unit).to_vec()
        };
        let writes = [
            (
                U256::ZERO,
                vec![word(holder(n)) << 8, (word(holder(n)) << 8) + U256::from(1)],
            ),
            (U256::from(1), number(5_000)),
            (keyed(2, word(holder(0))), number(1_000)),
            (keyed(2, word(holder(1))), number(9_000)),
            (keyed(2, word(holder(2))), number(7_000)),
            (U256::from(3), number(0)),
        ];
        let made = block(n, parent, &writes);
        blocks.push((made.clone(), parent));
        parent = made.hash;
    }
    blocks
}

fn codes() -> Prestate {
    Prestate::empty().with_code(TOKEN, Bytes::from_static(CODE))
}

fn file(storage: Value) -> Vec<u8> {
    let plain = |label: &str, kind: &str, bytes: u64| {
        json!({ "encoding": "inplace", "decodeAs": kind, "label": label,
            "numberOfBytes": bytes.to_string() })
    };
    let mapping = |key: &str, value: &str| {
        json!({ "encoding": "mapping", "label": format!("mapping({key} => {value})"),
            "numberOfBytes": "32", "key": key, "value": value })
    };
    let mut types = json!({
        "t_bool": plain("bool", "bool", 1),
        "t_address": plain("address", "address", 20),
        "t_uint256": plain("uint256", "uint", 32),
        "t_uint128": plain("uint128", "uint", 16),
        "t_bytes32": plain("bytes32", "bytes", 32),
        "t_balances": mapping("t_address", "t_uint256"),
        "t_blobs": mapping("t_bytes32", "t_uint256"),
        "t_delegates": mapping("t_address", "t_address"),
        "t_wide": { "encoding": "inplace_array", "label": "uint256[1000]",
            "numberOfBytes": "32000", "value": "t_uint256", "length": 1000 },
        "t_gap": { "encoding": "inplace_array", "label": "uint256[50]",
            "numberOfBytes": "1600", "value": "t_uint256", "length": 50 },
    });
    let used = storage.to_string();
    // A type nothing uses is no error, but a file should not have one.
    let uses = |id: &str| {
        used.contains(id)
            || ["t_balances", "t_blobs", "t_delegates", "t_wide", "t_gap"]
                .iter()
                .any(|outer| used.contains(outer))
    };
    types.as_object_mut().unwrap().retain(|id, _| uses(id));
    json!({
        "compiler": { "language": "Solidity", "version": "0.8.24" },
        "context": { "codeHashes": [keccak256(CODE)] },
        "storage": storage,
        "types": types,
    })
    .to_string()
    .into_bytes()
}

/// What the token keeps, with the two numbers that no write can test.
fn honest() -> Value {
    json!([
        { "label": "paused", "slot": "0", "type": "t_bool" },
        { "label": "owner", "slot": "0", "offset": 1, "type": "t_address" },
        { "label": "totalSupply", "slot": "1", "type": "t_uint256" },
        { "label": "balances", "slot": "2", "type": "t_balances" },
        { "label": "cap", "slot": "3", "type": "t_uint256" },
    ])
}

fn judged(proposal: &Proposal, blocks: u64, tree: &LocalTree) -> Judged {
    let mut gate = Gate::new(proposal, None);
    for (block, parent) in chain(blocks) {
        let (input, _) = block.check().unwrap();
        gate.alone(&input, Some(parent), &codes()).unwrap();
    }
    gate.judge(tree).unwrap()
}

/// The reasons a layout is refused for, over ten blocks.
fn refused(storage: Value) -> Vec<Reason> {
    let scratch = Scratch::new();
    let proposal = Proposal::read(&file(storage), None).unwrap();
    judged(&proposal, 10, &LocalTree::new(&scratch.0)).reasons
}

#[test]
fn a_layout_that_says_what_a_token_keeps_earns_the_grade() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let proposal = Proposal::read(&file(honest()), None).unwrap();
    let judged = judged(&proposal, 12, &tree);
    assert_eq!(judged.reasons, []);
    // A plain number has a name nobody could have tested, so it gets none, and
    // an address passes for one. That takes nothing from the others.
    assert_eq!(judged.tested, ["balances", "paused"]);
    let untested: Vec<_> = judged.untested.iter().map(|one| &*one.entry).collect();
    assert_eq!(untested, ["cap", "owner", "totalSupply"]);

    assert!(judged.keep(&tree, &proposal).unwrap());
    assert!(!judged.keep(&tree, &proposal).unwrap());
    seal(&tree).unwrap();
    let pinned = scratch.read().unwrap();
    let kept = pinned.layout(1, TOKEN, keccak256(CODE)).unwrap().unwrap();
    let tested = |name: &str| kept.envelope.name_grades(name).contains(NameGrade::Tested);
    assert!(tested("balances") && tested("paused"));
    assert!(!tested("totalSupply") && !tested("cap") && !tested("owner"));
}

#[test]
fn a_layout_made_to_explain_every_bit_is_refused() {
    let plain = |labels: [&str; 4], ty: &str| {
        let one = |(slot, label): (usize, &&str)| json!({ "label": label, "slot": slot.to_string(), "type": ty });
        Value::Array(labels.iter().enumerate().map(one).collect())
    };
    let vacuous = |reasons: &[Reason]| matches!(reasons, [Reason::Vacuous(_)]);

    // One plain value for each slot, with names that sound right.
    let names = ["config", "supply", "balances", "cap"];
    assert!(vacuous(&refused(plain(names, "t_uint256"))));
    assert!(vacuous(&refused(plain(names, "t_bytes32"))));
    // Two halves explain as much as the whole.
    let halves = json!([
        { "label": "supply", "slot": "1", "type": "t_uint128" },
        { "label": "reserve", "slot": "1", "offset": 16, "type": "t_uint128" },
        { "label": "cap", "slot": "3", "type": "t_uint256" },
    ]);
    assert!(vacuous(&refused(halves)));
    // A mapping that takes any key to any value.
    let blobs = json!([{ "label": "records", "slot": "2", "type": "t_blobs" }]);
    assert!(vacuous(&refused(blobs)));
    // An amount is below 2^160, so it passes for an address, and a key that
    // is one does not make it one.
    let treasury = json!([{ "label": "treasury", "slot": "1", "type": "t_address" }]);
    assert!(vacuous(&refused(treasury)));
    let delegates = json!([{ "label": "delegates", "slot": "2", "type": "t_delegates" }]);
    assert!(vacuous(&refused(delegates)));

    // An honest entry does not carry the others through.
    let with = |entry: Value| {
        let mut all = honest();
        let all = all.as_array_mut().unwrap();
        all.retain(|one| one["slot"] != entry["slot"]);
        all.push(entry);
        refused(Value::Array(all.clone()))
    };
    for label in ["slot3", "unknown", "var_3", "uint256"] {
        assert_eq!(
            with(json!({ "label": label, "slot": "3", "type": "t_uint256" })),
            [Reason::Filler(label.into())]
        );
    }
    assert_eq!(
        with(json!({ "label": "history", "slot": "3", "type": "t_wide" })),
        [Reason::Range {
            label: "history".into(),
            elements: 1_000
        }]
    );
    assert_eq!(
        with(json!({ "label": "__gap", "slot": "3", "type": "t_gap" })),
        [Reason::Gap("__gap".into())]
    );
}

#[test]
fn a_layout_that_a_write_shows_wrong_is_refused() {
    // The owner sits one byte further up.
    let shifted = json!([
        { "label": "owner", "slot": "0", "type": "t_address" },
        { "label": "balances", "slot": "2", "type": "t_balances" },
    ]);
    let reasons = refused(shifted);
    assert!(
        matches!(&reasons[..], [Reason::Wrong(one)] if one.entry == "owner"),
        "{reasons:?}"
    );
}

/// Block 12,443,005 of Sepolia has transfers of a token whose balances are
/// hashed from its first slot. A number there is not what they are.
#[test]
fn a_write_the_type_does_not_lead_to_shows_an_entry_wrong() {
    let recorded = fs::read(fixtures().join("blocks/sepolia-12443005-geth.json")).unwrap();
    let (input, _) = RecordedBlock::read(&recorded).unwrap().check().unwrap();
    let dollar = address!("4EeF93356089c7997528b764cbd937416c259D61");
    let codes = Prestate::empty().with_code(dollar, Bytes::from_static(CODE));
    let scratch = Scratch::new();
    let reasons = |ty: &str| {
        let layout = json!([{ "label": "ledger", "slot": "0", "type": ty }]);
        let proposal = Proposal::read(&file(layout), None).unwrap();
        let mut gate = Gate::new(&proposal, None);
        gate.alone(&input, None, &codes).unwrap();
        gate.judge(&LocalTree::new(&scratch.0)).unwrap().reasons
    };
    let wrong = reasons("t_uint256");
    assert!(
        matches!(&wrong[0], Reason::Unreached { entry, .. } if entry == "ledger"),
        "{wrong:?}"
    );
    let right = reasons("t_balances");
    assert!(matches!(&right[..], [Reason::Few { .. }]), "{right:?}");
}

#[test]
fn too_little_evidence_is_refused_and_says_what_is_missing() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let proposal = Proposal::read(&file(honest()), None).unwrap();
    assert_eq!(
        judged(&proposal, 4, &tree).reasons,
        [Reason::Few {
            entry: "balances".into(),
            writes: 21,
            blocks: 4
        }]
    );
    let mut gate = Gate::new(&proposal, None);
    let (input, _) = chain(1)[0].0.check().unwrap();
    gate.alone(&input, None, &Prestate::empty()).unwrap();
    assert_eq!(gate.judge(&tree).unwrap().reasons, [Reason::Unseen(1)]);
}

/// Two blocks given over and over are the evidence of two blocks. A branch
/// with a block of the same number is no third one.
#[test]
fn a_block_that_is_given_again_counts_once() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let proposal = Proposal::read(&file(honest()), None).unwrap();
    let two = chain(2);
    let branch = block(
        2,
        two[0].0.hash,
        &[(keyed(2, word(holder(0))), vec![U256::ONE])],
    );
    let over = |rounds: usize| {
        let mut gate = Gate::new(&proposal, None);
        for (block, parent) in std::iter::repeat_n(&two, rounds).flatten() {
            let (input, _) = block.check().unwrap();
            gate.alone(&input, Some(*parent), &codes()).unwrap();
        }
        let (input, _) = branch.check().unwrap();
        gate.alone(&input, Some(two[0].0.hash), &codes()).unwrap();
        gate.judge(&tree).unwrap()
    };
    let (once, often) = (over(1), over(10));
    assert_eq!(
        often.reasons,
        [Reason::Few {
            entry: "balances".into(),
            writes: 9,
            blocks: 2
        }]
    );
    assert_eq!(often.reasons, once.reasons);
    assert_eq!(often.envelope, once.envelope);
}

/// Whoever writes a layout can write its evidence too.
#[test]
fn evidence_that_came_with_a_layout_counts_only_against_it() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let envelope = |bytes: &[u8], extra: Value| {
        let id = Proposal::read(bytes, None).unwrap().layout().id().0;
        let mut envelope = json!({
            "envelope": 1, "layout": id, "code_hash": keccak256(CODE), "part": "account",
            "status": "active",
        });
        envelope
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        envelope.to_string().into_bytes()
    };
    let flat = file(json!([{ "label": "supply", "slot": "1", "type": "t_uint256" }]));
    let boast = envelope(
        &flat,
        json!({
            "build": { "source": "me", "match": "exact" },
            "entries": { "supply": {
                "getter": { "selector": "0x18160ddd", "kind": "identity", "probed_at": 1 },
                "live": { "writes": 5_000, "blocks": 900, "contradictions": 0 },
            } },
        }),
    );
    let proposal = Proposal::read(&flat, Some(&boast)).unwrap();
    let judged_ = judged(&proposal, 10, &tree);
    assert_eq!(judged_.reasons, [Reason::Vacuous(20)]);
    assert!(judged_.envelope.build_match().is_none());
    assert!(judged_.envelope.name_grades("supply").is_empty());

    let good = file(honest());
    let against = envelope(
        &good,
        json!({ "status": "contradicted", "contradictions": [{
            "kind": "getter_mismatch", "entry": "owner", "block": 3, "idx": 0,
            "account": TOKEN, "slot": "0x9", "mask": "0x0" }] }),
    );
    let proposal = Proposal::read(&good, Some(&against)).unwrap();
    let judged_ = judged(&proposal, 10, &tree);
    assert!(
        matches!(&judged_.reasons[..], [Reason::Known(one)] if one.entry == "owner"),
        "{:?}",
        judged_.reasons
    );
}

/// The job as a program that opens pull requests runs it.
#[test]
fn the_job_exits_with_4_and_the_reasons_or_with_0_and_the_evidence() {
    let scratch = Scratch::new();
    let path = |name: &str| scratch.0.join(name);
    let mut args: Vec<String> = Vec::new();
    for (n, (block, _)) in chain(12).iter().enumerate() {
        let file = path(&format!("{n}.json"));
        fs::write(&file, block.to_json()).unwrap();
        args.extend(["--block-file".into(), file.display().to_string()]);
    }
    let codes = json!({ TOKEN.to_string(): Bytes::from_static(CODE) });
    fs::write(path("codes.json"), codes.to_string()).unwrap();
    fs::write(path("good.json"), file(honest())).unwrap();
    let flat = json!([{ "label": "slot1", "slot": "1", "type": "t_uint256" }]);
    fs::write(path("flat.json"), file(flat)).unwrap();
    fs::write(path("broken.json"), b"{}").unwrap();
    let run_on = |files: &[String], layout: &str, more: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_ethm-registry"))
            .current_dir(fixtures())
            .env_clear()
            .args(["gate", "--tree"])
            .arg(path("tree"))
            .arg("--layout")
            .arg(path(layout))
            .arg("--codes")
            .arg(path("codes.json"))
            .args(files)
            .args(more)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (output.status.code().unwrap(), text)
    };
    let run = |layout: &str, more: &[&str]| run_on(&args, layout, more);
    let (code, text) = run("flat.json", &[]);
    assert_eq!(code, 4, "{text}");
    assert!(text.contains("rejected: `slot1` is no name"), "{text}");
    assert!(text.contains("rejected: none of the 24 writes"), "{text}");
    assert_eq!(run("broken.json", &[]).0, 4);
    assert!(!path("tree").exists());

    // The files of two blocks, given ten times.
    let again: Vec<&str> = args[..4].iter().map(String::as_str).collect();
    let (code, text) = run_on(&[], "good.json", &again.repeat(10));
    assert_eq!(code, 4, "{text}");
    assert!(text.contains("9 in 2 blocks"), "{text}");
    assert!(!path("tree").exists());

    assert_eq!(run("good.json", &["--check"]).0, 0);
    assert!(!path("tree").exists());
    let (code, text) = run("good.json", &[]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("  tested: balances, paused\n"), "{text}");
    assert!(path("tree/layouts").exists());
}
