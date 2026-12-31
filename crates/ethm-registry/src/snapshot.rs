//! One hash over a whole registry.
//!
//! A tree of the registry is listed in two levels of small text files. The
//! first byte of `keccak256(path)` picks one of 256 lists, each with a line
//! `<path> <keccak256 of the file>` per file, and the root is the list of
//! those lists. So a reader checks one file with two short downloads, and two
//! snapshots share every list that did not change.

use std::collections::BTreeMap;

use alloy_primitives::{B256, keccak256};
use serde::{Deserialize, Serialize};

use crate::tree::{RegistryError, checked, path};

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
pub(crate) struct File {
    pub(crate) snapshot: u64,
    pub(crate) number: u64,
    pub(crate) parent: Option<B256>,
    pub(crate) trees: BTreeMap<String, TreeRoot>,
}

/// The state of a registry at one time. It never changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub(crate) id: SnapshotId,
    pub(crate) file: File,
}

impl Snapshot {
    /// Reads what `snapshots/latest.json` points at.
    pub(crate) fn pointer(bytes: &[u8]) -> Result<SnapshotId, RegistryError> {
        serde_json::from_slice(bytes).map_err(|error| RegistryError::invalid(path::LATEST, error))
    }

    /// Reads the file of a snapshot, which must hash to its id.
    pub(crate) fn read(id: SnapshotId, bytes: Vec<u8>) -> Result<Self, RegistryError> {
        let at = path::snapshot(id.number);
        let snapshot = Self::of(&at, id.id, bytes)?;
        if snapshot.id != id {
            let found = snapshot.id.number;
            return Err(RegistryError::invalid(
                &at,
                format!("it is snapshot {found}"),
            ));
        }
        Ok(snapshot)
    }

    /// Reads the snapshot with this root from the file `at`.
    pub(crate) fn of(at: &str, root: B256, bytes: Vec<u8>) -> Result<Self, RegistryError> {
        let bytes = checked(at, bytes, root)?;
        let file: File =
            serde_json::from_slice(&bytes).map_err(|error| RegistryError::invalid(at, error))?;
        let invalid = |problem: String| Err(RegistryError::invalid(at, problem));
        if file.snapshot != 1 {
            return invalid(format!("it has format {}", file.snapshot));
        }
        // A history that ends early would hide what was before it.
        if file.number == 0 || (file.number == 1) != file.parent.is_none() {
            return invalid(format!(
                "it is snapshot {}, and only the first has none before it",
                file.number
            ));
        }
        let id = SnapshotId {
            number: file.number,
            id: root,
        };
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

/// Which of the lists has a file.
pub(crate) fn shard(file: &str) -> String {
    format!("{:02x}", keccak256(file)[0])
}

/// The lines of a list, as names with hashes. Each name is there once: a
/// second line for one would be seen by some readers and not by others.
pub(crate) fn lines(hash: B256, list: &[u8]) -> Result<Vec<(&str, B256)>, RegistryError> {
    let invalid = |problem: &str| RegistryError::invalid(&path::node(hash), problem);
    let lines: Vec<(&str, B256)> = std::str::from_utf8(list)
        .map_err(|_| invalid("it is not text"))?
        .lines()
        .map(|line| {
            let (name, hash) = line.rsplit_once(' ')?;
            Some((name, hash.parse().ok()?))
        })
        .collect::<Option<_>>()
        .ok_or_else(|| invalid("a line is not a name and a hash"))?;
    if lines.windows(2).any(|two| two[0].0 >= two[1].0) {
        return Err(invalid("its names are not in order, each once"));
    }
    Ok(lines)
}

fn in_list(hash: B256, list: &[u8], name: &str) -> Result<Option<B256>, RegistryError> {
    let found = lines(hash, list)?.into_iter().find(|(one, _)| *one == name);
    Ok(found.map(|(_, hash)| hash))
}
