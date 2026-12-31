//! One hash over a whole registry.
//!
//! A tree of the registry is listed in two levels of small text files. The
//! first byte of `keccak256(path)` picks one of 256 lists, each with a line
//! `<path> <keccak256 of the file>` per file, and the root is the list of
//! those lists. So a reader checks one file with two short downloads, and two
//! snapshots share every list that did not change.

use std::collections::BTreeMap;

use alloy_primitives::{B256, keccak256};
use ethm_core::HintSet;
use ethm_eip8317::{Layout, LayoutId};
use ethm_state::{DelegationRules, RecordedBlock};
use serde::{Deserialize, Serialize};

use crate::{
    registry::envelopes_of,
    tree::{LocalTree, RegistryError, RegistrySource, checked, path},
};

/// The directories a snapshot covers.
const TREES: [&str; 6] = ["layouts", "envelopes", "rules", "hints", "blocks", "scores"];

/// The root of one directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeRoot {
    /// `keccak256` of its list of lists.
    pub root: B256,
    /// How many files it has.
    pub files: u64,
}

/// Which snapshot something was made with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotId {
    /// Its number. The first is 1.
    pub number: u64,
    /// `keccak256` of its file, which fixes every byte of the registry.
    pub id: B256,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    snapshot: u64,
    number: u64,
    parent: Option<B256>,
    trees: BTreeMap<String, TreeRoot>,
}

/// The state of a registry at one time. It never changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    id: SnapshotId,
    file: File,
}

impl Snapshot {
    /// Reads what `snapshots/latest.json` points at.
    pub(crate) fn pointer(bytes: &[u8]) -> Result<SnapshotId, RegistryError> {
        serde_json::from_slice(bytes).map_err(|error| RegistryError::invalid(path::LATEST, error))
    }

    /// Reads the file of a snapshot, which must hash to its id.
    pub(crate) fn read(id: SnapshotId, bytes: Vec<u8>) -> Result<Self, RegistryError> {
        let at = path::snapshot(id.number);
        let bytes = checked(&at, bytes, id.id)?;
        let file: File =
            serde_json::from_slice(&bytes).map_err(|error| RegistryError::invalid(&at, error))?;
        if file.snapshot != 1 || file.number != id.number {
            return Err(RegistryError::invalid(
                &at,
                format!("it says snapshot {}, format {}", file.number, file.snapshot),
            ));
        }
        Ok(Self { id, file })
    }

    /// Which one it is.
    pub fn id(&self) -> SnapshotId {
        self.id
    }

    /// The id of the one before it.
    pub fn parent(&self) -> Option<B256> {
        self.file.parent
    }

    /// The root of a directory. `None` when it had no file.
    pub fn tree(&self, name: &str) -> Option<TreeRoot> {
        self.file.trees.get(name).copied()
    }

    /// Every directory it covers with its root, by name.
    pub fn trees(&self) -> impl Iterator<Item = (&str, TreeRoot)> {
        self.file
            .trees
            .iter()
            .map(|(name, root)| (name.as_str(), *root))
    }

    /// The hash the snapshot has for a file, read from its lists by `node`.
    /// `None` when it has no such file.
    pub(crate) fn hash_of(
        &self,
        file: &str,
        node: impl Fn(B256) -> Result<Vec<u8>, RegistryError>,
    ) -> Result<Option<B256>, RegistryError> {
        let tree = file.split('/').next().unwrap_or_default();
        let Some(tree) = self.tree(tree) else {
            return Ok(None);
        };
        let Some(list) = in_list(tree.root, &node(tree.root)?, &shard(file))? else {
            return Ok(None);
        };
        in_list(list, &node(list)?, file)
    }
}

/// A small file of this module, the same bytes for the same value.
fn text(value: &impl Serialize) -> Vec<u8> {
    let mut text = serde_json::to_vec(value).expect("names, numbers and hashes are JSON");
    text.push(b'\n');
    text
}

fn shard(file: &str) -> String {
    format!("{:02x}", keccak256(file)[0])
}

/// The lines of a list, as names with hashes.
fn lines(hash: B256, list: &[u8]) -> Result<Vec<(&str, B256)>, RegistryError> {
    let invalid = |problem: &str| RegistryError::invalid(&path::node(hash), problem);
    std::str::from_utf8(list)
        .map_err(|_| invalid("it is not text"))?
        .lines()
        .map(|line| {
            let (name, hash) = line.rsplit_once(' ')?;
            Some((name, hash.parse().ok()?))
        })
        .collect::<Option<_>>()
        .ok_or_else(|| invalid("a line is not a name and a hash"))
}

fn in_list(hash: B256, list: &[u8], name: &str) -> Result<Option<B256>, RegistryError> {
    let found = lines(hash, list)?.into_iter().find(|(one, _)| *one == name);
    Ok(found.map(|(_, hash)| hash))
}

/// Writes a list, and gives its hash.
fn keep(tree: &LocalTree, lines: &BTreeMap<String, B256>) -> Result<B256, RegistryError> {
    let list: String = lines
        .iter()
        .map(|(name, hash)| format!("{name} {hash}\n"))
        .collect();
    let hash = keccak256(&list);
    if !tree.has(&path::node(hash)) {
        tree.write(&path::node(hash), list.as_bytes())?;
    }
    Ok(hash)
}

/// The newest snapshot of a tree on disk.
pub(crate) fn newest(tree: &LocalTree) -> Result<Option<Snapshot>, RegistryError> {
    tree.read(path::LATEST)?
        .map(|pointer| at(tree, Snapshot::pointer(&pointer)?))
        .transpose()
}

fn at(tree: &LocalTree, id: SnapshotId) -> Result<Snapshot, RegistryError> {
    let file = path::snapshot(id.number);
    let bytes = tree
        .read(&file)?
        .ok_or_else(|| RegistryError::invalid(&file, "it is not there"))?;
    Snapshot::read(id, bytes)
}

/// Every file of a snapshot with its hash.
fn files_of(
    tree: &LocalTree,
    snapshot: &Snapshot,
) -> Result<BTreeMap<String, B256>, RegistryError> {
    let node = |hash: B256| {
        let file = path::node(hash);
        let bytes = tree
            .read(&file)?
            .ok_or_else(|| RegistryError::invalid(&file, "it is not there"))?;
        checked(&file, bytes, hash)
    };
    let mut files = BTreeMap::new();
    for root in snapshot.file.trees.values() {
        for (_, list) in lines(root.root, &node(root.root)?)? {
            let bytes = node(list)?;
            files.extend(
                lines(list, &bytes)?
                    .into_iter()
                    .map(|(name, hash)| (name.to_owned(), hash)),
            );
        }
    }
    Ok(files)
}

/// Whether a file is what its place says. Nothing is published that a reader
/// would refuse.
fn audit(tree: &LocalTree, file: &str, bytes: &[u8]) -> Result<(), RegistryError> {
    let invalid = |problem: String| RegistryError::invalid(file, problem);
    let stem = |suffix: &str| {
        let name = file.rsplit('/').next().unwrap_or_default();
        name.strip_suffix(suffix)
            .ok_or_else(|| invalid(format!("its name does not end in {suffix}")))
    };
    let hash = |text: &str| {
        text.parse::<B256>()
            .map_err(|_| invalid("its name is not a hash".into()))
    };
    match file.split('/').next().unwrap_or_default() {
        "layouts" => {
            let layout = Layout::parse(bytes).map_err(|error| invalid(error.to_string()))?;
            if layout.id() != LayoutId(hash(stem(".json")?)?) {
                return Err(invalid(format!("it is layout {}", layout.id().0)));
            }
        }
        "envelopes" => {
            let layout = |id: LayoutId| tree.read(&path::layout(id));
            envelopes_of(hash(stem(".json")?)?, file, bytes, layout)?;
        }
        "rules" => {
            DelegationRules::parse(bytes).map_err(|error| invalid(error.to_string()))?;
        }
        "hints" => {
            let set = HintSet::decode(bytes).map_err(|error| invalid(error.to_string()))?;
            let mut slots = set.hints().iter().map(|hint| hint.slot());
            if file.starts_with("hints/by-slot/")
                && let Some(slot) = slots.find(|slot| path::hint(*slot) != file)
            {
                return Err(invalid(format!("it has the hint for slot {slot:#x}")));
            }
        }
        "blocks" => {
            let block = RecordedBlock::read(bytes).map_err(|error| invalid(error.to_string()))?;
            let (input, _) = block.check().map_err(|error| invalid(error.to_string()))?;
            if file != path::block(input.chain_id(), input.number(), block.hash) {
                return Err(invalid(format!("it is block {}", input.number())));
            }
        }
        _ => {
            serde_json::from_slice::<serde_json::Value>(bytes)
                .map_err(|error| invalid(error.to_string()))?;
        }
    }
    Ok(())
}

/// Makes the next snapshot of a tree on disk. When nothing changed since the
/// last one, that one is given and nothing is written.
///
/// Every file that is new is checked first, and one that is not what its
/// place says stops it. A tree with no delegation rules gets those of this
/// build: they decide which layout an account is read with, so a snapshot
/// that did not name them would not say how a row was made.
pub fn seal(tree: &LocalTree) -> Result<Snapshot, RegistryError> {
    if !tree.has(path::RULES) {
        tree.write(path::RULES, DelegationRules::built_in())?;
    }
    let last = newest(tree)?;
    let known = match &last {
        Some(last) => files_of(tree, last)?,
        None => BTreeMap::new(),
    };
    let mut trees = BTreeMap::new();
    for name in TREES {
        let mut lists: BTreeMap<String, BTreeMap<String, B256>> = BTreeMap::new();
        let mut files = 0;
        for file in tree.list(name)? {
            let bytes = tree
                .read(&file)?
                .ok_or_else(|| RegistryError::invalid(&file, "it went away"))?;
            let hash = keccak256(&bytes);
            if known.get(&file) != Some(&hash) {
                audit(tree, &file, &bytes)?;
                if path::changes(&file) {
                    tree.hold(&file, &bytes, hash)?;
                }
            }
            lists.entry(shard(&file)).or_default().insert(file, hash);
            files += 1;
        }
        if files == 0 {
            continue;
        }
        let lists = lists
            .into_iter()
            .map(|(shard, files)| Ok((shard, keep(tree, &files)?)))
            .collect::<Result<_, RegistryError>>()?;
        let root = keep(tree, &lists)?;
        trees.insert(name.to_owned(), TreeRoot { root, files });
    }
    if let Some(last) = &last
        && last.file.trees == trees
    {
        return Ok(last.clone());
    }
    let number = last.as_ref().map_or(1, |last| last.id.number + 1);
    let file = File {
        snapshot: 1,
        number,
        parent: last.map(|last| last.id.id),
        trees,
    };
    let bytes = text(&file);
    let id = SnapshotId {
        number,
        id: keccak256(&bytes),
    };
    tree.write(&path::snapshot(number), &bytes)?;
    // Last, so a reader never finds a snapshot whose files are not there.
    tree.write(path::LATEST, &text(&id))?;
    Ok(Snapshot { id, file })
}

/// Checks a tree on disk against its newest snapshot, or an older one, with
/// no network: the snapshot's own hash, every one before it, and every file.
/// Gives the snapshot and how many files it has.
pub fn verify(tree: &LocalTree, number: Option<u64>) -> Result<(Snapshot, usize), RegistryError> {
    let missing = || RegistryError::NoSnapshot(tree.name());
    let mut snapshot = newest(tree)?.ok_or_else(missing)?;
    let mut wanted = None;
    loop {
        if number.is_none_or(|number| number == snapshot.id.number) && wanted.is_none() {
            wanted = Some(snapshot.clone());
        }
        let Some(parent) = snapshot.file.parent else {
            break;
        };
        let before = SnapshotId {
            number: snapshot.id.number.saturating_sub(1),
            id: parent,
        };
        snapshot = at(tree, before)?;
    }
    let wanted = wanted.ok_or_else(|| {
        RegistryError::invalid(path::LATEST, "there is no snapshot with that number")
    })?;
    let files = files_of(tree, &wanted)?;
    let read = |file: &str, hash: B256| {
        let bytes = tree.fetch(file, hash)?;
        let bytes = bytes.ok_or_else(|| RegistryError::invalid(file, "it is not there"))?;
        checked(file, bytes, hash)
    };
    // Every hash first: a file is only looked into when the ones it refers to
    // are the published ones.
    for (file, hash) in &files {
        read(file, *hash)?;
    }
    for (file, hash) in &files {
        audit(tree, file, &read(file, *hash)?)?;
    }
    Ok((wanted, files.len()))
}
