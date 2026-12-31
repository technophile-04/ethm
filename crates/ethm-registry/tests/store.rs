//! One hash over a whole registry, whoever serves it.

mod common;

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{Arc, Mutex},
    thread,
};

use alloy_primitives::{B256, U256, keccak256};
use common::{Scratch, fixtures, hash};
use ethm_core::{HintSet, KeyHint};
use ethm_eip8317::{HashOrder, Layout, LayoutEnvelope, SlotPath};
use ethm_registry::{
    Candidate, LocalTree, Registry, RegistryError, ingest_export, seal, select, verify,
};
use serde_json::{Value, json};

/// The code of a real hook contract in the export.
const HOOK: &str = "0x5be8915265e76b37aff3bc974d915283120f048e4ce378bd32fab55e7ccef1bb";

fn published() -> (Scratch, LocalTree) {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    ingest_export(&fixtures().join("sourcify-export"), &tree).unwrap();
    seal(&tree).unwrap();
    (scratch, tree)
}

fn layout_file(scratch: &Scratch) -> String {
    let chosen = scratch.read().unwrap().layout(hash(HOOK)).unwrap().unwrap();
    format!("layouts/{}.json", chosen.layout.id().0)
}

#[test]
fn a_snapshot_changes_when_a_file_does_and_only_then() {
    let (scratch, tree) = published();
    let first = seal(&tree).unwrap();
    assert_eq!((first.id().number, first.parent()), (1, None));
    assert_eq!(seal(&tree).unwrap(), first);

    // The same files made in another place have the same id.
    let (_other, same) = published();
    assert_eq!(seal(&same).unwrap(), first);

    // The rules it came with are part of it, and others are another one.
    assert!(scratch.read().unwrap().rules().unwrap().is_some());
    let rules = scratch.0.join("rules/delegation.json");
    let text = fs::read_to_string(&rules).unwrap();
    fs::remove_file(&rules).unwrap();
    fs::write(&rules, text + "\n").unwrap();
    let second = seal(&tree).unwrap();
    assert_eq!(second.id().number, 2);
    assert_eq!(second.parent(), Some(first.id().id));
    assert_eq!(second.tree("layouts"), first.tree("layouts"));

    let (checked, files) = verify(&tree, None).unwrap();
    assert_eq!(checked, second);
    // 8 layouts, 6 code hashes and the rules.
    assert_eq!(files, 15);
    // The snapshot before it can still be read whole.
    assert_eq!(verify(&tree, Some(1)).unwrap(), (first, 15));
}

/// Each kind of file with one byte changed. The change is found when the file
/// is read, and by the check of the whole tree.
#[test]
fn a_changed_byte_in_any_file_is_refused() {
    let (scratch, tree) = published();
    let layout = layout_file(&scratch);
    let files = scratch.files();
    let snapshot = "snapshots/1.json".to_owned();
    for (file, bytes) in &files {
        if file == "snapshots/latest.json" {
            continue;
        }
        let mut changed = bytes.clone();
        let last = changed.len() - 3;
        changed[last] ^= 1;
        fs::write(scratch.0.join(file), &changed).unwrap();
        let error = verify(&tree, None).unwrap_err();
        // What a snapshot holds on to is the same file under another name.
        let same = |path: &String| files.contains(&(path.clone(), bytes.clone()));
        assert!(
            matches!(&error, RegistryError::Corrupt { path, .. } if path == file || same(path)),
            "{file}: {error}"
        );
        assert!(!error.is_missing());
        if [&layout, &snapshot].contains(&file) {
            let read = scratch.read().and_then(|at| at.layout(hash(HOOK)));
            assert!(
                matches!(read, Err(RegistryError::Corrupt { .. })),
                "{file} was used"
            );
        }
        fs::write(scratch.0.join(file), bytes).unwrap();
    }
    verify(&tree, None).unwrap();
}

/// A snapshot cannot be made over a file that is not what its place says.
#[test]
fn a_file_in_the_wrong_place_stops_a_snapshot() {
    let (scratch, tree) = published();
    let from = scratch.0.join(layout_file(&scratch));
    let wrong = format!("layouts/{}.json", B256::repeat_byte(3));
    fs::copy(&from, scratch.0.join(&wrong)).unwrap();
    let error = seal(&tree).unwrap_err();
    assert!(
        matches!(&error, RegistryError::Invalid { path, .. } if *path == wrong),
        "{error}"
    );
    assert_eq!(scratch.read().unwrap().snapshot().id().number, 1);
}

#[test]
fn a_registry_that_was_never_published_says_so() {
    let scratch = Scratch::new();
    let error = scratch.read().err().unwrap();
    assert!(error.is_missing(), "{error}");
}

/// A static web server over a directory, and the paths it was asked for.
fn serve(dir: &Path) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mirror", listener.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let (dir, log) = (dir.to_owned(), asked.clone());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() > 0 {
                request.push(byte[0]);
            }
            let request = String::from_utf8(request).unwrap();
            let path = request.split(' ').nth(1).unwrap_or_default();
            let path = path.trim_start_matches("/mirror/").to_owned();
            let (status, body) = match fs::read(dir.join(&path)) {
                Ok(body) => ("200 OK", body),
                Err(_) => ("404 Not Found", Vec::new()),
            };
            log.lock().unwrap().push(path);
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream
                .write_all(&[head.as_bytes(), &body].concat())
                .unwrap();
        }
    });
    (url, asked)
}

#[test]
fn a_mirror_is_checked_and_asked_for_each_file_once() {
    let (scratch, _) = published();
    let layout = layout_file(&scratch);
    let cache = Scratch::new();
    let (url, asked) = serve(&scratch.0);
    let chosen = |cache: &Path| {
        let registry = Registry::open(&url, cache);
        registry.pinned()?.layout(hash(HOOK))
    };
    assert!(chosen(&cache.0).unwrap().is_some());
    let first = asked.lock().unwrap().len();
    assert!(chosen(&cache.0).unwrap().is_some());
    assert_eq!(asked.lock().unwrap()[first..], ["snapshots/latest.json"]);
    assert!(asked.lock().unwrap().contains(&layout));

    // A file that was changed in the cache is fetched again.
    for (file, bytes) in cache.files() {
        fs::write(cache.0.join(file), [&bytes[..], b" "].concat()).unwrap();
    }
    assert!(chosen(&cache.0).unwrap().is_some());

    // A mirror that serves something else is refused, and that is not kept.
    let empty = Scratch::new();
    let mut other: Value =
        serde_json::from_slice(&fs::read(scratch.0.join(&layout)).unwrap()).unwrap();
    other["storage"][0]["label"] = json!("admin");
    fs::write(scratch.0.join(&layout), other.to_string()).unwrap();
    let error = chosen(&empty.0).unwrap_err();
    assert!(matches!(error, RegistryError::Corrupt { .. }), "{error}");
    let bad = keccak256(other.to_string());
    assert!(!empty.0.join(bad.to_string()).exists());

    // The copy that was checked still answers.
    assert!(chosen(&cache.0).unwrap().is_some());
}

/// A layout of one variable and its evidence.
fn candidate(label: &str, evidence: Value) -> Candidate {
    let code = B256::repeat_byte(9);
    let layout = json!({
        "compiler": { "language": "manual" },
        "context": { "codeHashes": [code] },
        "storage": [{ "label": label, "slot": "0", "offset": 0, "type": "t_uint256" }],
        "types": { "t_uint256": {
            "encoding": "inplace", "label": "uint256", "numberOfBytes": "32", "decodeAs": "uint",
        } },
    });
    let layout = Layout::parse(layout.to_string().as_bytes()).unwrap();
    let mut envelope = json!({
        "envelope": 1, "layout": layout.id().0, "code_hash": code, "part": "account",
        "status": "active",
    });
    for (name, value) in evidence.as_object().unwrap() {
        envelope[name] = value.clone();
    }
    let envelope = LayoutEnvelope::parse(envelope.to_string().as_bytes()).unwrap();
    Candidate { layout, envelope }
}

fn live(named: u64, contradictions: u64) -> Value {
    json!({ "chain_id": 1, "from": 1, "to": 9, "writes": 90, "named": named, "uncovered": 0,
        "contradictions": contradictions })
}

/// The rule in order: compiler output no live write is against, getters,
/// structure that was tested, compiler output in doubt, and names with no
/// grade. Then the live score, then the smaller id.
#[test]
fn the_strongest_evidence_is_chosen() {
    let build = |quality: &str| json!({ "source": "sourcify", "match": quality });
    let getter = json!({ "selector": "0x18160ddd", "kind": "identity", "probed_at": 7 });
    let tested = json!({ "writes": 90, "blocks": 9, "contradictions": 0, "last_block": 9 });
    let ranked = [
        candidate(
            "best",
            json!({ "build": build("exact"), "live": live(9, 0) }),
        ),
        candidate(
            "fewer",
            json!({ "build": build("exact"), "live": live(8, 0) }),
        ),
        candidate("got", json!({ "entries": { "got": { "getter": getter } } })),
        candidate(
            "seen",
            json!({ "entries": { "seen": { "live": tested } }, "live": live(90, 0) }),
        ),
        candidate(
            "doubted",
            json!({ "build": build("exact"), "live": live(80, 1) }),
        ),
        candidate("part", json!({ "build": build("partial") })),
    ];
    for first in 0..ranked.len() {
        for reversed in [false, true] {
            let mut rest = ranked[first..].to_vec();
            if reversed {
                rest.reverse();
            }
            assert_eq!(select(rest).unwrap(), ranked[first]);
        }
    }
    let equal = ["a", "b"].map(|name| candidate(name, json!({ "build": build("exact") })));
    let smaller = equal.iter().min_by_key(|one| one.layout.id()).unwrap();
    assert_eq!(select(equal.to_vec()).as_ref(), Some(smaller));
    let old = candidate(
        "old",
        json!({ "build": build("exact"), "status": "superseded" }),
    );
    assert_eq!(select(vec![old]), None);
}

/// A hint is good for the one slot it hashes to, and one that is not is never
/// published.
#[test]
fn a_key_hint_is_checked_against_its_slot() {
    let path = SlotPath::slot(U256::from(3)).word_key(U256::from(0x77), HashOrder::KeySlot);
    let slot = path.eval();
    let hint = KeyHint::new(slot, path).unwrap();
    let set = HintSet::new(vec![hint]);
    let scratch = Scratch::new();
    let word = B256::from(slot);
    let file = scratch
        .0
        .join(format!("hints/by-slot/{:02x}{:02x}.rlp", word[0], word[1]));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, set.encode()).unwrap();
    let tree = LocalTree::new(&scratch.0);
    seal(&tree).unwrap();
    let pinned = scratch.read().unwrap();
    let found = |slots: &[U256]| pinned.hints(1, B256::ZERO, slots).unwrap();
    assert_eq!(found(&[slot, U256::from(5)]), set);
    assert!(found(&[U256::from(5)]).hints().is_empty());

    let mut wrong = set.encode();
    let key = wrong.iter().position(|byte| *byte == 0x77).unwrap();
    wrong[key] = 0x78;
    fs::write(&file, wrong).unwrap();
    let error = seal(&tree).unwrap_err();
    assert!(matches!(error, RegistryError::Invalid { .. }), "{error}");
}
