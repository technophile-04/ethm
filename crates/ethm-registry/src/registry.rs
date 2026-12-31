//! Reading a published registry, one checked file at a time.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, U256};
use ethm_core::{BlockInput, HintSet, KeyHint, Recipe, Recipes, Unplaced};
use ethm_eip8317::{Layout, LayoutEnvelope, LayoutId, Status};
use ethm_providers::in_parallel;
use ethm_state::DelegationRules;
#[cfg(feature = "ops")]
use ethm_state::RecordedBlock;
use serde_json::Value;

#[cfg(feature = "ops")]
use crate::seal::read_block;
use crate::{
    snapshot::{Snapshot, lines},
    tree::{HttpTree, LocalTree, RegistryError, RegistrySource, checked, path},
};

/// How long a snapshot is used before a newer one is looked for.
const FRESH: Duration = Duration::from_secs(60);
/// How long a registry that gave no answer is not asked again. A reader does
/// not wait for it with every question.
const SILENT: Duration = Duration::from_secs(10);
/// Choices and lists in memory.
const REMEMBERED: usize = 20_000;
/// Blocks whose places are in memory.
const BLOCKS: usize = 64;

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
/// explained more live writes, then one that nothing was shown against, then
/// the smaller id. One whose names have no grade, as those of source that
/// matches only in part, is chosen after all that have one: it still says
/// where things are. An entry that was shown wrong is not dropped here: its
/// envelope says so, and no name of it is printed.
pub fn select<'a>(candidates: impl IntoIterator<Item = &'a Candidate>) -> Option<&'a Candidate> {
    candidates
        .into_iter()
        .filter(|one| one.envelope.status() != Status::Superseded)
        .max_by_key(|one| {
            let sound = one.envelope.status() == Status::Active;
            let id = one.layout.id();
            (one.envelope.standing(&one.layout), sound, Reverse(id))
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

/// Written slots with no place, and who wrote them.
type Open = Vec<(Address, U256)>;

type Answer = Result<Arc<Pinned>, RegistryError>;

/// A registry that is read, and never written.
///
/// Hashes prove that every file is of one snapshot, and not that the snapshot
/// is an honest one. So what a snapshot *claims*, the grades of names and the
/// delegation rules, is only taken from one the reader has reason to believe:
/// one in a directory of their own, or one whose root they gave.
pub struct Registry {
    source: Arc<dyn RegistrySource>,
    /// The one snapshot to read, when the reader gave it.
    root: Option<B256>,
    held: Mutex<Option<(Instant, Answer)>>,
}

impl Registry {
    /// The registry in a directory or below an `http(s)://` URL. What comes
    /// over the network is kept in `cache`. With a `root`, the snapshot with
    /// that hash is read and never another. Nothing is read yet.
    pub fn open(at: &str, root: Option<B256>, cache: &Path) -> Result<Self, RegistryError> {
        let source: Arc<dyn RegistrySource> =
            if at.starts_with("http://") || at.starts_with("https://") {
                Arc::new(HttpTree::new(at, cache)?)
            } else {
                Arc::new(LocalTree::new(at))
            };
        Ok(Self::new(source, root))
    }

    /// The registry whose files `source` gives.
    pub fn new(source: Arc<dyn RegistrySource>, root: Option<B256>) -> Self {
        Self {
            source,
            root,
            held: Mutex::default(),
        }
    }

    /// The directory, or the scheme and host.
    pub fn name(&self) -> String {
        self.source.name()
    }

    /// Whether the claims of a snapshot are taken: see [`Registry`].
    pub fn is_vouched(&self) -> bool {
        self.root.is_some() || self.source.is_own()
    }

    /// The snapshot to answer one question from: the one the reader gave, or
    /// the newest. While the newest cannot be read whole, the last one that
    /// was is used.
    pub fn pinned(&self) -> Result<Arc<Pinned>, RegistryError> {
        let held = lock(&self.held).clone();
        if let Some((at, answer)) = &held {
            let last = match answer {
                // It never changes.
                Ok(_) if self.root.is_some() => Duration::MAX,
                Ok(_) => FRESH,
                Err(_) => SILENT,
            };
            if at.elapsed() < last {
                return answer.clone();
            }
        }
        let before = held.and_then(|(_, answer)| answer.ok());
        let answer = match (self.next(before.as_ref()), before) {
            (Err(error), Some(pinned)) if error.is_missing() => Ok(pinned),
            (answer, _) => answer,
        };
        *lock(&self.held) = Some((Instant::now(), answer.clone()));
        answer
    }

    /// The snapshot to read from now on, given the one before.
    fn next(&self, before: Option<&Arc<Pinned>>) -> Answer {
        let snapshot = match self.root {
            Some(root) => {
                let file = path::published(root);
                Snapshot::of(&file, root, self.snapshot_file(&file, root)?)?
            }
            None => {
                let pointer = self
                    .source
                    .latest()?
                    .ok_or_else(|| RegistryError::NoSnapshot(self.name()))?;
                let id = Snapshot::pointer(&pointer)?;
                if let Some(pinned) = before.filter(|pinned| pinned.snapshot.id() == id) {
                    return Ok(pinned.clone());
                }
                let file = path::snapshot(id.number);
                Snapshot::read(id, self.snapshot_file(&file, id.id)?)?
            }
        };
        let mut pinned = Pinned {
            source: self.source.clone(),
            snapshot,
            vouched: self.is_vouched(),
            rules: DelegationRules::default(),
            recipes: Mutex::default(),
            places: Mutex::default(),
            lists: Mutex::default(),
            known: Mutex::default(),
        };
        if pinned.vouched
            && let Some(bytes) = pinned.read(path::RULES)?
        {
            pinned.rules = DelegationRules::parse(&bytes)
                .map_err(|error| RegistryError::invalid(path::RULES, error))?;
        }
        Ok(Arc::new(pinned))
    }

    /// A mirror that was copied while it was read can name a snapshot it
    /// does not have yet. That is no answer, and not a wrong one.
    fn snapshot_file(&self, file: &str, hash: B256) -> Result<Vec<u8>, RegistryError> {
        self.source
            .fetch(file, hash)?
            .ok_or_else(|| RegistryError::Unreachable {
                at: self.name(),
                problem: format!("{file} is not there"),
            })
    }
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The places a snapshot knows for writes a block leaves without one. No slot
/// is in both.
pub(crate) struct Supplied {
    /// Those a recipe computes.
    pub(crate) computed: HintSet,
    /// Those a Key Hint has.
    pub(crate) kept: HintSet,
}

/// A registry as one snapshot has it. Every file it gives hashes to what the
/// snapshot says, whoever served it.
pub struct Pinned {
    source: Arc<dyn RegistrySource>,
    snapshot: Snapshot,
    /// Whether what it claims is taken: see [`Registry`].
    vouched: bool,
    rules: DelegationRules,
    recipes: Mutex<Option<Arc<Recipes>>>,
    /// What was found for the open slots of a block. A reader asks for the
    /// same few blocks again and again.
    places: Mutex<HashMap<(B256, Open), HintSet>>,
    lists: Mutex<HashMap<B256, Vec<u8>>>,
    /// The layouts of each code that was asked about.
    known: Mutex<HashMap<B256, Arc<Vec<Candidate>>>>,
}

impl Pinned {
    /// The snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Whether the reader has reason to believe what it claims.
    pub fn is_vouched(&self) -> bool {
        self.vouched
    }

    fn fetch(&self, file: &str, hash: B256) -> Result<Vec<u8>, RegistryError> {
        let bytes = self
            .source
            .fetch(file, hash)?
            .ok_or_else(|| RegistryError::invalid(file, "it is not there"))?;
        checked(file, bytes, hash)
    }

    /// The list of files with this hash.
    fn list(&self, hash: B256) -> Result<Vec<u8>, RegistryError> {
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
    }

    /// A file of the snapshot. `None` when it has no such file, whatever the
    /// source has.
    fn read(&self, file: &str) -> Result<Option<Vec<u8>>, RegistryError> {
        match self.snapshot.hash_of(file, |hash| self.list(hash))? {
            Some(hash) => self.fetch(file, hash).map(Some),
            None => Ok(None),
        }
    }

    /// Every layout there is for the code with this hash. When nobody vouches
    /// for the snapshot, none has evidence, so no name of it has a grade.
    pub fn candidates(&self, code_hash: B256) -> Result<Arc<Vec<Candidate>>, RegistryError> {
        if let Some(known) = lock(&self.known).get(&code_hash) {
            return Ok(known.clone());
        }
        let file = path::envelopes(code_hash);
        let mut found = match self.read(&file)? {
            Some(bytes) => {
                envelopes_of(code_hash, &file, &bytes, |id| self.read(&path::layout(id)))?
            }
            None => Vec::new(),
        };
        if !self.vouched {
            for one in &mut found {
                one.envelope = one.envelope.without_evidence();
            }
        }
        let found = Arc::new(found);
        let mut memory = lock(&self.known);
        if memory.len() >= REMEMBERED {
            memory.clear();
        }
        memory.insert(code_hash, found.clone());
        Ok(found)
    }

    /// The layout to read the storage of this code with: [`select`] among
    /// the [`candidates`](Self::candidates) that are for `holder`, the
    /// account that has the code. A layout can be bound to some deployments
    /// of it and not to the others.
    pub fn layout(
        &self,
        chain_id: u64,
        holder: Address,
        code_hash: B256,
    ) -> Result<Option<Candidate>, RegistryError> {
        let all = self.candidates(code_hash)?;
        // Who deployed the account is not known here, so a layout that is
        // bound by its factory alone is for nobody.
        let applies =
            |one: &&Candidate| one.layout.applies(chain_id, holder, Some(code_hash), None);
        Ok(select(all.iter().filter(applies)).cloned())
    }

    /// A block of the archive with what it changed, as the snapshot has it.
    #[cfg(feature = "ops")]
    pub fn block(
        &self,
        chain_id: u64,
        number: u64,
        hash: B256,
    ) -> Result<Option<(RecordedBlock, BlockInput)>, RegistryError> {
        let file = path::block(chain_id, number, hash);
        let bytes = self.read(&file)?;
        bytes.map(|bytes| read_block(&file, &bytes)).transpose()
    }

    /// The recipes of the snapshot. Nobody has to vouch for one: what it
    /// finds is checked by its own hash.
    fn recipes(&self) -> Result<Arc<Recipes>, RegistryError> {
        if let Some(known) = &*lock(&self.recipes) {
            return Ok(known.clone());
        }
        let invalid =
            |problem: &dyn ToString| RegistryError::invalid(path::RECIPES, problem.to_string());
        let mut files = Vec::new();
        if let Some(tree) = self.snapshot.tree(path::RECIPES) {
            for (_, list) in lines(tree.root, &self.list(tree.root)?)? {
                let part = self.list(list)?;
                let part = lines(list, &part)?;
                files.extend(part.iter().map(|(file, hash)| ((*file).to_owned(), *hash)));
                // Before any is fetched, for the list is as long as whoever
                // made it wants.
                if files.len() > Recipes::MOST {
                    return Err(invalid(&"there are too many"));
                }
            }
        }
        let read = in_parallel(&files, |(file, hash)| {
            Recipe::parse(&self.fetch(file, *hash)?)
                .map_err(|error| RegistryError::invalid(file, error))
        });
        let all = read.into_iter().collect::<Result<_, _>>()?;
        let recipes = Arc::new(Recipes::new(all).map_err(|error| invalid(&error))?);
        *lock(&self.recipes) = Some(recipes.clone());
        Ok(recipes)
    }

    /// The places the snapshot knows for the writes a block leaves without
    /// one: those a recipe computes, then those a Key Hint has.
    pub fn supplied(&self, open: &Unplaced<'_>) -> Result<HintSet, RegistryError> {
        if open.slots().is_empty() {
            return Ok(HintSet::default());
        }
        let hash = open.input().hash();
        // One that never ran has no hash to be known by.
        let key = (!hash.is_zero()).then(|| (hash, open.slots().to_vec()));
        if let Some(key) = &key
            && let Some(known) = lock(&self.places).get(key)
        {
            return Ok(known.clone());
        }
        let Supplied { computed, kept } = self.supplied_by(open)?;
        let supplied = computed.with(kept);
        if let Some(key) = key {
            let mut places = lock(&self.places);
            if places.len() >= BLOCKS {
                places.clear();
            }
            places.insert(key, supplied.clone());
        }
        Ok(supplied)
    }

    /// [`supplied`](Self::supplied) by where each place is from. A Key Hint is
    /// only looked for where no recipe computes a place.
    pub(crate) fn supplied_by(&self, open: &Unplaced<'_>) -> Result<Supplied, RegistryError> {
        let computed = open.recipe_hints(&*self.recipes()?);
        let slots = open.slots().iter().map(|(_, slot)| *slot);
        let slots = slots
            .filter(|slot| computed.path(*slot).is_none())
            .collect();
        let kept = self.kept(open.input(), &slots)?;
        Ok(Supplied { computed, kept })
    }

    /// The Key Hints for `slots`: those a run of the block gave, those that
    /// came with it, and those any other block showed. Each is checked by its
    /// own hash when it is read.
    fn kept(&self, block: &BlockInput, slots: &BTreeSet<U256>) -> Result<HintSet, RegistryError> {
        if slots.is_empty() {
            return Ok(HintSet::default());
        }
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
        let (chain_id, hash) = (block.chain_id(), block.hash());
        take(path::hints(chain_id, hash))?;
        take(path::traced(chain_id, hash))?;
        Ok(HintSet::new(found.into_values().collect()))
    }

    /// The rules for proxies no standard slot tells: the snapshot's, or those
    /// of this build when it has none or nobody vouches for it.
    pub fn rules(&self) -> &DelegationRules {
        &self.rules
    }
}

#[cfg(all(test, feature = "ops"))]
mod tests {
    use std::fs;

    use super::*;
    use crate::seal::seal;

    /// A mirror is copied file by file, so the pointer to a new snapshot can
    /// be there before the snapshot is.
    #[test]
    fn the_last_good_snapshot_is_kept_while_the_next_is_not_there() {
        let dir = std::env::temp_dir().join(format!("ethm-pinned-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let tree = LocalTree::new(&dir);
        let first = seal(&tree).unwrap();
        let registry = Registry::new(Arc::new(tree.clone()), None);
        // As if the snapshot was read a while ago.
        let again = || {
            if let Some((at, _)) = &mut *lock(&registry.held) {
                *at = at.checked_sub(FRESH).unwrap();
            }
            registry.pinned().map(|pinned| pinned.snapshot().id())
        };
        assert_eq!(again(), Ok(first.id()));

        let rules = dir.join(path::RULES);
        fs::write(&rules, br#"{"delegation":1,"rules":[]}"#).unwrap();
        let second = seal(&tree).unwrap();
        let file = dir.join(path::snapshot(2));
        let bytes = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(again(), Ok(first.id()));
        assert_eq!(again(), Ok(first.id()));
        fs::write(&file, &bytes).unwrap();
        assert_eq!(again(), Ok(second.id()));

        // One that is there and wrong is not passed over.
        fs::write(dir.join(path::LATEST), br#"{"number":1,"id":"0x"}"#).unwrap();
        assert!(!again().unwrap_err().is_missing());
        fs::remove_dir_all(&dir).unwrap();
    }
}
