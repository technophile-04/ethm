//! Writes a registry places: by its recipes, and by the Key Hints of runs
//! somebody did before. A reader sees which ones they are.

mod common;

use std::fs;

use common::{HOODI, User, root};
use ethm_registry::{LocalTree, RecordedTraces, collect_hints, seal};
use ethm_state::{BlockId, Chain, Endpoints, RecordedBlock};
use serde_json::Value;

/// Two contracts keep a list of accounts here with a mapping to its places.
/// The last keys of it are in no transaction.
const BLOCK: u64 = 4_317_227;
/// One of the two.
const LISTED: &str = "0x1c87bd84a7bff6912e400f9dd30f978559cd9804";
const MAINNET: &str = "fixtures/blocks/mainnet-26743249-reth.json";

/// A registry with the recipes of this build and the hints of a block of the
/// recording and one of mainnet.
fn registry(user: &User) -> String {
    let dir = user.home.join("registry");
    let tree = LocalTree::new(&dir);

    let recording = root().join(HOODI.1);
    let endpoints = Endpoints {
        rpc: Some(format!("fixture:{}", recording.display())),
        ..Endpoints::default()
    };
    let state = endpoints.open(Chain::Hoodi, &user.home).unwrap();
    let block = state.find(BlockId::Number(BLOCK)).unwrap();
    let block = state.block(block.hash()).unwrap();
    let traces = RecordedTraces::new(recording);
    collect_hints(&tree, None, &traces, &block.input, &block.transactions).unwrap();

    let block = RecordedBlock::read(&fs::read(root().join(MAINNET)).unwrap()).unwrap();
    let (input, transactions) = block.check().unwrap();
    let hashes: Vec<_> = transactions.txs().iter().map(|tx| tx.hash).collect();
    let traces = RecordedTraces::new(root().join("fixtures"));
    collect_hints(&tree, None, &traces, &input, &hashes).unwrap();
    seal(&tree).unwrap();
    dir.to_str().unwrap().into()
}

/// How many Facts of an answer have a key a hint supplied.
fn supplied(answer: &Value) -> usize {
    let facts = answer["data"]["facts"].as_array().unwrap();
    let is_supplied = |fact: &&Value| fact["grades"]["key_origin"] == "supplied";
    facts.iter().filter(is_supplied).count()
}

#[test]
fn a_registry_places_what_a_live_block_does_not_show() {
    let user = User::on(HOODI);
    let registry = registry(&user);
    let number = BLOCK.to_string();
    for (verb, line) in [
        ("show", vec!["show", &number, "--writes"]),
        ("tail", vec!["tail", "--from", &number, "--block", &number]),
    ] {
        let bare = user.text(&line);
        assert!(bare.contains("dark 25 (74%)"), "{verb}: {bare}");
        assert!(!bare.contains("(hint)"), "{verb}: {bare}");
        let with = user.text(&[&line[..], &["--registry", &registry]].concat());
        assert!(with.contains("dark 13 (38%)"), "{verb}: {with}");
        // The hash was checked here, and who found the key is said beside it.
        assert!(with.contains("  chain hash (hint)\n"), "{verb}: {with}");
    }
}

/// A question about one contract reads less of the block, and says the same
/// of it.
#[test]
fn a_registry_places_the_writes_of_one_contract_as_those_of_the_block() {
    let user = User::on(HOODI);
    let registry = registry(&user);
    let number = BLOCK.to_string();
    let of = |line: &[&str]| {
        let answer = user.run(&[line, &["--registry", &registry, "--json"]].concat());
        let answer = answer.json();
        let mut facts = match &answer["data"]["blocks"] {
            Value::Array(blocks) => blocks[0]["facts"].as_array().unwrap().clone(),
            _ => answer["data"]["facts"].as_array().unwrap().clone(),
        };
        facts.retain(|fact| {
            fact["account"]
                .as_str()
                .unwrap()
                .eq_ignore_ascii_case(LISTED)
        });
        facts
    };
    let whole = of(&["show", &number, "--writes"]);
    let is_supplied = |fact: &&Value| fact["grades"]["key_origin"] == "supplied";
    assert!(whole.iter().filter(is_supplied).count() > 0, "{whole:?}");
    let one = ["tail", LISTED, "--from", &number, "--block", &number];
    let one = of(&one);
    assert_eq!(one.len(), whole.len());
    for (one, whole) in one.iter().zip(&whole) {
        assert_eq!(
            (&one["slot"], &one["path"]),
            (&whole["slot"], &whole["path"])
        );
        assert_eq!(one["grades"], whole["grades"]);
    }
}

#[test]
fn a_registry_places_what_a_recorded_block_does_not_show() {
    let user = User::on(HOODI);
    let registry = registry(&user);
    let line = ["diff", MAINNET, "--all", "--json"];
    let bare = user.run(&line).json();
    let with = user
        .run(&[&line[..], &["--registry", &registry]].concat())
        .json();
    assert_eq!((supplied(&bare), supplied(&with)), (0, 6));
    assert_ne!(bare["data"]["stream_hash"], with["data"]["stream_hash"]);

    let nowhere = user.home.join("nowhere");
    let ran = user.run(&["diff", MAINNET, "--registry", nowhere.to_str().unwrap()]);
    assert_eq!(ran.code, 5, "{}", ran.shown());
    assert!(ran.stdout.is_empty());

    // A hint with one byte of its key changed is a failed check, and nothing
    // that came with it is printed.
    for file in fs::read_dir(format!("{registry}/hints/by-slot")).unwrap() {
        let file = file.unwrap().path();
        let mut bytes = fs::read(&file).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&file, bytes).unwrap();
    }
    fs::remove_dir_all(format!("{registry}/published")).unwrap();
    let ran = user.run(&["diff", MAINNET, "--registry", &registry]);
    assert_eq!(ran.code, 4, "{}", ran.shown());
    assert!(ran.stdout.is_empty(), "{}", ran.stdout);
}
