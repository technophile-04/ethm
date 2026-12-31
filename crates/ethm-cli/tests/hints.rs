//! Writes a registry places: by its recipes, and by the Key Hints of runs
//! somebody did before. A reader sees which ones they are.

mod common;

use std::fs;

use common::{HOODI, User, root};
use ethm_registry::{LocalTree, RecordedTraces, collect_hints, seal};
use ethm_state::{BlockId, Endpoints, Network, RecordedBlock};
use serde_json::Value;

/// Two contracts keep a list of accounts here with a mapping to its places.
/// The last keys of it are in no transaction.
const BLOCK: u64 = 4_317_227;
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
    let state = endpoints.open(Network::Hoodi, &user.home).unwrap();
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
        ("show", vec!["show", &number]),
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
