//! One hash over a whole registry, whoever serves it.

mod common;

use std::{collections::BTreeMap, fs, os::unix::fs::symlink, path::Path};

use alloy_primitives::{Address, B256, U256, keccak256};
use common::{Scratch, fixtures, hash, mirror::serve, wrote};
use ethm_core::{HintSet, KeyHint, LayoutSet, Recipes, prepare};
use ethm_eip8317::{HashOrder, Layout, LayoutEnvelope, Root, SlotPath};
use ethm_registry::{
    Candidate, LocalTree, Pinned, Registry, RegistryError, ingest_export, seal, select, verify,
};
use serde_json::{Value, json};

/// The code of a real hook contract in the export.
const HOOK: &str = "0x5be8915265e76b37aff3bc974d915283120f048e4ce378bd32fab55e7ccef1bb";
/// An account with some code. No layout here is bound to one.
const HOLDER: Address = Address::repeat_byte(0x11);

/// Balances of a token that packs them itself.
const RECIPE: &str = "recipes/solady-erc20.json";

fn published() -> (Scratch, LocalTree) {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    fs::create_dir(scratch.0.join("recipes")).unwrap();
    let recipe = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("rules")
        .join(RECIPE);
    fs::copy(recipe, scratch.0.join(RECIPE)).unwrap();
    ingest_export(&fixtures().join("sourcify-export"), &tree).unwrap();
    seal(&tree).unwrap();
    (scratch, tree)
}

fn layout_file(scratch: &Scratch) -> String {
    let chosen = scratch
        .read()
        .unwrap()
        .layout(1, HOLDER, hash(HOOK))
        .unwrap()
        .unwrap();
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
    assert!(first.tree("rules").is_some());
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
    // 8 layouts, 6 code hashes, the rules and a recipe.
    assert_eq!(files, 16);
    // The snapshot before it can still be read whole.
    assert_eq!(verify(&tree, Some(1)).unwrap(), (first, 16));
}

/// Each kind of file with one byte changed. The change is found when the file
/// is read, and by the check of the whole tree.
#[test]
fn a_changed_byte_in_any_file_is_refused() {
    let (scratch, tree) = published();
    let layout = layout_file(&scratch);
    let files = scratch.files();
    let snapshot = "snapshots/1.json".to_owned();
    let by_hand = ["rules/delegation.json", RECIPE].map(|file| {
        let bytes = fs::read(scratch.0.join(file)).unwrap();
        [file.to_owned(), format!("published/{}", keccak256(bytes))]
    });
    for (file, bytes) in &files {
        if file == "snapshots/latest.json" {
            continue;
        }
        let mut changed = bytes.clone();
        let last = changed.len() - 3;
        changed[last] ^= 1;
        fs::write(scratch.0.join(file), &changed).unwrap();
        // People edit these in place, so the snapshot has a copy. One of the
        // two is enough.
        let copies = by_hand.iter().find(|copies| copies.contains(file));
        if let Some(copies) = copies {
            verify(&tree, None).unwrap();
            for copy in copies {
                fs::write(scratch.0.join(copy), &changed).unwrap();
            }
        }
        let error = verify(&tree, None).unwrap_err();
        // What a snapshot holds on to is the same file under another name.
        let same = |path: &String| files.contains(&(path.clone(), bytes.clone()));
        assert!(
            matches!(&error, RegistryError::Corrupt { path, .. } if path == file || same(path)),
            "{file}: {error}"
        );
        assert!(!error.is_missing());
        if [&layout, &snapshot].contains(&file) {
            let read = scratch
                .read()
                .and_then(|at| at.layout(1, HOLDER, hash(HOOK)));
            assert!(
                matches!(read, Err(RegistryError::Corrupt { .. })),
                "{file} was used"
            );
        }
        fs::write(scratch.0.join(file), bytes).unwrap();
        if let Some(copies) = copies {
            for copy in copies {
                fs::write(scratch.0.join(copy), bytes).unwrap();
            }
        }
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

/// The new snapshot would name an envelope for a layout it does not have, and
/// every reader of that code would be stopped by it.
#[test]
fn a_layout_that_went_away_stops_a_snapshot() {
    let (scratch, tree) = published();
    let layout = layout_file(&scratch);
    fs::remove_file(scratch.0.join(&layout)).unwrap();
    let error = seal(&tree).unwrap_err();
    assert!(
        matches!(&error, RegistryError::Invalid { path, .. } if path.starts_with("envelopes/")),
        "{error}"
    );
    assert_eq!(scratch.read().unwrap().snapshot().id().number, 1);
}

/// The lists of a snapshot: the files of each part of each directory.
type Lists = BTreeMap<String, BTreeMap<String, Vec<(String, B256)>>>;

/// A snapshot somebody made by hand, with every hash in it right.
struct Forged {
    number: u64,
    parent: Option<B256>,
    lists: Lists,
    /// What it says it has more than it does.
    more: u64,
}

impl Forged {
    fn of(scratch: &Scratch) -> Self {
        let read = |file: String| fs::read_to_string(scratch.0.join(file)).unwrap();
        let list = |hash: &str| -> Vec<(String, B256)> {
            read(format!("nodes/{hash}.txt"))
                .lines()
                .map(|line| line.rsplit_once(' ').unwrap())
                .map(|(name, found)| (name.into(), self::hash(found)))
                .collect()
        };
        let snapshot: Value = serde_json::from_str(&read("snapshots/1.json".into())).unwrap();
        let trees = snapshot["trees"].as_object().unwrap().iter();
        let lists = trees.map(|(name, root)| {
            let parts = list(root["root"].as_str().unwrap()).into_iter();
            let parts = parts.map(|(part, hash)| (part, list(&hash.to_string())));
            (name.clone(), parts.collect())
        });
        Self {
            number: 1,
            parent: None,
            lists: lists.collect(),
            more: 0,
        }
    }

    fn publish(&self, scratch: &Scratch) {
        let put = |file: String, text: &str| fs::write(scratch.0.join(file), text).unwrap();
        let keep = |lines: &[(String, B256)]| {
            let text: String = lines
                .iter()
                .map(|(name, hash)| format!("{name} {hash}\n"))
                .collect();
            let hash = keccak256(&text);
            put(format!("nodes/{hash}.txt"), &text);
            hash
        };
        let trees: BTreeMap<&String, Value> = self
            .lists
            .iter()
            .map(|(name, parts)| {
                let files = parts.values().map(Vec::len).sum::<usize>() as u64 + self.more;
                let parts: Vec<_> = parts
                    .iter()
                    .map(|(part, files)| (part.clone(), keep(files)))
                    .collect();
                (name, json!({ "root": keep(&parts), "files": files }))
            })
            .collect();
        let text = json!({ "snapshot": 1, "number": self.number, "parent": self.parent,
            "trees": trees })
        .to_string();
        let id = keccak256(&text);
        put(format!("snapshots/{}.json", self.number), &text);
        put(format!("published/{id}"), &text);
        let latest = json!({ "number": self.number, "id": id });
        put("snapshots/latest.json".into(), &latest.to_string());
    }

    /// Takes a file out of its list.
    fn take(&mut self, file: &str) -> (String, B256) {
        let name = file.split('/').next().unwrap();
        let parts = self.lists.get_mut(name).unwrap();
        let list = parts
            .values_mut()
            .find(|list| list.iter().any(|(one, _)| one == file))
            .unwrap();
        let at = list.iter().position(|(one, _)| one == file).unwrap();
        list.remove(at)
    }
}

/// What a check of every hash does not see. Each of these would answer a
/// reader with less than the snapshot says it has, or with something else.
#[test]
fn a_snapshot_with_the_right_hashes_and_the_wrong_lists_is_refused() {
    type Change = fn(&mut Forged, &str);
    let changes: [(&str, Change, &str); 10] = [
        ("nothing", |_, _| {}, ""),
        (
            "a layout that is on disk alone",
            |forged, layout| drop(forged.take(layout)),
            "is not there",
        ),
        ("a count", |forged, _| forged.more = 1, "it says "),
        (
            "a file in the list of another one",
            |forged, layout| {
                let moved = forged.take(layout);
                let part = u8::from_str_radix(&part_of(layout), 16).unwrap() ^ 1;
                let parts = forged.lists.get_mut("layouts").unwrap();
                parts.insert(format!("{part:02x}"), vec![moved]);
            },
            "is not a file of its place",
        ),
        (
            "a file of another directory",
            |forged, layout| {
                let moved = forged.take(layout);
                let rules = forged.lists.get_mut("rules").unwrap();
                rules.insert(part_of(layout), vec![moved]);
            },
            "is not a file of its place",
        ),
        (
            "a file that is there twice",
            |forged, layout| {
                let (name, hash) = forged.take(layout);
                let parts = forged.lists.get_mut("layouts").unwrap();
                let list = parts.entry(part_of(layout)).or_default();
                list.extend([(name.clone(), hash), (name, hash)]);
            },
            "not in order, each once",
        ),
        (
            "a path out of the registry",
            |forged, _| {
                let out = "layouts/../../elsewhere.json".to_owned();
                let parts = forged.lists.get_mut("layouts").unwrap();
                parts.insert(part_of(&out), vec![(out, B256::ZERO)]);
            },
            "is not a file of its place",
        ),
        (
            "more recipes than a reader takes",
            |forged, _| {
                let parts = forged.lists.get_mut("recipes").unwrap();
                parts.clear();
                for n in 0..=Recipes::MOST {
                    let file = format!("recipes/r{n:03}.json");
                    let part = parts.entry(part_of(&file)).or_default();
                    part.push((file, B256::ZERO));
                }
            },
            "257 recipes, and a reader takes 256",
        ),
        (
            "a later one with none before it",
            |forged, _| forged.number = 2,
            "only the first has none before it",
        ),
        (
            "a first one with one before it",
            |forged, _| forged.parent = Some(B256::repeat_byte(7)),
            "only the first has none before it",
        ),
    ];
    for (what, change, wanted) in changes {
        let (scratch, tree) = published();
        let layout = layout_file(&scratch);
        let mut forged = Forged::of(&scratch);
        change(&mut forged, &layout);
        forged.publish(&scratch);
        match verify(&tree, None) {
            Ok(_) => assert_eq!(what, "nothing"),
            Err(error) => {
                assert!(!wanted.is_empty() && !error.is_missing(), "{what}: {error}");
                assert!(error.to_string().contains(wanted), "{what}: {error}");
            }
        }
    }
}

/// The list a file is in: the first byte of the hash of its path.
fn part_of(file: &str) -> String {
    format!("{:02x}", keccak256(file)[0])
}

/// A tree can come from somebody else, with links in it to files that are not
/// theirs to publish or to write.
#[test]
fn a_link_in_a_tree_is_not_followed() {
    let refused = |result: Result<(), RegistryError>| {
        let error = result.unwrap_err();
        assert!(error.to_string().contains("there is a link"), "{error}");
    };
    // The whole directory, and one file of it.
    for whole in [true, false] {
        let (scratch, tree) = published();
        let layout = layout_file(&scratch);
        let place = if whole { "layouts" } else { &layout };
        let elsewhere = Scratch::new();
        fs::rename(scratch.0.join(place), elsewhere.0.join("moved")).unwrap();
        symlink(elsewhere.0.join("moved"), scratch.0.join(place)).unwrap();
        refused(seal(&tree).map(drop));
        refused(verify(&tree, None).map(drop));
        let read = scratch.read().unwrap().layout(1, HOLDER, hash(HOOK));
        refused(read.map(drop));
    }
    // A job writes nothing through one.
    let (scratch, elsewhere) = (Scratch::new(), Scratch::new());
    symlink(&elsewhere.0, scratch.0.join("layouts")).unwrap();
    ingest_export(
        &fixtures().join("sourcify-export"),
        &LocalTree::new(&scratch.0),
    )
    .unwrap_err();
    assert!(elsewhere.files().is_empty());
}

#[test]
fn a_registry_that_was_never_published_says_so() {
    let scratch = Scratch::new();
    let error = scratch.read().err().unwrap();
    assert!(error.is_missing(), "{error}");
}

#[test]
fn a_mirror_is_checked_and_asked_for_each_file_once() {
    let (scratch, _) = published();
    let layout = layout_file(&scratch);
    let cache = Scratch::new();
    let (url, asked) = serve(&scratch.0);
    let chosen = |cache: &Path| {
        let registry = Registry::open(&url, None, cache)?;
        registry.pinned()?.layout(1, HOLDER, hash(HOOK))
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

/// A layout of a variable and the `rest`, with its evidence.
fn candidate(label: &str, evidence: Value) -> Candidate {
    let code = B256::repeat_byte(9);
    let layout = json!({
        "compiler": { "language": "manual" },
        "context": { "codeHashes": [code] },
        "storage": [
            { "label": label, "slot": "0", "offset": 0, "type": "t_uint256" },
            { "label": "rest", "slot": "1", "offset": 0, "type": "t_uint256" },
        ],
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

fn against(kind: &str, entry: &str) -> Value {
    json!([{ "kind": kind, "entry": entry, "block": 0, "idx": 0, "account": Address::ZERO,
        "slot": "0x0", "mask": "0x0" }])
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
            "twinned",
            json!({ "build": build("exact"), "live": live(89, 0),
                "contradictions": against("twin", "rest") }),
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
            assert_eq!(select(&rest).unwrap(), &ranked[first]);
        }
    }
    let equal = ["a", "b"].map(|name| candidate(name, json!({ "build": build("exact") })));
    let smaller = equal.iter().min_by_key(|one| one.layout.id()).unwrap();
    assert_eq!(select(&equal), Some(smaller));
    // Two with no grade: one was shown wrong. It is not chosen, though its id
    // is the smaller one.
    let part = ["a", "b"].map(|name| candidate(name, json!({ "build": build("partial") })));
    let [wrong, clean] = if part[0].layout.id() < part[1].layout.id() {
        ["a", "b"]
    } else {
        ["b", "a"]
    };
    let wrong = candidate(
        wrong,
        json!({ "build": build("partial"), "status": "contradicted",
            "contradictions": against("twin", "rest") }),
    );
    let clean = candidate(clean, json!({ "build": build("partial") }));
    assert_eq!(select([&wrong, &clean]), Some(&clean));
    let old = candidate(
        "old",
        json!({ "build": build("exact"), "status": "superseded" }),
    );
    assert_eq!(select([&old]), None);
}

/// A hint is good for the one slot it hashes to, and one that is not is never
/// published.
#[test]
fn a_key_hint_is_checked_against_its_slot() {
    let path =
        SlotPath::slot(U256::from(3)).word_key(U256::from_be_bytes([0x77; 32]), HashOrder::KeySlot);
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
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let found = |slots: &[U256]| {
        let input = wrote(HOLDER, slots);
        pinned
            .supplied(&prepare(&input, &layouts, &none).unplaced())
            .unwrap()
    };
    assert_eq!(found(&[slot, slot + U256::from(1)]), set);
    assert!(found(&[slot + U256::from(1)]).hints().is_empty());

    let mut wrong = set.encode();
    let key = wrong.iter().position(|byte| *byte == 0x77).unwrap();
    wrong[key] = 0x78;
    fs::write(&file, wrong).unwrap();
    let error = seal(&tree).unwrap_err();
    assert!(matches!(error, RegistryError::Invalid { .. }), "{error}");
}

/// Recipes are part of the snapshot, and what they find is checked by its
/// hash. So they are used from a snapshot nobody vouches for as well.
#[test]
fn a_recipe_of_a_snapshot_places_a_write() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    // `my.space` as an ERC-7201 namespace, which no block shows.
    let path = SlotPath::at(Root::Erc7201("my.space".into())).plus(U256::from(2));
    let input = wrote(HOLDER, &[path.eval()]);
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let placed = |pinned: &Pinned| {
        let block = prepare(&input, &layouts, &none);
        let supplied = pinned.supplied(&block.unplaced()).unwrap();
        block.hinted(supplied).unplaced().slots().is_empty()
    };

    let built_in = seal(&tree).unwrap();
    let recipes = built_in.tree("recipes").unwrap().files;
    assert!(recipes > 20, "{recipes} recipes come with this build");
    assert!(!placed(&scratch.read().unwrap()));

    let recipe = json!({"recipe": 1, "name": "my-space", "about": "a namespace of mine",
        "source": "https://eips.ethereum.org/EIPS/eip-7201", "accounts": [HOLDER],
        "slots": [{"from": {"erc7201": ["my.space"]}}]});
    let file = scratch.0.join("recipes/my-space.json");
    fs::write(&file, recipe.to_string()).unwrap();
    let with = seal(&tree).unwrap();
    assert_eq!(with.tree("recipes").unwrap().files, recipes + 1);
    assert!(placed(&scratch.read().unwrap()));
    let (url, _) = serve(&scratch.0);
    let cache = Scratch::new();
    let mirror = Registry::open(&url, None, &cache.0).unwrap();
    let pinned = mirror.pinned().unwrap();
    assert!(!pinned.is_vouched());
    assert!(placed(&pinned));

    // Another name than its file, no recipe at all, and none.
    fs::rename(&file, scratch.0.join("recipes/other.json")).unwrap();
    let error = seal(&tree).unwrap_err().to_string();
    assert!(error.contains("it is the recipe \"my-space\""), "{error}");
    fs::write(scratch.0.join("recipes/other.json"), "{}").unwrap();
    assert!(
        seal(&tree)
            .unwrap_err()
            .to_string()
            .contains("not a recipe")
    );
    fs::remove_dir_all(scratch.0.join("recipes")).unwrap();
    fs::create_dir(scratch.0.join("recipes")).unwrap();
    assert_eq!(seal(&tree).unwrap().tree("recipes"), None);
    assert!(!placed(&scratch.read().unwrap()));
}

/// Whoever makes a snapshot can give every file its right hash. The hint in
/// it still has to hash to its slot, for a reader who vouches for nobody.
#[test]
fn a_forged_hint_in_a_sound_snapshot_is_refused() {
    let key = U256::from_be_bytes([0x77; 32]);
    let slot = SlotPath::slot(U256::from(3))
        .word_key(key, HashOrder::KeySlot)
        .eval();
    let path = SlotPath::slot(U256::from(3)).word_key(key, HashOrder::KeySlot);
    let set = HintSet::new(vec![KeyHint::new(slot, path).unwrap()]);
    let input = wrote(HOLDER, &[slot]);
    let word = B256::from(slot);
    let file = format!("hints/by-slot/{:02x}{:02x}.rlp", word[0], word[1]);
    for forged in [false, true] {
        let (scratch, tree) = published();
        fs::create_dir_all(scratch.0.join("hints/by-slot")).unwrap();
        fs::write(scratch.0.join(&file), set.encode()).unwrap();
        fs::remove_dir_all(scratch.0.join("snapshots")).unwrap();
        seal(&tree).unwrap();
        if forged {
            let mut bytes = set.encode();
            let key = bytes.iter().position(|byte| *byte == 0x77).unwrap();
            bytes[key] = 0x78;
            fs::write(scratch.0.join(&file), &bytes).unwrap();
            let mut snapshot = Forged::of(&scratch);
            let (name, _) = snapshot.take(&file);
            let parts = snapshot.lists.get_mut("hints").unwrap();
            let list = parts.get_mut(&part_of(&file)).unwrap();
            list.push((name, keccak256(&bytes)));
            snapshot.publish(&scratch);
        }
        let (layouts, none) = (LayoutSet::empty(), HintSet::default());
        let supplied = scratch
            .read()
            .unwrap()
            .supplied(&prepare(&input, &layouts, &none).unplaced());
        if forged {
            let error = supplied.unwrap_err();
            assert!(matches!(&error, RegistryError::Invalid { path, .. } if *path == file));
            assert!(verify(&tree, None).is_err());
        } else {
            assert_eq!(supplied.unwrap(), set);
        }
    }
}
