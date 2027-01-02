//! What is left on disk for the next command.

mod common;
mod questions;

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use alloy_primitives::{Address, fixed_bytes};
use common::{Scratch, replay};
use ethm_providers::{
    AbiLookup, AbiProvider, BlockRef, Code, Described, NameOrigin, ProviderError, ReplayRpc, Rpc,
    Selector, Sourcify, ToldCache, UNIVERSAL_RESOLVER, Wanted,
};

/// Asks for a block and its receipts as two commands do, and gives how often
/// the node was asked by each.
fn two_commands(node_name: &str, home: &Scratch) -> [usize; 2] {
    let (node, at) = replay("hoodi-block");
    let mut recording = node.recording().clone();
    recording.node = node_name.into();
    [(); 2].map(|()| {
        let node = Arc::new(ReplayRpc::new(recording.clone()));
        let rpc = Rpc::new(node.clone(), Some(ToldCache::new(&home.0)));
        let block = rpc.block(BlockRef::At(at)).unwrap();
        assert_eq!(
            block.transactions.len(),
            rpc.block_receipts(at).unwrap().len()
        );
        node.asked().len()
    })
}

#[test]
fn a_block_of_a_public_node_is_asked_for_once() {
    let home = Scratch::new("public");
    assert_eq!(two_commands("https://node.example", &home), [2, 0]);
    let files = home.files();
    assert_eq!(files.len(), 2);
    assert!(
        files
            .iter()
            .all(|it| it.starts_with("blocks/https___node.example/"))
    );
    // Another node did not say it, so it is asked.
    assert_eq!(two_commands("https://other.example", &home), [2, 0]);
}

/// A chain on this machine or in its network can be reset, and is nobody
/// else's business.
#[test]
fn nothing_of_a_private_node_is_kept() {
    let home = Scratch::new("private");
    for node in [
        "http://127.0.0.1:8545",
        "http://localhost:8545",
        "http://[::1]:8545",
        "http://192.168.1.20:8545",
        "https://node.internal",
        "http://anvil:8545",
    ] {
        assert_eq!(two_commands(node, &home), [2, 2], "{node}");
        assert_eq!(home.files(), Vec::<String>::new(), "{node}");
    }
}

/// What a repository says of code is true of that code on every chain, so it
/// is kept whichever node gave the code.
#[test]
fn what_is_known_of_code_is_kept_by_its_hash() {
    let home = Scratch::new("code");
    let (web, at) = replay("mainnet-abis");
    let code = Rpc::new(web.clone(), None)
        .code(UNIVERSAL_RESOLVER, at)
        .unwrap();
    let code = Code::new(code);
    let lookup = |sourcify| {
        AbiLookup::new(
            Vec::new(),
            None,
            vec![Box::new(sourcify)],
            Some(ToldCache::new(&home.0)),
        )
        .contract(1, UNIVERSAL_RESOLVER, &code, &Wanted::default())
    };
    let first = lookup(Sourcify::over(web.clone()));
    assert_eq!(first.found.as_ref().unwrap().origin, NameOrigin::Exact);
    assert_eq!(home.files(), [format!("code/{}.json", code.hash())]);
    // Nothing answers now but the directory.
    let mut silent = web.recording().clone();
    silent.fetched.clear();
    let second = lookup(Sourcify::over(Arc::new(ReplayRpc::new(silent))));
    // Which code a proxy forwards to is not in its code: another with the same
    // code, here or on another chain, forwards to somewhere else.
    let mut first = first;
    let described = first.found.as_mut().unwrap();
    assert!(!described.implementations.is_empty());
    described.implementations.clear();
    assert_eq!(second, first);
}

/// Another command may reach the one that did not answer, and it may know the
/// code better.
#[test]
fn what_is_known_while_a_repository_is_silent_is_not_kept() {
    let home = Scratch::new("silent");
    let (web, at) = replay("mainnet-abis");
    let code = Rpc::new(web.clone(), None)
        .code(UNIVERSAL_RESOLVER, at)
        .unwrap();
    let mut silent = web.recording().clone();
    silent.fetched.clear();
    let looked = AbiLookup::new(
        Vec::new(),
        None,
        vec![
            Box::new(Sourcify::over(Arc::new(ReplayRpc::new(silent)))),
            Box::new(Sourcify::over(web)),
        ],
        Some(ToldCache::new(&home.0)),
    )
    .contract(1, UNIVERSAL_RESOLVER, &Code::new(code), &Wanted::default());
    assert!(looked.found.is_some());
    assert_eq!(looked.silent.len(), 1);
    assert_eq!(home.files(), Vec::<String>::new());
}

/// Somebody can give a repository the exact source later.
#[test]
fn a_partial_match_that_was_kept_gives_way_to_an_exact_one() {
    let home = Scratch::new("partial");
    let (web, at) = replay("mainnet-abis");
    let code = Rpc::new(web.clone(), None)
        .code(UNIVERSAL_RESOLVER, at)
        .unwrap();
    let code = Code::new(code);
    let exact = web.recording().clone();
    let (mut partial, mut down) = (exact.clone(), exact.clone());
    for fetched in &mut partial.fetched {
        let said = r#""runtimeMatch":"exact_match""#;
        fetched.answer = fetched.answer.replace(said, r#""runtimeMatch":"match""#);
    }
    down.fetched.clear();
    let lookup =
        |recording| {
            let sourcify = Sourcify::over(Arc::new(ReplayRpc::new(recording)));
            let cache = Some(ToldCache::new(&home.0));
            let looked = AbiLookup::new(Vec::new(), None, vec![Box::new(sourcify)], cache)
                .contract(1, UNIVERSAL_RESOLVER, &code, &Wanted::default());
            (looked.found.unwrap().origin, looked.silent.len())
        };
    assert_eq!(lookup(partial), (NameOrigin::PartialAbi, 0));
    // It is still there when nobody answers.
    assert_eq!(lookup(down.clone()), (NameOrigin::PartialAbi, 1));
    assert_eq!(lookup(exact), (NameOrigin::Exact, 0));
    assert_eq!(lookup(down), (NameOrigin::Exact, 0));
}

/// A database that has one signature and counts how often it is asked.
struct Database(Arc<AtomicUsize>);

const KNOWN: Selector = Selector::Function(fixed_bytes!("70480275"));
const UNKNOWN: Selector = Selector::Function(fixed_bytes!("00c0ffee"));

impl AbiProvider for Database {
    fn name(&self) -> &str {
        "a database"
    }

    fn contract(&self, _: u64, _: Address, _: &Code) -> Result<Option<Described>, ProviderError> {
        Ok(None)
    }

    fn signatures(
        &self,
        selectors: &[Selector],
    ) -> Result<BTreeMap<Selector, Vec<String>>, ProviderError> {
        self.0.fetch_add(selectors.len(), Ordering::Relaxed);
        let known = selectors.iter().filter(|it| **it == KNOWN);
        Ok(known
            .map(|it| (*it, vec!["addAdmin(address)".into()]))
            .collect())
    }
}

/// A signature is asked for once, and so is one that the database does not
/// have. The most usual ones are asked for never.
#[test]
fn signatures_are_kept_by_their_selector() {
    let home = Scratch::new("signatures");
    let usual = Selector::Function(fixed_bytes!("a9059cbb"));
    for asked in [2, 0] {
        let count = Arc::new(AtomicUsize::new(0));
        let database = Box::new(Database(count.clone()));
        let cache = Some(ToldCache::new(&home.0));
        let lookup = AbiLookup::new(Vec::new(), None, vec![database], cache);
        let looked = lookup.signatures(&[usual, KNOWN, UNKNOWN]);
        let expected = [
            (usual, vec!["transfer(address,uint256)".to_owned()]),
            (KNOWN, vec!["addAdmin(address)".to_owned()]),
        ];
        assert_eq!(looked.found, expected.into());
        assert_eq!(count.load(Ordering::Relaxed), asked);
    }
}
