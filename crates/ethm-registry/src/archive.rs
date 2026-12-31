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

use alloy_primitives::{Address, B256, Bytes, U256};
use ethm_core::{BlockInput, Header, HintSet, KeyHint, LayoutSet, Prestate, prepare, verify};
use ethm_state::{
    BackendError, BlockId, Capabilities, HeaderFrom, Network, RecordedBlock, ServedBlock, Sourcify,
    State, StateBackend, StateError, Store, TrustedHead, Want, in_parallel,
};
use serde::{Deserialize, Serialize};

use crate::{
    registry::Pinned,
    seal::read_block,
    tree::{LocalTree, RegistryError, path},
};

/// How far below the head a block is kept though it is not final. The chain
/// may not finalize for longer than nodes keep a Change List.
const DEEP: u64 = 256;
/// Blocks fetched at a time.
const AT_ONCE: usize = 8;
/// Headers fetched at a time.
const HEADERS: u64 = 32;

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

/// The hash the chain has for each number of a stretch.
type Chain = BTreeMap<u64, B256>;

/// The first and the last number of a stretch.
type Stretch = (u64, u64);

/// How far a round is. A long one takes many minutes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Going {
    /// The headers are followed down to the first block, and this is where
    /// they are.
    Headers {
        /// The number of the lowest header so far.
        at: u64,
        /// The number of the last one to follow.
        first: u64,
    },
    /// The blocks are fetched, from the first up.
    Blocks {
        /// Those that were asked for so far.
        done: usize,
        /// All that were not there.
        of: usize,
        /// Those of `done` that no node served.
        missing: usize,
    },
}

/// What a round did, and what is still to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Round {
    /// The number of the head.
    pub head: u64,
    /// The last block that will not be undone: it is final, or far enough
    /// below the head.
    pub settled: u64,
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
    tree: &'a LocalTree,
    network: Network,
    /// The nodes to ask for blocks, in that order. The next one is asked when
    /// one does not have a block or serves a wrong one.
    backends: Vec<Arc<dyn StateBackend>>,
    /// The headers of the network: which of them are on the chain, and which
    /// are refused, is decided here as for every other reader.
    state: State,
    /// Who is told how far a round is.
    told: Box<dyn Fn(Going) + Sync + 'a>,
}

/// What the archive of a chain knows of itself, kept beside it.
///
/// A file name says that a block is there and not that it is on the chain. So
/// this has the stretch whose blocks were followed from parent to parent, and
/// only what is above or below it is followed again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    /// The earliest block anyone asked for.
    from: u64,
    /// The first and the last block of the stretch.
    followed: Option<Stretch>,
    /// The hash on the chain for each number where the names of the files do
    /// not tell it: there is none, or more than one, or the one is off it.
    told: Chain,
}

impl Progress {
    /// The hash on the chain at a number of the stretch.
    fn at(&self, number: u64, have: &Have) -> Option<B256> {
        let told = self.told.get(&number).copied();
        told.or_else(|| match have.get(&number).map(Vec::as_slice) {
            Some([one]) => Some(*one),
            _ => None,
        })
    }

    /// The part of the stretch, from its end down, where nothing went away
    /// since it was followed.
    fn whole(&self, have: &Have) -> Option<Stretch> {
        let (first, last) = self.followed?;
        let known = (first..=last)
            .rev()
            .take_while(|number| self.at(*number, have).is_some())
            .last()?;
        Some((known, last))
    }
}

/// The nodes of an archive as one: the first that has an answer gives it.
struct Nodes(Vec<Arc<dyn StateBackend>>);

impl Nodes {
    fn ask<T>(
        &self,
        question: impl Fn(&dyn StateBackend) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        let mut last = BackendError::NotFound("no node was given".into());
        for node in &self.0 {
            match question(&**node) {
                Ok(answer) => return Ok(answer),
                Err(error) => last = error,
            }
        }
        Err(last)
    }
}

impl StateBackend for Nodes {
    fn capabilities(&self) -> Capabilities {
        let all: Vec<Capabilities> = self.0.iter().map(|node| node.capabilities()).collect();
        Capabilities {
            live: all.iter().any(|node| node.live),
            name: all
                .into_iter()
                .map(|node| node.name)
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    fn head(&self) -> Result<B256, BackendError> {
        self.ask(|node| node.head())
    }

    fn header(&self, id: BlockId) -> Result<Bytes, BackendError> {
        self.ask(|node| node.header(id))
    }

    fn block(&self, hash: B256) -> Result<ServedBlock, BackendError> {
        self.ask(|node| node.block(hash))
    }

    fn change_list(&self, hash: B256) -> Result<Vec<u8>, BackendError> {
        self.ask(|node| node.change_list(hash))
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Result<Vec<u8>, BackendError> {
        self.ask(|node| node.proof(account, slots, at))
    }

    fn code(&self, code_hash: B256, holder: Address, at: B256) -> Result<Bytes, BackendError> {
        self.ask(|node| node.code(code_hash, holder, at))
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Result<Bytes, BackendError> {
        self.ask(|node| node.call(to, data, at))
    }

    fn block_of(&self, transaction: B256) -> Result<Option<B256>, BackendError> {
        self.ask(|node| node.block_of(transaction))
    }

    fn subscribe(&self, after: B256, wait: Duration) -> Result<B256, BackendError> {
        self.ask(|node| node.subscribe(after, wait))
    }

    fn patience(&self) -> Option<Duration> {
        self.0.iter().filter_map(|node| node.patience()).max()
    }

    fn fetch_batch(
        &self,
        wants: &[Want],
        patience: Option<Duration>,
    ) -> Vec<Result<Bytes, BackendError>> {
        let none = BackendError::NotFound("no node was given".into());
        let mut answers = vec![Err(none); wants.len()];
        for node in &self.0 {
            let missing = |place: &usize| answers[*place].is_err();
            let places: Vec<usize> = (0..wants.len()).filter(missing).collect();
            let left: Vec<Want> = places.iter().map(|place| wants[*place].clone()).collect();
            for (place, answer) in places.into_iter().zip(node.fetch_batch(&left, patience)) {
                answers[place] = answer;
            }
        }
        answers
    }
}

impl<'a> Archive<'a> {
    /// The archive in `tree`, filled from `backends`. `trust` vouches for the
    /// headers, and what is worth keeping of them is kept in `store`.
    pub fn new(
        tree: &'a LocalTree,
        network: Network,
        backends: Vec<Arc<dyn StateBackend>>,
        trust: Arc<dyn TrustedHead>,
        store: Store,
    ) -> Self {
        let nodes = Arc::new(Nodes(backends.clone()));
        // It is never asked for source.
        let sources = Arc::new(Sourcify::default());
        Self {
            tree,
            network,
            backends,
            state: State::new(network, nodes, trust, sources, store.without_blocks()),
            told: Box::new(|_| ()),
        }
    }

    /// Tells how far each round is, after every few requests.
    #[must_use]
    pub fn telling(mut self, told: impl Fn(Going) + Sync + 'a) -> Self {
        self.told = Box::new(told);
        self
    }

    /// Fills the archive from block `from` up to the last block that will not
    /// be undone, or `to` when that is before it. Without `from`, it starts
    /// at the earliest block anyone asked for before.
    ///
    /// Every number of that range has the block the chain has there now. When
    /// it has another one, both stay.
    ///
    /// A block after the fork whose header commits to no Change List stops
    /// it: no node can be believed on one.
    pub fn round(&self, from: Option<u64>, to: Option<u64>) -> Result<Round, ArchiveError> {
        let head = self.state.head()?;
        if let Some(problem) = head.problem.filter(|_| !head.trusted) {
            // There is someone who vouches, and they cannot be asked now.
            return Err(ArchiveError::State(StateError::Backend(
                BackendError::Unreachable {
                    endpoint: "the light client".into(),
                    problem,
                },
            )));
        }
        let (latest, finalized) = (head.latest, head.finalized);
        let mut have = blocks_in(self.tree, self.network)?;
        let mut progress = self.progress()?;
        let settled = finalized.number().max(latest.number().saturating_sub(DEEP));
        let last = to.map_or(settled, |to| to.min(settled));
        let before = progress.as_ref().map(|progress| progress.from);
        let before = before.or_else(|| have.keys().next().copied());
        let first = from.or(before).unwrap_or(last);
        let earliest = before.map_or(first, |before| before.min(first));
        progress.get_or_insert_default().from = earliest;
        let progress = progress.unwrap_or_default();

        let mut round = Round {
            head: latest.number(),
            settled,
            range: (first <= last).then_some((first, last)),
            trusted: head.trusted,
            ..Round::default()
        };
        if round.range.is_none() {
            self.keep_progress(&progress)?;
            return Ok(round);
        }
        let tip = if last <= finalized.number() {
            &finalized
        } else {
            &latest
        };
        let start = self.below(tip, last)?;
        let (chain, followed) = self.follow(start, (first, last), &progress, &have)?;

        let is_there = |have: &Have, number: &u64, hash: &B256| {
            have.get(number).is_some_and(|all| all.contains(hash))
        };
        let wanted: Vec<(u64, B256)> = chain
            .iter()
            .filter(|(number, hash)| !is_there(&have, number, hash))
            .map(|(number, hash)| (*number, *hash))
            .collect();
        for (turn, some) in wanted.chunks(AT_ONCE).enumerate() {
            let header_from = if head.trusted {
                HeaderFrom::LightClient
            } else {
                HeaderFrom::Rpc
            };
            let fetched = in_parallel(some, |(number, hash)| {
                self.fetch(*number, *hash, header_from)
            });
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
                have.entry(*number).or_default().push(*hash);
                hints.extend_from_slice(found.hints.hints());
                let file = path::block(self.network.chain_id(), *number, *hash);
                files.push((file, found.file));
            }
            keep_by_slot(self.tree, hints)?;
            // The blocks are last, so one that is there has its hints too.
            for (file, bytes) in files {
                self.tree.write(&file, &bytes)?;
            }
            (self.told)(Going::Blocks {
                done: turn * AT_ONCE + some.len(),
                of: wanted.len(),
                missing: round.missing.len(),
            });
        }

        // What the names of the files say now is not written down.
        let mut told = progress.told;
        told.extend(chain);
        told.retain(|number, hash| {
            let alone = have.get(number).is_some_and(|all| all[..] == [*hash]);
            (followed.0..=followed.1).contains(number) && !alone
        });
        self.keep_progress(&Progress {
            from: earliest,
            followed: Some(followed),
            told,
        })?;
        Ok(round)
    }

    /// The hash the chain has for every number of a range, from the top down:
    /// a header says which block is below it. `start` is the hash at the end
    /// of the range.
    ///
    /// Where the walk meets the stretch that was followed before, on the same
    /// hash, the rest of that stretch is the same too. A reorg is where they
    /// do not meet. Gives the stretch that is followed now as well.
    fn follow(
        &self,
        start: B256,
        (first, last): Stretch,
        progress: &Progress,
        have: &Have,
    ) -> Result<(Chain, Stretch), ArchiveError> {
        let before = progress.whole(have);
        let mut followed = (first, last);
        let mut chain = Chain::new();
        let (mut at, mut hash) = (last, start);
        loop {
            let met = before.filter(|(low, high)| {
                (*low..=*high).contains(&at) && progress.at(at, have) == Some(hash)
            });
            if let Some((low, high)) = met {
                followed = (followed.0.min(low), followed.1.max(high));
                let known = (low.max(first)..=at).rev();
                chain.extend(known.filter_map(|n| Some((n, progress.at(n, have)?))));
                if low <= first {
                    break;
                }
                let lowest = progress.at(low, have).unwrap_or(hash);
                (at, hash) = (low - 1, self.state.header(lowest)?.parent_hash());
                continue;
            }
            // Not past the top of the stretch, so as to look there.
            let low = match before {
                Some((_, high)) if high < at => first.max(high + 1),
                _ => first,
            };
            let low = low.max(at.saturating_sub(HEADERS - 1));
            let headers = self.headers(low, at, hash)?;
            chain.extend(headers.iter().map(|one| (one.number(), one.hash())));
            (self.told)(Going::Headers { at: low, first });
            if low == first {
                break;
            }
            (at, hash) = (low - 1, headers[0].parent_hash());
        }
        Ok((chain, followed))
    }

    /// The hash of the block at `number` on the chain that ends in `tip`.
    fn below(&self, tip: &Header, number: u64) -> Result<B256, ArchiveError> {
        match self.state.ancestor(tip, number) {
            // No node has the state to prove it with, and all have headers.
            Err(error) if error.is_missing() => {}
            found => return Ok(found?),
        }
        let (mut at, mut hash) = (tip.number(), tip.hash());
        while at > number {
            let low = (number + 1).max(at.saturating_sub(HEADERS - 1));
            let headers = self.headers(low, at, hash)?;
            (at, hash) = (low - 1, headers[0].parent_hash());
        }
        Ok(hash)
    }

    /// The headers from block `low` to block `high`, which has this hash. Each
    /// is the parent of the next.
    fn headers(&self, low: u64, high: u64, hash: B256) -> Result<Vec<Header>, ArchiveError> {
        let top = self.state.header(hash)?;
        let headers = if top.number() == high {
            self.state.range(low, &top)?
        } else {
            vec![top]
        };
        // With nobody to vouch for the head, a node can say any number.
        let wrong = (low..=high)
            .rev()
            .zip(headers.iter().rev().map(Some).chain([None]))
            .find(|(number, one)| one.is_none_or(|one| one.number() != *number));
        match wrong {
            None => Ok(headers),
            Some((number, one)) => Err(ArchiveError::State(StateError::Other {
                asked: format!("block {number}"),
                served: one.map_or("no block".into(), |one| format!("block {}", one.number())),
            })),
        }
    }

    fn progress(&self) -> Result<Option<Progress>, RegistryError> {
        let file = path::progress(self.network.chain_id());
        self.tree
            .read(&file)?
            .map(|bytes| {
                serde_json::from_slice(&bytes).map_err(|error| RegistryError::invalid(&file, error))
            })
            .transpose()
    }

    fn keep_progress(&self, progress: &Progress) -> Result<(), RegistryError> {
        if self.progress()?.as_ref() == Some(progress) {
            return Ok(());
        }
        let mut bytes = serde_json::to_vec(progress).expect("numbers and hashes are JSON");
        bytes.push(b'\n');
        self.tree
            .write(&path::progress(self.network.chain_id()), &bytes)
    }

    /// One block from the first backend that serves it whole and right, and
    /// what the ones before said.
    fn fetch(
        &self,
        number: u64,
        hash: B256,
        header_from: HeaderFrom,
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
                header_from,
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
}

/// Adds hints to those by slot. The first one for a slot stays: both hash
/// to it.
pub(crate) fn keep_by_slot(tree: &LocalTree, hints: Vec<KeyHint>) -> Result<(), RegistryError> {
    let mut files: BTreeMap<String, BTreeMap<U256, KeyHint>> = BTreeMap::new();
    for hint in hints {
        let of = files.entry(path::hint(hint.slot())).or_default();
        of.entry(hint.slot()).or_insert(hint);
    }
    for (file, mut new) in files {
        let known = tree.read(&file)?.unwrap_or_default();
        if !known.is_empty() {
            let known =
                HintSet::decode(&known).map_err(|error| RegistryError::invalid(&file, error))?;
            let count = known.hints().len();
            for hint in known.hints() {
                new.insert(hint.slot(), hint.clone());
            }
            if new.len() == count {
                continue;
            }
        }
        let all = HintSet::new(new.into_values().collect());
        tree.write(&file, &all.encode())?;
    }
    Ok(())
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
    /// The first and the last block of each archive. `None` for one that has
    /// no block of the network.
    pub reach: [Option<(u64, u64)>; 2],
    /// The first and the last block that was looked at. `None` when the two
    /// have no range in common.
    pub range: Option<(u64, u64)>,
    /// The blocks that are the same in both.
    pub same: u64,
    /// Each difference, by block number.
    pub differences: Vec<(u64, String)>,
}

/// Holds two archives against each other, block by block: which blocks each
/// has, whether each file is the block its place says and what its header
/// commits to, the Change Lists, and that both have the same hints. Without
/// `from` and `to` it looks at the range both reach over.
pub fn compare(
    one: &LocalTree,
    other: &LocalTree,
    network: Network,
    from: Option<u64>,
    to: Option<u64>,
) -> Result<Compared, RegistryError> {
    let trees = [one, other];
    let have = [blocks_in(one, network)?, blocks_in(other, network)?];
    let reach = have
        .each_ref()
        .map(|all| Some((*all.keys().next()?, *all.keys().next_back()?)));
    let both = reach[0].zip(reach[1]);
    let first = both.map(|(one, other)| one.0.max(other.0));
    let last = both.map(|(one, other)| one.1.min(other.1));
    let mut compared = Compared {
        reach,
        ..Compared::default()
    };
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
                match read_block(&file, &tree.read(&file)?.unwrap_or_default()) {
                    Ok((_, input)) => lists.push(input.change_list().hash()),
                    Err(error) => found.push(format!("the {word} archive: {error}")),
                }
            }
            if let [one, other] = lists[..]
                && one != other
            {
                found.push(format!("the change lists differ: {one} and {other}"));
            }
            let file = path::hints(network.chain_id(), *hash);
            match [trees[0].read(&file)?, trees[1].read(&file)?] {
                [Some(one), Some(other)] if one == other => {}
                [Some(_), Some(_)] => found.push("the hints differ".into()),
                hints => {
                    for (hints, word) in hints.iter().zip(["first", "second"]) {
                        if hints.is_none() {
                            found.push(format!("the {word} archive has no hints of block {hash}"));
                        }
                    }
                }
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

/// A node, with the blocks of a snapshot in front of it. It serves the state
/// of a block whose Change List it dropped long ago.
pub struct Archived {
    snapshot: Arc<Pinned>,
    network: Network,
    node: Arc<dyn StateBackend>,
}

impl Archived {
    /// `node`, for everything but the blocks `snapshot` has. The archive goes
    /// on after a snapshot, and what it kept since is not used.
    pub fn new(snapshot: Arc<Pinned>, network: Network, node: Arc<dyn StateBackend>) -> Self {
        Self {
            snapshot,
            network,
            node,
        }
    }

    fn kept(&self, hash: B256) -> Option<ServedBlock> {
        let rlp = self.node.header(BlockId::Hash(hash)).ok()?;
        let number = verify::header(&rlp, hash).ok()?.number();
        let block = self.snapshot.block(self.network.chain_id(), number, hash);
        // A damaged one is told by whoever asks the snapshot for it.
        Some(block.ok()??.0.served)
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

    fn change_list(&self, hash: B256) -> Result<Vec<u8>, BackendError> {
        match self.kept(hash) {
            Some(block) => Ok(block.change_list),
            None => self.node.change_list(hash),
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

    fn patience(&self) -> Option<Duration> {
        self.node.patience()
    }

    fn fetch_batch(
        &self,
        wants: &[Want],
        patience: Option<Duration>,
    ) -> Vec<Result<Bytes, BackendError>> {
        let kept = in_parallel(wants, |want| match want {
            Want::ChangeList(hash) => self.kept(*hash),
            _ => None,
        });
        let left = wants.iter().zip(&kept).filter(|(_, kept)| kept.is_none());
        let left: Vec<Want> = left.map(|(want, _)| want.clone()).collect();
        let mut answers = self.node.fetch_batch(&left, patience).into_iter();
        kept.into_iter()
            .map(|kept| match kept {
                Some(block) => Ok(block.change_list.into()),
                None => answers.next().unwrap_or_else(|| {
                    let none = "the node left out an answer of a batch";
                    Err(BackendError::NotFound(none.into()))
                }),
            })
            .collect()
    }
}
