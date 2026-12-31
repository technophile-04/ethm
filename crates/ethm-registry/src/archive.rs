//! Keeping every block's Change List.
//!
//! Nodes drop a Change List about a day and a half after its block, and then
//! nobody can serve it again. The archive keeps the raw answers a block was
//! checked with, and the Key Hints the block gives, before that. A block it
//! misses is asked for again on every round, the oldest first, for that one
//! goes first.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_core::{BlockInput, Header, HintSet, KeyHint, LayoutSet, Prestate, prepare, verify};
use ethm_state::{
    BackendError, BlockId, Capabilities, Network, RecordedBlock, ServedBlock, StateBackend,
    StateError, TrustError, TrustedHead, in_parallel,
};

use crate::tree::{LocalTree, RegistryError, path};

/// How far below the head a block is kept though it is not final. The chain
/// may not finalize for longer than nodes keep a Change List.
const DEEP: u64 = 256;
/// Blocks fetched at a time.
const AT_ONCE: usize = 8;
/// Headers fetched at a time.
const HEADERS: usize = 32;

/// Why a round stopped.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    /// A block is not what it has to be, or no node answers.
    #[error(transparent)]
    State(#[from] StateError),
    /// The archive cannot be read or written.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

impl ArchiveError {
    /// Whether nothing answered, so that another round may go better.
    pub fn is_missing(&self) -> bool {
        match self {
            Self::State(error) => error.is_missing(),
            Self::Registry(error) => error.is_missing(),
        }
    }
}

impl From<BackendError> for ArchiveError {
    fn from(error: BackendError) -> Self {
        Self::State(error.into())
    }
}

/// A block a round kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// Its number.
    pub number: u64,
    /// Its hash.
    pub hash: B256,
    /// The backend that served it.
    pub from: String,
    /// The Key Hints it gave.
    pub hints: usize,
    /// Whether its header commits to its Change List.
    pub committed: bool,
}

/// The hashes a tree has a block for, by number. There is more than one after
/// a reorg that went deeper than what is waited for.
type Have = BTreeMap<u64, Vec<B256>>;

/// What a round did, and what is still to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Round {
    /// The number of the head.
    pub head: u64,
    /// The first and the last block the archive should have now. `None` when
    /// every block that was asked for can still be undone.
    pub range: Option<(u64, u64)>,
    /// Whether a light client vouches for the headers.
    pub trusted: bool,
    /// The blocks that were kept.
    pub kept: Vec<Kept>,
    /// Those no backend served, and what each of them said.
    pub missing: Vec<(u64, String)>,
    /// What a backend did wrong while another one did not.
    pub notes: Vec<String>,
}

/// The archive of one network, and where it is filled from.
pub struct Archive<'a> {
    /// Where it is kept.
    pub tree: &'a LocalTree,
    /// The network.
    pub network: Network,
    /// The nodes to ask, in that order. The next one is asked when one does
    /// not have a block or serves a wrong one.
    pub backends: Vec<Arc<dyn StateBackend>>,
    /// Who vouches for the headers.
    pub trust: Arc<dyn TrustedHead>,
}

impl Archive<'_> {
    /// Fills the archive from block `from` up to the last block that will not
    /// be undone, or `to` when that is before it. Without `from`, it starts
    /// at the first block it has.
    ///
    /// A block after the fork whose header commits to no Change List stops
    /// it: no node can be believed on one.
    pub fn round(&self, from: Option<u64>, to: Option<u64>) -> Result<Round, ArchiveError> {
        let (latest, finalized, trusted) = self.heads()?;
        let have = blocks_in(self.tree, self.network)?;
        let settled = finalized.number().max(latest.number().saturating_sub(DEEP));
        let last = to.map_or(settled, |to| to.min(settled));
        let first = from.or_else(|| have.keys().next().copied()).unwrap_or(last);
        let mut round = Round {
            head: latest.number(),
            range: (first <= last).then_some((first, last)),
            trusted,
            ..Round::default()
        };
        if round.range.is_none() {
            return Ok(round);
        }

        // From the top down, for a header says which block is below it.
        let tip = if last <= finalized.number() {
            &finalized
        } else {
            &latest
        };
        let mut wanted: BTreeMap<u64, B256> = BTreeMap::new();
        let mut above = last + 1;
        while above > first {
            let Some(hole) = (first..above).rev().find(|n| !have.contains_key(n)) else {
                break;
            };
            let below_known = have.get(&(hole + 1)).filter(|_| hole < last);
            let start = match below_known {
                Some(known) => self.header_of(self.one_of(hole + 1, known)?)?.parent_hash(),
                None if tip.number() == hole => tip.hash(),
                None => self.down_to(tip, hole)?,
            };
            above = self.walk(hole, start, first, &have, &mut wanted)?;
        }

        let wanted: Vec<(u64, B256)> = wanted.into_iter().collect();
        for some in wanted.chunks(AT_ONCE) {
            let fetched = in_parallel(some, |(number, hash)| self.fetch(*number, *hash, !trusted));
            let (mut hints, mut files) = (Vec::new(), Vec::new());
            for ((number, hash), fetched) in some.iter().zip(fetched) {
                let (found, notes) = fetched?;
                let Some(found) = found else {
                    round.missing.push((*number, notes.join("; ")));
                    continue;
                };
                round.notes.extend(notes);
                let set = found.hints.encode();
                let file = path::hints(self.network.chain_id(), *hash);
                self.tree.write(&file, &set)?;
                round.kept.push(Kept {
                    number: *number,
                    hash: *hash,
                    from: found.from,
                    hints: found.hints.hints().len(),
                    committed: found.committed,
                });
                hints.extend_from_slice(found.hints.hints());
                let file = path::block(self.network.chain_id(), *number, *hash);
                files.push((file, found.file));
            }
            self.keep_by_slot(hints)?;
            // The blocks are last, so one that is there has its hints too.
            for (file, bytes) in files {
                self.tree.write(&file, &bytes)?;
            }
        }
        Ok(round)
    }

    /// The first backend that has an answer.
    fn ask<T>(
        &self,
        question: impl Fn(&dyn StateBackend) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let mut last = BackendError::NotFound("no node was given".into());
        for backend in &self.backends {
            match question(&**backend) {
                Ok(answer) => return Ok(answer),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    fn header_of(&self, hash: B256) -> Result<Header, ArchiveError> {
        let rlp = self.ask(|node| node.header(BlockId::Hash(hash)))?;
        self.checked(&rlp, hash)
    }

    /// A header with this hash, which has its commitment when it needs one.
    fn checked(&self, rlp: &[u8], hash: B256) -> Result<Header, ArchiveError> {
        let header = verify::header(rlp, hash).map_err(StateError::from)?;
        if self.network.misses_commitment(&header) {
            return Err(ArchiveError::State(StateError::NoCommitment {
                number: header.number(),
                network: self.network,
            }));
        }
        Ok(header)
    }

    /// The newest block, the newest final one, and whether they are vouched
    /// for.
    fn heads(&self) -> Result<(Header, Header, bool), ArchiveError> {
        let anchor = self.trust.anchor().map_err(|error| match error {
            TrustError::Backend(error) => StateError::Backend(error),
            refused => StateError::Trust(refused),
        })?;
        let Some(anchor) = anchor else {
            let served = |id| -> Result<Header, ArchiveError> {
                let rlp = self.ask(|node| node.header(id))?;
                self.checked(&rlp, keccak256(&rlp))
            };
            return Ok((served(BlockId::Latest)?, served(BlockId::Finalized)?, false));
        };
        let finalized = self.header_of(anchor.finalized)?;
        // A node can be some seconds behind the light client.
        let latest = match self.header_of(anchor.latest) {
            Err(error) if error.is_missing() => finalized.clone(),
            latest => latest?,
        };
        Ok((latest, finalized, true))
    }

    /// Which of the blocks kept for a number is on the chain.
    fn one_of(&self, number: u64, known: &[B256]) -> Result<B256, ArchiveError> {
        if let [one] = known {
            return Ok(*one);
        }
        let rlp = self.ask(|node| node.header(BlockId::Number(number)))?;
        Ok(keccak256(&rlp))
    }

    /// The hash of the block at `number` below `tip`.
    fn down_to(&self, tip: &Header, number: u64) -> Result<B256, ArchiveError> {
        let mut found = BTreeMap::new();
        let below = tip.number() - 1;
        self.walk(
            below,
            tip.parent_hash(),
            number,
            &BTreeMap::new(),
            &mut found,
        )?;
        Ok(found[&number])
    }

    /// Follows the parents from block `at` with this hash down to `first`, or
    /// to a block that is there already, and notes each hash. Gives the
    /// lowest number it got to.
    fn walk(
        &self,
        at: u64,
        hash: B256,
        first: u64,
        have: &Have,
        wanted: &mut BTreeMap<u64, B256>,
    ) -> Result<u64, ArchiveError> {
        let (mut at, mut hash) = (at, hash);
        loop {
            // By number they can all be asked for at once. Which one is on
            // the chain is then decided by the hashes alone.
            let low = first.max(at.saturating_sub(HEADERS as u64 - 1));
            let numbers: Vec<u64> = (low..=at).rev().collect();
            let served = in_parallel(&numbers, |number| {
                self.ask(|node| node.header(BlockId::Number(*number)))
            });
            for (number, rlp) in numbers.into_iter().zip(served) {
                let header = match rlp {
                    Ok(rlp) if keccak256(&rlp) == hash => self.checked(&rlp, hash)?,
                    _ => self.header_of(hash)?,
                };
                if header.number() != number {
                    return Err(ArchiveError::State(StateError::Other {
                        asked: format!("block {number}"),
                        served: format!("block {}", header.number()),
                    }));
                }
                wanted.insert(number, hash);
                hash = header.parent_hash();
                let known = have.get(&number.saturating_sub(1));
                if number == first || known.is_some_and(|all| all.contains(&hash)) {
                    return Ok(number);
                }
            }
            at = low - 1;
        }
    }

    /// One block from the first backend that serves it whole and right, and
    /// what the ones before said.
    fn fetch(
        &self,
        number: u64,
        hash: B256,
        from_rpc: bool,
    ) -> Result<(Option<Fetched>, Vec<String>), ArchiveError> {
        let mut notes = Vec::new();
        for backend in &self.backends {
            let from = backend.capabilities().name;
            let served = match backend.block(hash) {
                Ok(served) => served,
                Err(error) => {
                    notes.push(format!("block {number} from {from}: {error}"));
                    continue;
                }
            };
            let block = RecordedBlock {
                network: self.network,
                hash,
                from_rpc,
                served,
            };
            match block.check() {
                Ok((input, _)) => {
                    let found = Fetched {
                        file: block.to_json(),
                        hints: hints_of(&input),
                        committed: verify::header(&block.served.header_rlp, hash)
                            .is_ok_and(|header| header.change_list_hash().is_some()),
                        from,
                    };
                    return Ok((Some(found), notes));
                }
                Err(error @ StateError::NoCommitment { .. }) => return Err(error.into()),
                Err(error) => notes.push(format!("block {number} from {from}: {error}")),
            }
        }
        Ok((None, notes))
    }

    /// Adds hints to those by slot. The first one for a slot stays: both hash
    /// to it.
    fn keep_by_slot(&self, hints: Vec<KeyHint>) -> Result<(), RegistryError> {
        let mut files: BTreeMap<String, BTreeMap<U256, KeyHint>> = BTreeMap::new();
        for hint in hints {
            let of = files.entry(path::hint(hint.slot())).or_default();
            of.entry(hint.slot()).or_insert(hint);
        }
        for (file, mut new) in files {
            let known = self.tree.read(&file)?.unwrap_or_default();
            if !known.is_empty() {
                let known = HintSet::decode(&known)
                    .map_err(|error| RegistryError::invalid(&file, error))?;
                let count = known.hints().len();
                for hint in known.hints() {
                    new.insert(hint.slot(), hint.clone());
                }
                if new.len() == count {
                    continue;
                }
            }
            let all = HintSet::new(new.into_values().collect());
            self.tree.write(&file, &all.encode())?;
        }
        Ok(())
    }
}

struct Fetched {
    file: Vec<u8>,
    hints: HintSet,
    committed: bool,
    from: String,
}

/// Every place a block proves by itself: its keys are in its own data.
fn hints_of(input: &BlockInput) -> HintSet {
    let (layouts, hints) = (LayoutSet::empty(), HintSet::default());
    let stream = prepare(input, &layouts, &hints).decode(&Prestate::empty());
    let mut found: BTreeMap<U256, KeyHint> = BTreeMap::new();
    for storage in stream.facts.iter().filter_map(|fact| fact.storage()) {
        if let Some(path) = &storage.path
            && let Ok(hint) = KeyHint::new(storage.slot, path.clone())
        {
            found.entry(storage.slot).or_insert(hint);
        }
    }
    HintSet::new(found.into_values().collect())
}

/// The blocks a tree has, by number, with nothing read from them.
fn blocks_in(tree: &LocalTree, network: Network) -> Result<Have, RegistryError> {
    let mut found = Have::new();
    for file in tree.list(&path::blocks(network.chain_id()))? {
        let name = file.rsplit('/').next().unwrap_or_default();
        let (number, hash) = name
            .strip_suffix(".json")
            .and_then(|name| name.split_once('-'))
            .and_then(|(number, hash)| Some((number.parse().ok()?, hash.parse().ok()?)))
            .ok_or_else(|| RegistryError::invalid(&file, "its name is not a number and a hash"))?;
        found.entry(number).or_default().push(hash);
    }
    Ok(found)
}

/// How two archives of one network differ.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compared {
    /// The first and the last block that was looked at. `None` when the two
    /// have no range in common.
    pub range: Option<(u64, u64)>,
    /// The blocks that are the same in both.
    pub same: u64,
    /// Each difference, by block number.
    pub differences: Vec<(u64, String)>,
}

/// Holds two archives against each other, block by block: which blocks each
/// has, whether each file is what its header commits to, the Change Lists and
/// the hints. Without `from` and `to` it looks at the range both reach over.
pub fn compare(
    one: &LocalTree,
    other: &LocalTree,
    network: Network,
    from: Option<u64>,
    to: Option<u64>,
) -> Result<Compared, RegistryError> {
    let trees = [one, other];
    let have = [blocks_in(one, network)?, blocks_in(other, network)?];
    let ends = |pick: fn(&Have) -> Option<u64>| Some((pick(&have[0])?, pick(&have[1])?));
    let first = ends(|all| all.keys().next().copied()).map(|(one, other)| one.max(other));
    let last = ends(|all| all.keys().next_back().copied()).map(|(one, other)| one.min(other));
    let mut compared = Compared::default();
    let (Some(first), Some(last)) = (from.or(first), to.or(last)) else {
        return Ok(compared);
    };
    if first > last {
        return Ok(compared);
    }
    compared.range = Some((first, last));
    let numbers: Vec<u64> = (first..=last).collect();
    let found = in_parallel(&numbers, |number| -> Result<Vec<String>, RegistryError> {
        let hashes = [0, 1].map(|side: usize| -> BTreeSet<B256> {
            let of = have[side].get(number).into_iter().flatten();
            of.copied().collect()
        });
        let mut found = Vec::new();
        for (side, word) in [(0, "second"), (1, "first")] {
            for hash in hashes[side].difference(&hashes[1 - side]) {
                found.push(format!("the {word} archive does not have block {hash}"));
            }
        }
        if hashes.iter().all(BTreeSet::is_empty) {
            found.push("neither archive has it".into());
        }
        for hash in hashes[0].intersection(&hashes[1]) {
            let mut lists = Vec::new();
            for (tree, word) in trees.iter().zip(["first", "second"]) {
                let file = path::block(network.chain_id(), *number, *hash);
                let checked = RecordedBlock::read(&tree.read(&file)?.unwrap_or_default())
                    .map_err(|error| error.to_string())
                    .and_then(|block| block.check().map_err(|error| error.to_string()));
                match checked {
                    Ok((input, _)) => lists.push(input.change_list().hash()),
                    Err(error) => found.push(format!("the {word} archive's file: {error}")),
                }
            }
            if let [one, other] = lists[..]
                && one != other
            {
                found.push(format!("the change lists differ: {one} and {other}"));
            }
            let file = path::hints(network.chain_id(), *hash);
            if trees[0].read(&file)? != trees[1].read(&file)? {
                found.push("the hints differ".into());
            }
        }
        Ok(found)
    });
    for (number, found) in numbers.into_iter().zip(found) {
        let found = found?;
        compared.same += u64::from(found.is_empty());
        compared
            .differences
            .extend(found.into_iter().map(|what| (number, what)));
    }
    Ok(compared)
}

/// A node, with the blocks of an archive in front of it. It serves the state
/// of a block whose Change List it dropped long ago.
pub struct Archived {
    tree: LocalTree,
    network: Network,
    node: Arc<dyn StateBackend>,
}

impl Archived {
    /// `node`, for everything but the blocks `tree` has.
    pub fn new(tree: LocalTree, network: Network, node: Arc<dyn StateBackend>) -> Self {
        Self {
            tree,
            network,
            node,
        }
    }

    fn kept(&self, hash: B256) -> Option<ServedBlock> {
        let rlp = self.node.header(BlockId::Hash(hash)).ok()?;
        let number = verify::header(&rlp, hash).ok()?.number();
        let file = path::block(self.network.chain_id(), number, hash);
        let bytes = self.tree.read(&file).ok()??;
        Some(RecordedBlock::read(&bytes).ok()?.served)
    }
}

impl StateBackend for Archived {
    fn capabilities(&self) -> Capabilities {
        self.node.capabilities()
    }

    fn head(&self) -> Result<B256, BackendError> {
        self.node.head()
    }

    fn header(&self, id: BlockId) -> Result<Bytes, BackendError> {
        self.node.header(id)
    }

    fn block(&self, hash: B256) -> Result<ServedBlock, BackendError> {
        match self.kept(hash) {
            Some(block) => Ok(block),
            None => self.node.block(hash),
        }
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Result<Vec<u8>, BackendError> {
        self.node.proof(account, slots, at)
    }

    fn code(&self, code_hash: B256, holder: Address, at: B256) -> Result<Bytes, BackendError> {
        self.node.code(code_hash, holder, at)
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Result<Bytes, BackendError> {
        self.node.call(to, data, at)
    }

    fn block_of(&self, transaction: B256) -> Result<Option<B256>, BackendError> {
        self.node.block_of(transaction)
    }

    fn subscribe(&self, after: B256, wait: Duration) -> Result<B256, BackendError> {
        self.node.subscribe(after, wait)
    }
}
