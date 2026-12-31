//! Reading a published registry, one checked file at a time.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use alloy_primitives::{B256, U256};
use ethm_core::{HintSet, KeyHint};
use ethm_eip8317::{Layout, LayoutEnvelope, LayoutId, Status};
use ethm_state::DelegationRules;
use serde_json::Value;

use crate::{
    snapshot::{Snapshot, SnapshotId},
    tree::{HttpTree, LocalTree, RegistryError, RegistrySource, checked, path},
};

/// How long a snapshot is used before a newer one is looked for.
const FRESH: Duration = Duration::from_secs(60);
/// How long a registry that gave no answer is not asked again. A reader does
/// not wait for it with every question.
const SILENT: Duration = Duration::from_secs(10);
/// Choices and lists in memory.
const REMEMBERED: usize = 20_000;

/// A layout with its evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The layout.
    pub layout: Layout,
    /// What backs its names.
    pub envelope: LayoutEnvelope,
}

/// The one layout to read some code's storage with, among those a registry
/// has for it.
///
/// The strongest claim that is left wins, in the order
/// [`Strength`](ethm_eip8317::Strength) has them, then the layout that
/// explained more live writes, then the smaller id. One whose names have no
/// grade, as those of source that matches only in part, is the last choice:
/// it still says where things are. An entry that was shown wrong is not
/// dropped here: its envelope says so, and no name of it is printed.
pub fn select(candidates: Vec<Candidate>) -> Option<Candidate> {
    candidates
        .into_iter()
        .filter(|one| one.envelope.status() != Status::Superseded)
        .max_by_key(|one| {
            let id = one.layout.id();
            (one.envelope.standing(&one.layout), Reverse(id))
        })
}

/// The layouts in an `envelopes/<code hash>.json`, each with its file from
/// `layout`. Every envelope has to be for that code and for its layout.
pub(crate) fn envelopes_of(
    code_hash: B256,
    file: &str,
    bytes: &[u8],
    layout: impl Fn(LayoutId) -> Result<Option<Vec<u8>>, RegistryError>,
) -> Result<Vec<Candidate>, RegistryError> {
    let invalid = |problem: String| RegistryError::invalid(file, problem);
    let list: Vec<Value> =
        serde_json::from_slice(bytes).map_err(|error| invalid(error.to_string()))?;
    list.iter()
        .map(|envelope| {
            let envelope = LayoutEnvelope::parse(envelope.to_string().as_bytes())
                .map_err(|error| invalid(error.to_string()))?;
            let id = envelope.layout();
            let bytes =
                layout(id)?.ok_or_else(|| invalid(format!("layout {} is not there", id.0)))?;
            let layout = Layout::parse(&bytes)
                .map_err(|error| RegistryError::invalid(&path::layout(id), error))?;
            envelope
                .check(&layout)
                .map_err(|error| invalid(error.to_string()))?;
            let bound = layout
                .code_hashes()
                .is_some_and(|hashes| hashes.contains(&code_hash));
            if envelope.code_hash() != code_hash || !bound {
                return Err(invalid(format!("layout {} is for other code", id.0)));
            }
            Ok(Candidate { layout, envelope })
        })
        .collect()
}

type Answer = Result<Arc<Pinned>, RegistryError>;

/// A registry that is read, and never written.
pub struct Registry {
    source: Arc<dyn RegistrySource>,
    held: Mutex<Option<(Instant, Answer)>>,
}

impl Registry {
    /// The registry in a directory or below an `http(s)://` URL. What comes
    /// over the network is kept in `cache`. Nothing is read yet.
    pub fn open(at: &str, cache: &Path) -> Self {
        let source: Arc<dyn RegistrySource> =
            if at.starts_with("http://") || at.starts_with("https://") {
                Arc::new(HttpTree::new(at, cache))
            } else {
                Arc::new(LocalTree::new(at))
            };
        Self::new(source)
    }

    /// The registry whose files `source` gives.
    pub fn new(source: Arc<dyn RegistrySource>) -> Self {
        Self {
            source,
            held: Mutex::default(),
        }
    }

    /// The directory, or the scheme and host.
    pub fn name(&self) -> String {
        self.source.name()
    }

    /// The newest snapshot, to answer one question from. A registry that
    /// cannot be reached now is read from the last one that was.
    pub fn pinned(&self) -> Result<Arc<Pinned>, RegistryError> {
        let held = lock(&self.held).clone();
        if let Some((at, answer)) = &held
            && at.elapsed() < if answer.is_ok() { FRESH } else { SILENT }
        {
            return answer.clone();
        }
        let before = held.and_then(|(_, answer)| answer.ok());
        let answer = match (self.newest(), before) {
            (Ok(id), Some(pinned)) if pinned.snapshot.id() == id => Ok(pinned),
            (Ok(id), _) => self.pin(id).map(Arc::new),
            (Err(error), Some(pinned)) if error.is_missing() => Ok(pinned),
            (Err(error), _) => Err(error),
        };
        *lock(&self.held) = Some((Instant::now(), answer.clone()));
        answer
    }

    fn newest(&self) -> Result<SnapshotId, RegistryError> {
        let pointer = self
            .source
            .latest()?
            .ok_or_else(|| RegistryError::NoSnapshot(self.name()))?;
        Snapshot::pointer(&pointer)
    }

    fn pin(&self, id: SnapshotId) -> Result<Pinned, RegistryError> {
        let file = path::snapshot(id.number);
        let bytes = self
            .source
            .fetch(&file, id.id)?
            .ok_or_else(|| RegistryError::invalid(&file, "it is not there"))?;
        Ok(Pinned {
            source: self.source.clone(),
            snapshot: Snapshot::read(id, bytes)?,
            lists: Mutex::default(),
            chosen: Mutex::default(),
        })
    }
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A registry as one snapshot has it. Every file it gives hashes to what the
/// snapshot says, whoever served it.
pub struct Pinned {
    source: Arc<dyn RegistrySource>,
    snapshot: Snapshot,
    lists: Mutex<HashMap<B256, Vec<u8>>>,
    chosen: Mutex<HashMap<B256, Option<Arc<Candidate>>>>,
}

impl Pinned {
    /// The snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    fn fetch(&self, file: &str, hash: B256) -> Result<Vec<u8>, RegistryError> {
        let bytes = self
            .source
            .fetch(file, hash)?
            .ok_or_else(|| RegistryError::invalid(file, "it is not there"))?;
        checked(file, bytes, hash)
    }

    /// A file of the snapshot. `None` when it has no such file, whatever the
    /// source has.
    fn read(&self, file: &str) -> Result<Option<Vec<u8>>, RegistryError> {
        let list = |hash: B256| {
            if let Some(known) = lock(&self.lists).get(&hash) {
                return Ok(known.clone());
            }
            let bytes = self.fetch(&path::node(hash), hash)?;
            let mut lists = lock(&self.lists);
            if lists.len() >= REMEMBERED {
                lists.clear();
            }
            lists.insert(hash, bytes.clone());
            Ok(bytes)
        };
        match self.snapshot.hash_of(file, list)? {
            Some(hash) => self.fetch(file, hash).map(Some),
            None => Ok(None),
        }
    }

    /// Every layout there is for the code with this hash.
    pub fn candidates(&self, code_hash: B256) -> Result<Vec<Candidate>, RegistryError> {
        let file = path::envelopes(code_hash);
        match self.read(&file)? {
            Some(bytes) => {
                envelopes_of(code_hash, &file, &bytes, |id| self.read(&path::layout(id)))
            }
            None => Ok(Vec::new()),
        }
    }

    /// The layout to read the storage of this code with: [`select`] among
    /// the [`candidates`](Self::candidates).
    pub fn layout(&self, code_hash: B256) -> Result<Option<Arc<Candidate>>, RegistryError> {
        if let Some(known) = lock(&self.chosen).get(&code_hash) {
            return Ok(known.clone());
        }
        let chosen = select(self.candidates(code_hash)?).map(Arc::new);
        let mut memory = lock(&self.chosen);
        if memory.len() >= REMEMBERED {
            memory.clear();
        }
        memory.insert(code_hash, chosen.clone());
        Ok(chosen)
    }

    /// The Key Hints for some slots of a block: those that came with the
    /// block, and those any block before it showed. Each is checked by its
    /// own hash when it is read.
    pub fn hints(
        &self,
        chain_id: u64,
        block: B256,
        slots: &[U256],
    ) -> Result<HintSet, RegistryError> {
        let mut found: BTreeMap<U256, KeyHint> = BTreeMap::new();
        let mut take = |file: String| -> Result<(), RegistryError> {
            let Some(bytes) = self.read(&file)? else {
                return Ok(());
            };
            let set =
                HintSet::decode(&bytes).map_err(|error| RegistryError::invalid(&file, error))?;
            let wanted = set
                .hints()
                .iter()
                .filter(|hint| slots.contains(&hint.slot()));
            found.extend(wanted.map(|hint| (hint.slot(), hint.clone())));
            Ok(())
        };
        let files: BTreeSet<String> = slots.iter().map(|slot| path::hint(*slot)).collect();
        for file in files {
            take(file)?;
        }
        take(path::hints(chain_id, block))?;
        Ok(HintSet::new(found.into_values().collect()))
    }

    /// The rules for proxies no standard slot tells. `None` when the registry
    /// has none.
    pub fn rules(&self) -> Result<Option<DelegationRules>, RegistryError> {
        self.read(path::RULES)?
            .map(|bytes| {
                DelegationRules::parse(&bytes)
                    .map_err(|error| RegistryError::invalid(path::RULES, error))
            })
            .transpose()
    }
}
