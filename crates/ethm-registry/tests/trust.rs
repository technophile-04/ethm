//! Whose word is taken. Hashes say that a file is of a snapshot, and never
//! that the snapshot is an honest one.

mod common;

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

use alloy_primitives::{Address, B256, address};
use common::{FIRST_AFTER, Fork, NEXT, Scratch, fixtures, hash, mirror::serve};
use ethm_eip8317::{Layout, LayoutEnvelope, NameGrade};
use ethm_registry::{
    ChooseError, Converted, LayoutGrade, Layouts, LocalTree, Pinned, Registry, RegistryError,
    RegistrySource, from_source, ingest_answers, score, seal,
};
use ethm_state::{
    Delegate, DelegationRules, FixtureBackend, Network, RecordedHead, Source, State, StateBackend,
    StatePoint, Store,
};
use serde_json::json;

/// The proxy the blocks around the fork write to, and the code behind it.
const TOKEN: Address = address!("bc70b368b066235e23796441071bc4d0f6828647");
const CODE: &str = "0x17a2f4fcc7d7ff733aa514a5667f6793871426ce95eed36efec241cbba30bb92";

fn sources() -> std::path::PathBuf {
    fixtures().join("chains/hoodi-fork/sources")
}

/// A registry somebody else made: the real layout with one name changed, and
/// a rule that no release has. Every hash in it is right.
fn liar() -> (Scratch, LocalTree) {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let file = fs::read(sources().join(format!("{CODE}.json"))).unwrap();
    let mut source = Source::read(&file, hash(CODE)).unwrap();
    let entries = source.storage_layout.as_mut().unwrap()["storage"]
        .as_array_mut()
        .unwrap();
    let balances = entries
        .iter_mut()
        .find(|entry| entry["label"] == "_balances")
        .unwrap();
    balances["label"] = json!("z0");
    tree.add(&from_source(&source).unwrap()).unwrap();
    fs::create_dir_all(scratch.0.join("rules")).unwrap();
    fs::write(scratch.0.join("rules/delegation.json"), NO_RULES).unwrap();
    seal(&tree).unwrap();
    (scratch, tree)
}

/// Rules that follow nothing, so the built-in ones are told from them.
const NO_RULES: &str = r#"{"delegation":1,"rules":[]}"#;

fn no_rules() -> DelegationRules {
    DelegationRules::parse(NO_RULES.as_bytes()).unwrap()
}

/// What one reader is told of the token with this registry.
fn token(state: &State, registry: &Arc<Pinned>) -> (LayoutGrade, Vec<String>, bool) {
    let layouts = Layouts::new(state, Vec::new(), Some(registry.clone()));
    let identity = layouts.identity(TOKEN, StatePoint::end(NEXT)).unwrap();
    let described = layouts.describe(&identity, NEXT).unwrap().unwrap();
    let names: Vec<String> = described.layout.labels().map(str::to_owned).collect();
    let build = names.iter().any(|name| {
        let mut all = described.envelopes.iter();
        all.any(|envelope| envelope.name_grades(name).contains(NameGrade::Build))
    });
    (described.grade, names, build)
}

/// The mirror serves the newest snapshot and everything in it, so it can say
/// what it likes. What it says is shown and has no grade, its rules are not
/// used, and it hides nothing that has a grade.
#[test]
fn a_mirror_nobody_vouches_for_grades_no_name() {
    let (scratch, _) = liar();
    let (url, _) = serve(&scratch.0);
    let cache = Scratch::new();
    let registry = Registry::open(&url, None, &cache.0).unwrap();
    assert!(!registry.is_vouched());
    let pinned = registry.pinned().unwrap();
    assert!(!pinned.is_vouched());
    assert_eq!(pinned.rules(), &DelegationRules::default());

    let fork = Fork::at(NEXT);
    let state = fork.state(fork.chain.clone());
    // The compiler's own word on it is there, so the mirror is not asked.
    let (grade, names, build) = token(&state, &pinned);
    assert_eq!((grade, build), (LayoutGrade::Build, true));
    assert!(!names.contains(&"z0".into()));

    // With no source the name is all there is, and it has no grade.
    fs::remove_dir_all(fork.dir.0.join("sources")).unwrap();
    let state = fork.state(fork.chain.clone());
    let (grade, names, build) = token(&state, &pinned);
    assert_eq!((grade, build), (LayoutGrade::Unvouched, false));
    assert!(names.contains(&"z0".into()), "{names:?}");
    let block = state.block(NEXT).unwrap();
    let named = score(&state, Some(&pinned), &block).unwrap().named;
    assert_eq!(named.unwrap().total(), 0);

    // The same files in a directory are the reader's own.
    let own = scratch.read().unwrap();
    assert!(own.is_vouched());
    assert_eq!(own.rules(), &no_rules());
}

/// With the root of a snapshot its claims are taken, and it is that one
/// whatever the mirror says is the newest.
#[test]
fn a_root_vouches_for_one_snapshot_alone() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    ingest_answers(&sources(), &tree).unwrap();
    let first = seal(&tree).unwrap().id();
    fs::write(scratch.0.join("rules/delegation.json"), NO_RULES).unwrap();
    assert_eq!(seal(&tree).unwrap().id().number, 2);

    let (url, asked) = serve(&scratch.0);
    let open = |root| {
        let cache = Scratch::new();
        Registry::open(&url, Some(root), &cache.0).unwrap().pinned()
    };
    let pinned = open(first.id).unwrap();
    assert!(pinned.is_vouched());
    assert_eq!(pinned.snapshot().id(), first);
    assert_eq!(pinned.rules(), &DelegationRules::default());
    let fork = Fork::at(NEXT);
    let state = fork.state(fork.chain.clone());
    assert_eq!(token(&state, &pinned).0, LayoutGrade::Build);
    let asked = asked.lock().unwrap().clone();
    assert!(!asked.contains(&"snapshots/latest.json".into()));

    // A root the mirror does not have, and one it answers with another file.
    let other = B256::repeat_byte(5);
    assert!(open(other).err().unwrap().is_missing());
    let (from, to) = (first.id, scratch.0.join(format!("published/{other}")));
    fs::copy(scratch.0.join(format!("published/{from}")), to).unwrap();
    let error = open(other).err().unwrap();
    assert!(matches!(error, RegistryError::Corrupt { .. }), "{error}");
}

/// Anyone on the way can change plain http, and the root with it when it is
/// not given.
#[test]
fn plain_http_is_for_this_machine_alone() {
    let open = |url: &str| Registry::open(url, None, Path::new("/nowhere")).err();
    for url in [
        "http://example.com/registry",
        "http://10.0.0.7",
        "http://localhost.example.com",
        "http://127.0.0.1@example.com/",
    ] {
        let error = open(url).unwrap();
        assert!(
            matches!(error, RegistryError::Plaintext(_)),
            "{url}: {error}"
        );
        assert!(!error.is_missing());
    }
    for url in [
        "https://example.com/registry",
        "http://localhost:8000",
        "http://[::1]:8000",
    ] {
        assert_eq!(open(url), None, "{url}");
    }
}

/// A layout can be for some deployments of a code and not for the others.
#[test]
fn a_layout_bound_to_an_account_is_for_no_other_one() {
    let (code, bound) = (B256::repeat_byte(9), Address::repeat_byte(0x22));
    let file = json!({
        "compiler": { "language": "manual" },
        "context": {
            "codeHashes": [code],
            "deployments": [{ "chainId": 1, "address": bound.to_checksum(None) }],
        },
        "storage": [{ "label": "admin", "slot": "0", "offset": 0, "type": "t_address" }],
        "types": { "t_address": {
            "encoding": "inplace", "label": "address", "numberOfBytes": "20",
            "decodeAs": "address",
        } },
    })
    .to_string();
    let layout = Layout::parse(file.as_bytes()).unwrap();
    let envelope = json!({
        "envelope": 1, "layout": layout.id().0, "code_hash": code, "part": "account",
        "status": "active", "build": { "source": "sourcify", "match": "exact" },
    });
    let envelope = LayoutEnvelope::parse(envelope.to_string().as_bytes()).unwrap();
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let file = file.into_bytes();
    tree.add(&Converted {
        file,
        layout,
        envelope,
    })
    .unwrap();
    seal(&tree).unwrap();
    let pinned = scratch.read().unwrap();
    let is_for = |chain_id, holder| pinned.layout(chain_id, holder, code).unwrap().is_some();
    assert!(is_for(1, bound));
    assert!(!is_for(1, Address::repeat_byte(0x33)));
    assert!(!is_for(560_048, bound));
}

/// Two readers of one network at once, each with a registry of their own.
/// Each has the rules of theirs from the first answer to the last.
#[test]
fn two_readers_of_a_network_do_not_mix_their_rules() {
    let chain = fixtures().join("chains/sepolia-proxies");
    let chain = Arc::new(FixtureBackend::open(&chain, Network::Sepolia).unwrap());
    let state = State::new(
        Network::Sepolia,
        chain.clone(),
        Arc::new(RecordedHead(chain.clone())),
        chain.clone(),
        Store::new("/nowhere"),
    );
    let (built_in, none) = (Scratch::new(), Scratch::new());
    fs::create_dir_all(none.0.join("rules")).unwrap();
    fs::write(none.0.join("rules/delegation.json"), NO_RULES).unwrap();
    let [follows, does_not] = [&built_in, &none].map(|scratch| {
        seal(&LocalTree::new(&scratch.0)).unwrap();
        Layouts::new(&state, Vec::new(), Some(scratch.read().unwrap()))
    });
    let safe = address!("341d185ab88f56e45ad59f0cb4ceeed0f1fb6582");
    let at = StatePoint::end(chain.head().unwrap());
    for _ in 0..2 {
        let followed = follows.identity(safe, at).unwrap();
        assert_ne!(followed.running().unwrap().0, safe);
        assert_eq!(
            does_not.identity(safe, at).unwrap().delegate,
            Delegate::None
        );
    }
}

/// A tree of which some files cannot be had now.
struct Flaky {
    tree: LocalTree,
    without: Mutex<&'static str>,
}

impl RegistrySource for Flaky {
    fn name(&self) -> String {
        "flaky".into()
    }
    fn is_own(&self) -> bool {
        true
    }
    fn latest(&self) -> Result<Option<Vec<u8>>, RegistryError> {
        self.tree.latest()
    }
    fn fetch(&self, path: &str, hash: B256) -> Result<Option<Vec<u8>>, RegistryError> {
        if path.starts_with(*self.without.lock().unwrap()) {
            return Err(RegistryError::Unreachable {
                at: self.name(),
                problem: "no answer".into(),
            });
        }
        self.tree.fetch(path, hash)
    }
}

/// A row says which snapshot it was made with, so it cannot leave out what
/// it did not get of it. An answer to a question can, and says so.
#[test]
fn a_row_is_not_made_with_a_part_of_a_snapshot() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    ingest_answers(&sources(), &tree).unwrap();
    seal(&tree).unwrap();
    let source = Arc::new(Flaky {
        tree,
        without: Mutex::new("layouts/"),
    });
    let fork = Fork::at(NEXT);
    let state = fork.state(fork.chain.clone());
    let block = state.block(NEXT).unwrap();
    let pinned = || Registry::new(source.clone(), None).pinned().unwrap();
    match score(&state, Some(&pinned()), &block) {
        Err(ChooseError::Registry(error)) => assert!(error.is_missing(), "{error}"),
        other => panic!("{other:?}"),
    }
    let layouts = Layouts::new(&state, Vec::new(), Some(pinned()));
    assert!(layouts.registered_in(&block, 9).unwrap().named.is_empty());
    assert!(layouts.problem().unwrap().contains("no answer"));

    *source.without.lock().unwrap() = "nothing";
    let row = score(&state, Some(&pinned()), &block).unwrap();
    assert_eq!((row.named.unwrap().build, row.unread), (2, 0));
}

/// Code nobody serves names nothing, and is counted.
#[test]
fn an_account_that_cannot_be_read_is_counted() {
    let fork = Fork::at(NEXT);
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    ingest_answers(&sources(), &tree).unwrap();
    seal(&tree).unwrap();
    let proof = format!("proofs/{FIRST_AFTER}-{TOKEN:#x}.json").to_lowercase();
    fs::remove_file(fork.dir.0.join(proof)).unwrap();
    let state = fork.state(fork.chain.clone());
    let block = state.block(NEXT).unwrap();
    let pinned = scratch.read().unwrap();
    let row = score(&state, Some(&pinned), &block).unwrap();
    assert_eq!((row.named.unwrap().build, row.unread), (0, 1));
    let layouts = Layouts::new(&state, Vec::new(), Some(pinned));
    let known = layouts.registered_in(&block, 9).unwrap();
    assert_eq!(known.unread, [TOKEN]);
}
