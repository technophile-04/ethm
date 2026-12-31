//! Checked chain data: the only reader of a backend.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    hash::Hash,
    sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard},
    thread,
    time::{Duration, Instant},
};

use alloy_consensus::{TxEnvelope, transaction::SignerRecoverable};
use alloy_eips::Decodable2718;
use alloy_primitives::{Address, B256, Bytes, KECCAK256_EMPTY, U256, address, hex, keccak256};
use ethm_core::{
    BlockError, BlockInput, Header, NeedSet, Prestate, ValueGrade, VerifyError,
    verify::{self, AccountState},
    wire,
};
use serde::{Deserialize, Serialize};

use crate::{
    backend::{BackendError, BlockId, Capabilities, ServedBlock, StateBackend},
    identity::{self, CodeIdentity, Delegate, DelegationRules, ProxyPattern, Target},
    journal::{Field, Journal},
    network::Network,
    reader::StateReader,
    source::{Source, SourceRepo},
    store::Store,
    trust::{HeadTrust, TrustError, TrustedHead},
};

/// The contract of EIP-2935 that keeps the hashes of the last 8,191 blocks.
const HISTORY: Address = address!("0000F90827F1C53a10cb7A02335B175320002935");
const HISTORY_BLOCKS: u64 = 8_191;
/// How many parents to walk before a history proof is cheaper.
const WALK: u64 = 8;
/// How many times to go back 8,191 blocks: about four and a half days.
const HOPS: usize = 4;
/// Slots per proof request. Nodes refuse very long ones.
const SLOTS_PER_PROOF: usize = 100;
/// Requests at one time to one node.
const PARALLEL: usize = 6;
/// Decoded blocks in memory.
const BLOCKS: usize = 64;
/// Proven values in memory before the oldest use of memory is given up.
const VALUES: usize = 200_000;
/// Headers in memory, and blocks known to be on the trusted chain.
const HEADERS: usize = 20_000;
/// Codes in memory. One is at most 64 KiB.
const CODES: usize = 1_000;
/// Verified sources in memory. One can be some megabytes.
const SOURCES: usize = 64;
/// The disk a network's served bytes may take.
const DISK: u64 = 1 << 30;
/// How many signed heads in a row a node may be without. A node is often one
/// behind, for some seconds.
const UNSERVED: usize = 8;
/// How long "no verified source" is believed. Somebody may be about to
/// verify the contract.
const NO_SOURCE: Duration = Duration::from_secs(300);
/// How often to ask for a new signed head.
const POLL: Duration = Duration::from_secs(2);

/// The ENS registry, on every network that has one.
const ENS: Address = address!("00000000000C2E074eC69A0dFb2997BA6C7d2e1e");

/// A point in a chain: after everything up to block access index `after` of
/// a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatePoint {
    /// The block.
    pub block: B256,
    /// The block access index. `u32::MAX` is the end of the block.
    pub after: u32,
}

impl StatePoint {
    /// The end of a block.
    pub fn end(block: B256) -> Self {
        Self {
            block,
            after: u32::MAX,
        }
    }
}

/// How many prior values to fetch for the accounts nobody asked about.
///
/// It counts what is needed and not what is fetched, so an answer does not
/// depend on what happens to be in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProofBudget {
    /// The most accounts to read.
    pub accounts: usize,
    /// The most slots to read.
    pub slots: usize,
}

impl ProofBudget {
    /// Only the accounts that were asked about.
    pub const ASKED: Self = Self {
        accounts: 0,
        slots: 0,
    };
    /// Enough for the first contracts of a block. A whole block has several
    /// hundred slots, and a public node does not serve that many proofs.
    pub const TAIL: Self = Self {
        accounts: 6,
        slots: 48,
    };
}

/// Why there is no checked answer.
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    /// The backend has no answer.
    #[error(transparent)]
    Backend(#[from] BackendError),
    /// What the backend served is not in any shape a client serves, or does
    /// not match what the block committed to.
    #[error("block {block}: {source}")]
    Block {
        /// The block.
        block: B256,
        /// What is wrong.
        source: BlockError,
    },
    /// A header, an account or a slot did not pass its check.
    #[error(transparent)]
    Verify(#[from] VerifyError),
    /// The backend answered another question.
    #[error("asked for {asked}, and was served {served}")]
    Other {
        /// What was asked.
        asked: String,
        /// What came back.
        served: String,
    },
    /// A block after the fork without the commitment every header has then.
    #[error("block {number} is after the {network} fork, and its header commits to no change list")]
    NoCommitment {
        /// The block number.
        number: u64,
        /// The network.
        network: Network,
    },
    /// The source of trust served something that does not hold. This is not
    /// the same as no trust: somebody may be forging a head.
    #[error(transparent)]
    Trust(TrustError),
    /// The trusted chain has another block at that number.
    #[error("block {number} {hash} is not on the trusted chain")]
    NotCanonical {
        /// The block number.
        number: u64,
        /// The block that was served.
        hash: B256,
    },
}

impl StateError {
    /// Whether the answer is only missing. Everything else is a check that
    /// failed.
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Backend(_))
    }
}

type Result<T, E = StateError> = std::result::Result<T, E>;

/// The head of the chain.
#[derive(Clone, Debug)]
pub struct HeadView {
    /// The newest block.
    pub latest: Header,
    /// The newest final block.
    pub finalized: Header,
    /// Whether a trusted source vouches for them.
    pub trusted: bool,
    /// Why this is not the newest trusted head, when it should have been.
    pub problem: Option<String>,
}

impl HeadView {
    /// The block to start from to reach `number`: the final one when that is
    /// enough, since what comes before it stays.
    fn last_before(&self, number: u64) -> &Header {
        if number <= self.finalized.number() {
            &self.finalized
        } else {
            &self.latest
        }
    }
}

/// One block whose parts were checked against its header.
#[derive(Clone, Debug)]
pub struct Block {
    /// The header.
    pub header: Header,
    /// What to decode.
    pub input: BlockInput,
    /// The hash of each transaction, in block order.
    pub transactions: Vec<B256>,
    /// Whether the header commits to the Change List.
    pub committed: bool,
    /// Whether the header is on the trusted chain.
    pub trusted: bool,
}

#[derive(Default)]
struct Memory {
    headers: HashMap<B256, Header>,
    /// Blocks proven to be the finalized one or before it. They stay so.
    settled: HashSet<B256>,
    /// Blocks proven to be before the latest block of `head`. A reorg can
    /// take them off the chain, so this is emptied when the head moves to a
    /// block that does not come after the last one.
    recent: HashSet<B256>,
    /// By hash and whether the header was trusted then.
    blocks: VecDeque<((B256, bool), Arc<Block>)>,
    journal: Journal,
    accounts: HashMap<(B256, Address), AccountState>,
    slots: HashMap<(B256, Address, U256), U256>,
    codes: HashMap<B256, Bytes>,
    sources: HashMap<B256, Arc<Source>>,
    /// When an account was last found to have no verified source. Another
    /// account with the same code can have one.
    unverified: HashMap<(Address, B256), Instant>,
    /// The last trusted head whose blocks were served.
    head: Option<HeadView>,
    /// The signed heads since that one, which were not.
    unserved: Vec<B256>,
}

/// One network's chain data, checked.
///
/// It is shared by every reader of the network. What one reader fetched
/// saves another a request and never changes an answer.
pub struct State {
    network: Network,
    backend: Arc<dyn StateBackend>,
    trust: Arc<dyn TrustedHead>,
    sources: Arc<dyn SourceRepo>,
    rules: RwLock<DelegationRules>,
    /// Where served bytes are kept. A recording is on disk already.
    store: Option<Store>,
    memory: Mutex<Memory>,
}

impl State {
    /// Reads `network` from `backend`, trusting only the hashes `trust`
    /// vouches for.
    pub fn new(
        network: Network,
        backend: Arc<dyn StateBackend>,
        trust: Arc<dyn TrustedHead>,
        sources: Arc<dyn SourceRepo>,
        store: Store,
    ) -> Self {
        let live = backend.capabilities().live;
        let store = live.then(|| store.bounded(DISK));
        Self {
            network,
            backend,
            trust,
            sources,
            rules: RwLock::default(),
            store,
            memory: Mutex::default(),
        }
    }

    /// Uses other rules for the proxies no standard tells from here on.
    pub fn use_rules(&self, rules: DelegationRules) {
        *self.rules.write().unwrap_or_else(PoisonError::into_inner) = rules;
    }

    fn rules(&self) -> RwLockReadGuard<'_, DelegationRules> {
        self.rules.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// The network.
    pub fn network(&self) -> Network {
        self.network
    }

    /// What the backend is.
    pub fn capabilities(&self) -> Capabilities {
        self.backend.capabilities()
    }

    /// How headers are trusted.
    pub fn trust(&self) -> HeadTrust {
        self.trust.trust()
    }

    /// The bytes kept on disk for this network.
    pub fn store_size(&self) -> u64 {
        self.store.as_ref().map_or(0, Store::size)
    }

    /// Never held while waiting for a backend.
    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // --- Headers and trust ---

    /// The head as the trusted source sees it. When there is none, or it
    /// cannot be reached, the head is what the backend says and is not
    /// trusted. A source that served something forged is an error.
    pub fn head(&self) -> Result<HeadView> {
        let unvouched = |problem| {
            Ok(HeadView {
                latest: self.served(BlockId::Latest)?,
                finalized: self.served(BlockId::Finalized)?,
                trusted: false,
                problem,
            })
        };
        let anchor = match self.trust.anchor() {
            Ok(Some(anchor)) => anchor,
            Ok(None) => return unvouched(None),
            Err(TrustError::Backend(error)) => return unvouched(Some(error.to_string())),
            Err(refused) => return Err(StateError::Trust(refused)),
        };
        let known = self.memory().head.clone();
        if let Some(known) = &known
            && known.latest.hash() == anchor.latest
            && known.finalized.hash() == anchor.finalized
        {
            return Ok(known.clone());
        }
        let finalized = self.header(anchor.finalized)?;
        let Some(latest) = present(self.header(anchor.latest))? else {
            return Ok(self.unserved_head(anchor.latest, finalized));
        };
        let extends = known.is_some_and(|known| self.extends(&latest, &known.latest));
        let view = HeadView {
            latest,
            finalized,
            trusted: true,
            problem: None,
        };
        let mut memory = self.memory();
        if !extends {
            memory.recent.clear();
        }
        memory.unserved.clear();
        memory.head = Some(view.clone());
        drop(memory);
        self.vouch(&view, &view.latest);
        self.vouch(&view, &view.finalized);
        Ok(view)
    }

    /// The head to use when the node does not have the signed one. A
    /// committee signs for a block some seconds before every node has it,
    /// and since Gloas it can sign for one whose payload is never published.
    ///
    /// The last head that was served stands in for it, but only while the
    /// same block is final and for a few signed heads. After that the
    /// newest block that is known to be on the chain is the final one.
    fn unserved_head(&self, signed: B256, finalized: Header) -> HeadView {
        let mut memory = self.memory();
        if !memory.unserved.contains(&signed) {
            memory.unserved.push(signed);
        }
        let missed = memory.unserved.len();
        let last = memory
            .head
            .clone()
            .filter(|head| head.finalized.hash() == finalized.hash() && missed <= UNSERVED);
        // It cannot grow: past the limit only this test of it matters.
        memory.unserved.truncate(UNSERVED + 1);
        match last {
            Some(head) if missed == 1 => head,
            Some(head) => HeadView {
                problem: Some(format!(
                    "the node does not have the last {missed} signed blocks yet"
                )),
                ..head
            },
            None => HeadView {
                latest: finalized.clone(),
                finalized,
                trusted: true,
                problem: Some(
                    "the node does not have the newest signed block, so the head is the final one"
                        .into(),
                ),
            },
        }
    }

    /// Whether `head` comes a few blocks after `last` or is it. An error
    /// only means that this is not known.
    fn extends(&self, head: &Header, last: &Header) -> bool {
        let far = head.number().checked_sub(last.number());
        far.is_some_and(|far| far <= WALK)
            && self
                .chain_hash(last.number(), head)
                .is_ok_and(|hash| hash == Some(last.hash()))
    }

    /// Remembers that a block is on the chain that ends in `head`. A header
    /// names its parent, so that one is too.
    fn vouch(&self, head: &HeadView, header: &Header) {
        let mut memory = self.memory();
        let known = if header.number() <= head.finalized.number() {
            &mut memory.settled
        } else if memory
            .head
            .as_ref()
            .is_some_and(|now| now.latest.hash() == head.latest.hash())
        {
            &mut memory.recent
        } else {
            // The head moved while this was being proven.
            return;
        };
        if known.len() > HEADERS {
            known.clear();
        }
        known.extend([header.hash(), header.parent_hash()]);
    }

    /// Waits for at most `wait` until the head is past a block that somebody
    /// has seen, or until that block is off the chain.
    pub fn wait_head(&self, number: u64, seen: B256, wait: Duration) -> Result<HeadView> {
        let until = Instant::now() + wait;
        loop {
            let head = self.head()?;
            let latest = &head.latest;
            let news = latest.hash() != seen
                && (latest.number() > number || !self.is_canonical(number, seen)?);
            let left = until.saturating_duration_since(Instant::now());
            if news || left.is_zero() {
                return Ok(head);
            }
            if (head.trusted && self.store.is_some()) || latest.hash() != seen {
                // The node's own head says nothing: it is ahead of the
                // committee, or behind what was seen.
                thread::sleep(left.min(POLL));
            } else {
                self.backend.subscribe(seen, left)?;
            }
        }
    }

    /// Checks a header against its hash and takes it, unless it is after the
    /// fork and commits to no Change List.
    ///
    /// A local fork of a network can have headers like that. It is another
    /// chain, and needs a [`Network`] with a fork time of its own.
    fn admit(&self, rlp: &Bytes, hash: B256) -> Result<Header> {
        let header = verify::header(rlp, hash)?;
        if self.network.misses_commitment(&header) {
            return Err(StateError::NoCommitment {
                number: header.number(),
                network: self.network,
            });
        }
        remember(&mut self.memory().headers, HEADERS, hash, header.clone());
        Ok(header)
    }

    /// The header with this hash.
    pub fn header(&self, hash: B256) -> Result<Header> {
        if let Some(known) = self.memory().headers.get(&hash) {
            return Ok(known.clone());
        }
        if let Some(kept) = self.store.as_ref().and_then(|store| store.header(hash))
            && let Ok(header) = self.admit(&kept, hash)
        {
            return Ok(header);
        }
        let rlp = self.backend.header(BlockId::Hash(hash))?;
        let header = self.admit(&rlp, hash)?;
        if let Some(store) = &self.store {
            store.keep_header(hash, &rlp);
        }
        Ok(header)
    }

    /// A header the backend chose. Its hash is only what the bytes hash to.
    fn served(&self, id: BlockId) -> Result<Header> {
        let rlp = self.backend.header(id)?;
        self.admit(&rlp, keccak256(&rlp))
    }

    /// The header a reader named. `latest` and `finalized` are the trusted
    /// ones when there are any.
    pub fn find(&self, id: BlockId) -> Result<Header> {
        match id {
            BlockId::Latest => Ok(self.head()?.latest),
            BlockId::Finalized => Ok(self.head()?.finalized),
            BlockId::Hash(hash) => self.header(hash),
            BlockId::Number(number) => {
                let head = self.head()?;
                if number > head.latest.number() {
                    return Err(BackendError::NotFound(format!(
                        "block {number} is after the head, block {}",
                        head.latest.number()
                    ))
                    .into());
                }
                if number == head.latest.number() {
                    return Ok(head.latest);
                }
                let header = self.served(BlockId::Number(number))?;
                if header.number() != number {
                    return Err(StateError::Other {
                        asked: format!("block {number}"),
                        served: format!("block {}", header.number()),
                    });
                }
                Ok(header)
            }
        }
    }

    /// Whether a block is on the chain the trusted head ends. `false` says
    /// that nothing here can tell. A block that the trusted chain has another
    /// one in place of is an error.
    pub fn is_trusted(&self, header: &Header) -> Result<bool> {
        let head = self.head()?;
        if !head.trusted {
            return Ok(false);
        }
        let (number, hash) = (header.number(), header.hash());
        {
            let memory = self.memory();
            if memory.settled.contains(&hash) || memory.recent.contains(&hash) {
                return Ok(true);
            }
        }
        match self.chain_hash(number, head.last_before(number))? {
            Some(found) if found == hash => {
                self.vouch(&head, header);
                Ok(true)
            }
            Some(_) => Err(StateError::NotCanonical { number, hash }),
            None => Ok(false),
        }
    }

    /// The hash that the chain which ends in `from` has at `number`. `None`
    /// says that there is no proof of it: the block is after `from`, or the
    /// node keeps no state that old.
    fn chain_hash(&self, number: u64, from: &Header) -> Result<Option<B256>> {
        let mut from = from.clone();
        if number > from.number() {
            return Ok(None);
        }
        if from.number() - number <= WALK {
            while from.number() > number {
                let parent = from.parent_hash();
                if from.number() - 1 == number {
                    return Ok(Some(parent));
                }
                from = self.header(parent)?;
            }
            return Ok(Some(from.hash()));
        }
        for _ in 0..HOPS {
            let target = number.max(from.number().saturating_sub(HISTORY_BLOCKS));
            let slot = U256::from(target % HISTORY_BLOCKS);
            let proven = present(self.slots(HISTORY, &[slot], StatePoint::end(from.hash())))?;
            let Some(found) = proven.map(|values| B256::from(values[0])) else {
                return Ok(None);
            };
            if found.is_zero() {
                return Ok(None);
            }
            if target == number {
                return Ok(Some(found));
            }
            from = self.header(found)?;
        }
        Ok(None)
    }

    /// Whether the chain has this block now. A block that was dropped by a
    /// reorg is not on it. When a backend does not answer, that is an error
    /// and never a reorg.
    pub fn is_canonical(&self, number: u64, hash: B256) -> Result<bool> {
        let head = self.head()?;
        if number <= head.finalized.number() && self.memory().settled.contains(&hash) {
            return Ok(true);
        }
        if number > head.latest.number() {
            // The head can be behind a block that is still on the chain.
            let latest = &head.latest;
            let block = self.header(hash)?;
            return match self.chain_hash(latest.number(), &block)? {
                Some(found) => Ok(found == latest.hash()),
                None => Err(BackendError::NotFound(format!(
                    "the head, block {}, is too far behind block {number} to compare them",
                    latest.number()
                ))
                .into()),
            };
        }
        let proven = if head.trusted {
            self.chain_hash(number, head.last_before(number))?
        } else {
            None
        };
        let found = match proven {
            Some(found) => found,
            None => self.find(BlockId::Number(number))?.hash(),
        };
        Ok(found == hash)
    }

    /// The headers from block number `first` to `last`, oldest first. Each
    /// is the parent of the next, so they are one chain.
    pub fn range(&self, first: u64, last: &Header) -> Result<Vec<Header>> {
        // Ask for them all at once. What is linked below decides.
        let numbers: Vec<u64> = (first..last.number()).collect();
        if self.store.is_some() && numbers.len() > 2 {
            in_parallel(&numbers, |number| {
                let _ = self.find(BlockId::Number(*number));
            });
        }
        let mut chain = vec![last.clone()];
        while let Some(oldest) = chain.last()
            && oldest.number() > first
        {
            let parent = self.header(oldest.parent_hash())?;
            chain.push(parent);
        }
        chain.reverse();
        Ok(chain)
    }

    // --- Blocks ---

    /// A block with every part checked. When its header is not trusted, no
    /// value in it is graded `chain`.
    pub fn block(&self, hash: B256) -> Result<Arc<Block>> {
        let block = self.checked(hash)?;
        self.record(&block);
        Ok(block)
    }

    /// The blocks of these headers, which must be a chain, oldest first.
    pub fn blocks(&self, chain: &[Header]) -> Result<Vec<Arc<Block>>> {
        // The newest first: a trusted header vouches for its parent.
        for header in chain.iter().rev() {
            self.is_trusted(header)?;
        }
        let blocks: Vec<Arc<Block>> = in_parallel(chain, |header| self.checked(header.hash()))
            .into_iter()
            .collect::<Result<_>>()?;
        for block in &blocks {
            self.record(block);
        }
        Ok(blocks)
    }

    /// The blocks that end at `last`, oldest first: at most `count`, and
    /// fewer when the backend does not have them all.
    pub fn recent(&self, last: &Header, count: u64) -> Result<Vec<Arc<Block>>> {
        let first = last.number().saturating_sub(count.saturating_sub(1));
        let mut chain = vec![last.clone()];
        while let Some(oldest) = chain.last()
            && oldest.number() > first
            && let Some(parent) = present(self.header(oldest.parent_hash()))?
        {
            chain.push(parent);
        }
        for header in &chain {
            self.is_trusted(header)?;
        }
        let mut blocks: Vec<Arc<Block>> = Vec::new();
        for block in in_parallel(&chain, |header| self.checked(header.hash())) {
            match present(block)? {
                Some(block) => blocks.push(block),
                None => break,
            }
        }
        blocks.reverse();
        for block in &blocks {
            self.record(block);
        }
        Ok(blocks)
    }

    /// A block for what its list says of the state inside it. Whether its
    /// header is trusted is the reader's to know, so the head is not asked
    /// for again with every value.
    fn lists(&self, hash: B256) -> Result<Arc<Block>> {
        let known = self
            .memory()
            .blocks
            .iter()
            .find(|((known, _), _)| *known == hash)
            .map(|(_, block)| block.clone());
        known.map_or_else(|| self.block(hash), Ok)
    }

    fn record(&self, block: &Block) {
        // The journal is keyed by hash, so it needs a list that belongs to
        // the hash and not a trusted one.
        if block.committed {
            self.memory().journal.advance(
                block.header.number(),
                block.header.hash(),
                block.header.parent_hash(),
                block.input.change_list(),
            );
        }
    }

    fn checked(&self, hash: B256) -> Result<Arc<Block>> {
        let header = self.header(hash)?;
        let trusted = self.is_trusted(&header)?;
        let key = (hash, trusted);
        if let Some((_, known)) = self.memory().blocks.iter().find(|(known, _)| *known == key) {
            return Ok(known.clone());
        }
        let check = |served: &ServedBlock| served.check(self.network.chain_id(), hash);
        let kept = self
            .store
            .as_ref()
            .and_then(|store| store.block(hash))
            .and_then(|kept| check(&kept).ok());
        let (input, transactions) = match kept {
            Some(checked) => checked,
            None => {
                let served = self.backend.block(hash)?;
                let checked = check(&served).map_err(|source| StateError::Block {
                    block: hash,
                    source,
                })?;
                if let Some(store) = &self.store {
                    store.keep_block(hash, &served);
                }
                checked
            }
        };
        let block = Arc::new(Block {
            committed: input.value() == ValueGrade::Chain,
            input: if trusted { input } else { input.untrusted() },
            header,
            transactions: transactions.txs().iter().map(|tx| tx.hash).collect(),
            trusted,
        });
        let mut memory = self.memory();
        memory.blocks.push_back((key, block.clone()));
        if memory.blocks.len() > BLOCKS {
            memory.blocks.pop_front();
        }
        Ok(block)
    }

    /// The block a transaction is in, and its index there. `None` says that
    /// it is in no block: it waits, or a reorg dropped its block.
    pub fn transaction(&self, hash: B256) -> Result<Option<(Arc<Block>, u32)>> {
        let Some(block) = self.backend.block_of(hash)? else {
            return Ok(None);
        };
        let block = self.block(block)?;
        let index = block
            .transactions
            .iter()
            .position(|transaction| *transaction == hash)
            .ok_or_else(|| StateError::Other {
                asked: format!("the block of transaction {hash}"),
                served: format!("block {}, which does not hold it", block.header.number()),
            })?;
        Ok(Some((block, index as u32)))
    }

    // --- State at a point ---

    /// A reader of the state at one point, which says what stands behind
    /// everything it reads there.
    pub fn at(&self, at: StatePoint) -> Result<StateReader<'_>> {
        let header = self.header(at.block)?;
        let trusted = self.is_trusted(&header)?;
        let listed = header.change_list_hash().is_some();
        Ok(StateReader::new(self, at, trusted, listed))
    }

    /// The account that signed a transaction of a block, recovered from the
    /// signature. The transaction's bytes are checked by its hash.
    pub fn sender(&self, block: &Block, index: u32) -> Result<Address> {
        let (hash, at) = (block.header.hash(), index as usize);
        let wanted = block.transactions.get(at).copied();
        let read = |served: &ServedBlock| {
            let encoded = wire::transactions_2718(&served.transactions).ok()?;
            let bytes = encoded.get(at)?;
            (Some(keccak256(bytes)) == wanted).then_some(())?;
            let tx = TxEnvelope::decode_2718_exact(bytes).ok()?;
            tx.recover_signer().ok()
        };
        let kept = self.store.as_ref().and_then(|store| store.block(hash));
        if let Some(sender) = kept.as_ref().and_then(read) {
            return Ok(sender);
        }
        read(&self.backend.block(hash)?).ok_or_else(|| StateError::Other {
            asked: format!("transaction {index} of block {hash}"),
            served: "bytes that are not that transaction or have no valid signature".into(),
        })
    }

    /// The hash of the block with this number before `header`, on its own
    /// chain.
    pub fn ancestor(&self, header: &Header, number: u64) -> Result<B256> {
        self.chain_hash(number, header)?.ok_or_else(|| {
            BackendError::NotFound(format!(
                "a proof of which block {number} comes before block {}",
                header.number()
            ))
            .into()
        })
    }

    /// The nonce at a point.
    pub fn nonce(&self, account: Address, at: StatePoint) -> Result<u64> {
        let nonce = self.field(account, Field::Nonce, at)?;
        Ok(nonce.saturating_to())
    }

    /// What the block itself wrote to a place, up to and with `after`.
    fn written(&self, block: &Block, account: Address, field: Field, after: u32) -> Option<U256> {
        let mut changed = block.input.change_list().accounts().iter();
        let changed = changed.find(|it| it.address == account)?;
        let last = |writes: &mut dyn Iterator<Item = (u64, U256)>| {
            writes
                .filter(|(idx, _)| *idx <= u64::from(after))
                .max_by_key(|(idx, _)| *idx)
                .map(|(_, value)| value)
        };
        match field {
            Field::Slot(slot) => {
                let slot = changed.storage_changes.iter().find(|it| it.slot == slot)?;
                let writes = slot.changes.iter();
                last(&mut writes.map(|it| (it.block_access_index.0, it.new_value)))
            }
            Field::Balance => {
                let writes = changed.balance_changes.iter();
                last(&mut writes.map(|it| (it.block_access_index.0, it.post_balance)))
            }
            Field::Nonce => {
                let writes = changed.nonce_changes.iter();
                last(&mut writes.map(|it| (it.block_access_index.0, U256::from(it.new_nonce))))
            }
            Field::CodeHash => {
                let writes = changed.code_changes.iter();
                last(&mut writes.map(|it| {
                    let hash = keccak256(it.new_code());
                    (it.block_access_index.0, U256::from_be_bytes(hash.0))
                }))
            }
        }
    }

    /// What of an account at a point, for fields that are not slots.
    fn field(&self, account: Address, field: Field, at: StatePoint) -> Result<U256> {
        let known = self
            .memory()
            .journal
            .value(account, field, at.block, at.after);
        if let Some(value) = known {
            return Ok(value);
        }
        if at.after != u32::MAX {
            let block = self.lists(at.block)?;
            return match self.written(&block, account, field, at.after) {
                Some(value) => Ok(value),
                None => self.field(account, field, StatePoint::end(block.header.parent_hash())),
            };
        }
        let state = self.account(account, at.block)?;
        Ok(match field {
            Field::Balance => state.balance(),
            Field::Nonce => U256::from(state.nonce()),
            Field::CodeHash => U256::from_be_bytes(state.code_hash().0),
            Field::Slot(_) => unreachable!("slots are read by `slots`"),
        })
    }

    /// The value of each slot at a point, in the order asked.
    pub fn slots(&self, account: Address, slots: &[U256], at: StatePoint) -> Result<Vec<U256>> {
        let mut found: BTreeMap<U256, U256> = BTreeMap::new();
        {
            let memory = self.memory();
            for slot in slots {
                let value = memory
                    .journal
                    .value(account, Field::Slot(*slot), at.block, at.after)
                    .or_else(|| {
                        (at.after == u32::MAX)
                            .then(|| memory.slots.get(&(at.block, account, *slot)).copied())?
                    });
                if let Some(value) = value {
                    found.insert(*slot, value);
                }
            }
        }
        let mut missing: Vec<U256> = slots
            .iter()
            .copied()
            .filter(|slot| !found.contains_key(slot))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if at.after != u32::MAX && !missing.is_empty() {
            let block = self.lists(at.block)?;
            missing.retain(|slot| {
                let value = self.written(&block, account, Field::Slot(*slot), at.after);
                if let Some(value) = value {
                    found.insert(*slot, value);
                }
                value.is_none()
            });
            let before = StatePoint::end(block.header.parent_hash());
            let values = self.slots(account, &missing, before)?;
            found.extend(missing.iter().copied().zip(values));
        } else {
            for some in missing.chunks(SLOTS_PER_PROOF) {
                self.prove(account, some, at.block, &mut found)?;
            }
        }
        Ok(slots.iter().map(|slot| found[slot]).collect())
    }

    /// Fetches and checks the proof of an account and some of its slots.
    fn prove(
        &self,
        account: Address,
        slots: &[U256],
        at: B256,
        found: &mut BTreeMap<U256, U256>,
    ) -> Result<AccountState> {
        let root = self.header(at)?.state_root();
        let check = |served: &[u8]| -> Result<(AccountState, Vec<(U256, U256)>)> {
            let other = |what: String| StateError::Other {
                asked: format!("a proof of {account}"),
                served: what,
            };
            let (claim, claims) = wire::proof(served).map_err(|error| other(error.to_string()))?;
            if claim.address != account {
                return Err(other(format!("one of {}", claim.address)));
            }
            let state = verify::account(&claim, root)?;
            let values = slots
                .iter()
                .map(|slot| {
                    let claim = claims
                        .iter()
                        .find(|claim| claim.slot == *slot)
                        .ok_or_else(|| other(format!("one without slot {slot:#x}")))?;
                    Ok((*slot, verify::storage(claim, state.storage_root())?))
                })
                .collect::<Result<_>>()?;
            Ok((state, values))
        };
        let kept = self
            .store
            .as_ref()
            .and_then(|store| store.proof(account, slots, at))
            .and_then(|kept| check(&kept).ok());
        let (state, values) = match kept {
            Some(checked) => checked,
            None => {
                let served = self.backend.proof(account, slots, at)?;
                let checked = check(&served)?;
                if let Some(store) = &self.store {
                    store.keep_proof(account, at, &served);
                }
                checked
            }
        };
        let mut memory = self.memory();
        if memory.slots.len() + memory.accounts.len() > VALUES {
            memory.slots.clear();
            memory.accounts.clear();
        }
        memory.accounts.insert((at, account), state);
        let code_hash = U256::from_be_bytes(state.code_hash().0);
        for (field, value) in [
            (Field::Balance, state.balance()),
            (Field::Nonce, U256::from(state.nonce())),
            (Field::CodeHash, code_hash),
        ] {
            memory.journal.observe(account, field, at, value);
        }
        for (slot, value) in values {
            memory.slots.insert((at, account, slot), value);
            memory
                .journal
                .observe(account, Field::Slot(slot), at, value);
            found.insert(slot, value);
        }
        Ok(state)
    }

    /// The account at the end of a block.
    fn account(&self, account: Address, at: B256) -> Result<AccountState> {
        if let Some(known) = self.memory().accounts.get(&(at, account)) {
            return Ok(*known);
        }
        self.prove(account, &[], at, &mut BTreeMap::new())
    }

    /// The balance at a point.
    pub fn balance(&self, account: Address, at: StatePoint) -> Result<U256> {
        self.field(account, Field::Balance, at)
    }

    /// `keccak256` of the code at a point.
    pub fn code_hash(&self, account: Address, at: StatePoint) -> Result<B256> {
        self.field(account, Field::CodeHash, at).map(|hash| {
            // A proof of an account that is not there and one of an account
            // with no code say the same thing here.
            if hash.is_zero() {
                KECCAK256_EMPTY
            } else {
                B256::from(hash)
            }
        })
    }

    /// The code at a point.
    pub fn code(&self, account: Address, at: StatePoint) -> Result<Bytes> {
        let hash = self.code_hash(account, at)?;
        if hash == KECCAK256_EMPTY {
            return Ok(Bytes::new());
        }
        if let Some(known) = self.memory().codes.get(&hash) {
            return Ok(known.clone());
        }
        let is_it = |code: &Bytes| keccak256(code) == hash;
        let kept = self
            .store
            .as_ref()
            .and_then(|store| store.code(hash))
            .filter(is_it);
        let code = match kept {
            Some(code) => code,
            None => {
                // Code that was set in this very block is in its list, and
                // the node may have other code at the end of the block.
                let in_list = (at.after != u32::MAX)
                    .then(|| self.lists(at.block))
                    .transpose()?
                    .and_then(|block| {
                        block
                            .input
                            .change_list()
                            .accounts()
                            .iter()
                            .filter(|changed| changed.address == account)
                            .flat_map(|changed| &changed.code_changes)
                            .map(|change| change.new_code().clone())
                            .find(is_it)
                    });
                let code = match in_list {
                    Some(code) => code,
                    None => self.backend.code(hash, account, self.state_before(at)?)?,
                };
                if !is_it(&code) {
                    return Err(StateError::Other {
                        asked: format!("the code {hash} of {account}"),
                        served: format!("code that hashes to {}", keccak256(&code)),
                    });
                }
                if let Some(store) = &self.store {
                    store.keep_code(hash, &code);
                }
                code
            }
        };
        remember(&mut self.memory().codes, CODES, hash, code.clone());
        Ok(code)
    }

    /// The last block end at or before a point, which is what a node can be
    /// asked about.
    fn state_before(&self, at: StatePoint) -> Result<B256> {
        if at.after == u32::MAX {
            Ok(at.block)
        } else {
            Ok(self.header(at.block)?.parent_hash())
        }
    }

    /// The values from before a block that sharpen its decoding: all that
    /// are needed for `asked`, and for the other accounts as many as the
    /// budget allows, in the order of the block.
    ///
    /// A value the backend does not have is left out.
    pub fn prestate(
        &self,
        block: &Block,
        needs: &NeedSet,
        asked: &[Address],
        budget: ProofBudget,
    ) -> Result<Prestate> {
        let before = StatePoint::end(block.header.parent_hash());
        let mut wanted: BTreeMap<Address, Vec<U256>> = BTreeMap::new();
        for account in asked {
            wanted.insert(*account, Vec::new());
        }
        let (mut accounts, mut slots) = (budget.accounts, budget.slots);
        let mut paid: BTreeSet<Address> = BTreeSet::new();
        for (account, slot) in &needs.slots {
            if !asked.contains(account) {
                let new = !paid.contains(account);
                if slots == 0 || (new && accounts == 0) {
                    continue;
                }
                slots -= 1;
                if new {
                    accounts -= 1;
                    paid.insert(*account);
                }
            }
            wanted.entry(*account).or_default().push(*slot);
        }
        let wanted: Vec<(Address, Vec<U256>)> = wanted
            .into_iter()
            .filter(|(account, slots)| !slots.is_empty() || needs.codes.contains(account))
            .collect();
        let read = in_parallel(&wanted, |(account, slots)| -> Result<_> {
            let values = present(self.slots(*account, slots, before))?;
            let code = if needs.codes.contains(account) {
                present(self.code(*account, before))?
            } else {
                None
            };
            Ok((values, code))
        });
        let mut prestate = Prestate::empty();
        for ((account, slots), read) in wanted.iter().zip(read) {
            let (values, code) = read?;
            for (slot, value) in slots.iter().zip(values.into_iter().flatten()) {
                prestate = prestate.with_slot(*account, *slot, value);
            }
            if let Some(code) = code.filter(|code| !code.is_empty()) {
                prestate = prestate.with_code(*account, code);
            }
        }
        Ok(prestate)
    }

    // --- Code identity and source ---

    /// Which code an account runs at a point.
    pub fn code_identity(&self, account: Address, at: StatePoint) -> Result<CodeIdentity> {
        let code_hash = self.code_hash(account, at)?;
        let identity = |delegate| CodeIdentity {
            account,
            code_hash,
            delegate,
        };
        if code_hash == KECCAK256_EMPTY {
            return Ok(identity(Delegate::None));
        }
        let target = |pattern, address| -> Result<Delegate> {
            Ok(Delegate::To(Target {
                pattern,
                address,
                code_hash: self.code_hash(address, at)?,
            }))
        };
        if let Some((pattern, address)) = identity::in_code(&self.code(account, at)?) {
            return Ok(identity(target(pattern, address)?));
        }
        let named = identity::proxy_slots();
        let mut slots: Vec<U256> = named.iter().map(|(_, slot)| *slot).collect();
        let rule = self.rules().of(code_hash);
        slots.extend(rule.map(|(_, slot)| slot));
        let values = self.slots(account, &slots, at)?;
        for ((pattern, _), value) in named.iter().zip(&values) {
            let Some(address) = identity::as_address(*value) else {
                continue;
            };
            return Ok(identity(match pattern {
                // Only the beacon's own code knows where it keeps the
                // address. A name in its source is no proof of that.
                ProxyPattern::Beacon => Delegate::Unresolved {
                    pattern: ProxyPattern::Beacon,
                    ask: address,
                },
                pattern => target(*pattern, address)?,
            }));
        }
        if let Some((pattern, _)) = rule
            && let Some(address) = values.last().copied().and_then(identity::as_address)
        {
            return Ok(identity(target(pattern, address)?));
        }
        Ok(identity(Delegate::None))
    }

    /// Which code an account runs through a block: one entry for the start,
    /// and one for each block access index from which it runs other code.
    pub fn code_timeline(
        &self,
        account: Address,
        block: &Block,
    ) -> Result<Vec<(u32, CodeIdentity)>> {
        let hash = block.header.hash();
        let mut timeline = vec![(
            0,
            self.code_identity(account, StatePoint::end(block.header.parent_hash()))?,
        )];
        // Every index at which something that decides the identity could have
        // changed. Asking at one where nothing did costs a lookup.
        let proxy_slots: BTreeSet<U256> = identity::proxy_slots()
            .iter()
            .map(|(_, slot)| *slot)
            .chain(self.rules().slots())
            .collect();
        let mut asked: BTreeSet<u32> = BTreeSet::new();
        loop {
            let mut decides: BTreeSet<Address> = BTreeSet::new();
            for (_, identity) in &timeline {
                match identity.delegate {
                    Delegate::To(target) => {
                        decides.insert(target.address);
                    }
                    Delegate::Unresolved { ask, .. } => {
                        decides.insert(ask);
                    }
                    Delegate::None => {}
                }
            }
            let next: BTreeSet<u32> = block
                .input
                .change_list()
                .accounts()
                .iter()
                .filter(|changed| changed.address == account || decides.contains(&changed.address))
                .flat_map(|changed| {
                    let own = changed.address == account;
                    let slots = changed
                        .storage_changes
                        .iter()
                        .filter(|slot| !own || proxy_slots.contains(&slot.slot))
                        .flat_map(|slot| &slot.changes)
                        .map(|change| change.block_access_index.0);
                    let codes = changed
                        .code_changes
                        .iter()
                        .map(|change| change.block_access_index.0);
                    slots.chain(codes).collect::<Vec<_>>()
                })
                .filter_map(|idx| u32::try_from(idx).ok())
                .filter(|idx| !asked.contains(idx))
                .collect();
            if next.is_empty() {
                break;
            }
            for idx in next {
                asked.insert(idx);
                let at = StatePoint {
                    block: hash,
                    after: idx,
                };
                timeline.push((idx, self.code_identity(account, at)?));
            }
        }
        timeline.sort_by_key(|(idx, _)| *idx);
        // A change at index 0 is what the block starts with.
        let mut steps: Vec<(u32, CodeIdentity)> = Vec::new();
        for (idx, identity) in timeline {
            match steps.last_mut() {
                Some((_, last)) if *last == identity => {}
                Some((at, last)) if *at == idx => *last = identity,
                _ => steps.push((idx, identity)),
            }
        }
        Ok(steps)
    }

    /// The verified source of the code with this hash, which `address` has.
    pub fn source(&self, address: Address, code_hash: B256) -> Result<Option<Arc<Source>>> {
        let asked = (address, code_hash);
        {
            let memory = self.memory();
            if let Some(known) = memory.sources.get(&code_hash) {
                return Ok(Some(known.clone()));
            }
            let recent = |asked: &Instant| asked.elapsed() < NO_SOURCE;
            if memory.unverified.get(&asked).is_some_and(recent) {
                return Ok(None);
            }
        }
        let kept = self
            .store
            .as_ref()
            .and_then(|store| store.source(code_hash))
            .and_then(|kept| Source::read(&kept, code_hash));
        let source = match kept {
            Some(source) => Some(source),
            None => {
                let body = self
                    .sources
                    .fetch(self.network.chain_id(), address, code_hash)?;
                let read = body.as_ref().and_then(|body| Source::read(body, code_hash));
                if let (Some(store), Some(body), Some(_)) = (&self.store, &body, &read) {
                    store.keep_source(code_hash, body);
                }
                read
            }
        }
        .map(Arc::new);
        let mut memory = self.memory();
        match &source {
            Some(source) => remember(&mut memory.sources, SOURCES, code_hash, source.clone()),
            None => remember(&mut memory.unverified, HEADERS, asked, Instant::now()),
        }
        Ok(source)
    }

    /// The address an ENS name points to at the end of block `at`, as the backend says.
    /// Two calls are run by the node and nothing here can check them, so
    /// whoever prints the address says that.
    pub fn resolve_name(&self, name: &str, at: B256) -> Result<Option<Address>> {
        let node = name
            .rsplit('.')
            .filter(|label| !label.is_empty())
            .fold(B256::ZERO, |node, label| {
                keccak256([node.0, keccak256(label).0].concat())
            });
        let from = self.backend.capabilities().name;
        let ask = |to: Address, selector: [u8; 4]| -> Result<Option<Address>> {
            let data = [&selector[..], node.as_slice()].concat();
            let kept = self
                .store
                .as_ref()
                .and_then(|store| store.call(Some(&from), to, &data, at));
            let result = match kept {
                Some(result) => result,
                None => {
                    let result = self.backend.call(to, &data, at)?;
                    if let Some(store) = &self.store {
                        store.keep_call(&from, to, &data, at, &result);
                    }
                    result
                }
            };
            Ok(U256::try_from_be_slice(&result).and_then(identity::as_address))
        };
        match ask(ENS, hex!("0178b8bf"))? {
            Some(resolver) => ask(resolver, hex!("3b3b57de")),
            None => Ok(None),
        }
    }
}

/// Keeps something in memory that can be fetched or proven again. When there
/// is no room, everything of its kind goes.
fn remember<K: Eq + Hash, V>(known: &mut HashMap<K, V>, most: usize, key: K, value: V) {
    if known.len() >= most {
        known.clear();
    }
    known.insert(key, value);
}

/// An answer, or `None` when the backend does not have it. An unreachable
/// backend and a failed check are still errors.
fn present<T>(read: Result<T>) -> Result<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(StateError::Backend(BackendError::NotFound(_))) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Runs `work` for each item on a few threads, and gives the results in the
/// order of the items.
pub fn in_parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if items.len() < 2 {
        return items.iter().map(work).collect();
    }
    let mut results = Vec::with_capacity(items.len());
    for some in items.chunks(PARALLEL) {
        thread::scope(|scope| {
            let running: Vec<_> = some.iter().map(|item| scope.spawn(|| work(item))).collect();
            for thread in running {
                match thread.join() {
                    Ok(result) => results.push(result),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
        });
    }
    results
}
