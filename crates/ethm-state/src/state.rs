//! Checked chain data: the only reader of a backend.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes, KECCAK256_EMPTY, U256, address, hex, keccak256};
use ethm_core::{
    BlockError, BlockInput, Header, NeedSet, Prestate, ValueGrade, VerifyError,
    verify::{self, AccountState},
    wire,
};

use crate::{
    backend::{BackendError, BlockId, Capabilities, ServedBlock, StateBackend},
    identity::{self, CodeIdentity, Delegate, ProxyPattern, Target},
    journal::{Field, Journal},
    network::Network,
    source::{Source, SourceRepo},
    store::Store,
    trust::{HeadTrust, TrustedHead},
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
/// The disk a network's served bytes may take.
const DISK: u64 = 1 << 30;
/// How long "no verified source" is believed. Somebody may be about to
/// verify the contract.
const NO_SOURCE: Duration = Duration::from_secs(300);
/// How often to ask for a new signed head.
const POLL: Duration = Duration::from_secs(2);

/// The ENS registry, on every network that has one.
const ENS: Address = address!("00000000000C2E074eC69A0dFb2997BA6C7d2e1e");

/// A point in a chain: after everything up to block access index `after` of
/// a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// Why the trusted source did not answer, when it should have.
    pub problem: Option<String>,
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
    /// Blocks the trusted chain was seen to hold.
    trusted: HashSet<B256>,
    /// By hash and whether the header was trusted then.
    blocks: VecDeque<((B256, bool), Arc<Block>)>,
    journal: Journal,
    accounts: HashMap<(B256, Address), AccountState>,
    slots: HashMap<(B256, Address, U256), U256>,
    codes: HashMap<B256, Bytes>,
    sources: HashMap<B256, (Option<Arc<Source>>, Instant)>,
    head: Option<HeadView>,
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
        let store = backend.capabilities().live.then_some(store);
        if let Some(store) = &store {
            store.trim(DISK);
        }
        Self {
            network,
            backend,
            trust,
            sources,
            store,
            memory: Mutex::default(),
        }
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
    /// does not answer, the head is what the backend says and is not
    /// trusted.
    pub fn head(&self) -> Result<HeadView> {
        let (anchor, problem) = match self.trust.anchor() {
            Ok(anchor) => (anchor, None),
            Err(error) => (None, Some(error.to_string())),
        };
        let Some(anchor) = anchor else {
            return Ok(HeadView {
                latest: self.served(BlockId::Latest)?,
                finalized: self.served(BlockId::Finalized)?,
                trusted: false,
                problem,
            });
        };
        if let Some(known) = &self.memory().head
            && known.latest.hash() == anchor.latest
            && known.finalized.hash() == anchor.finalized
        {
            return Ok(known.clone());
        }
        let finalized = self.header(anchor.finalized)?;
        let latest = match self.header(anchor.latest) {
            Ok(latest) => latest,
            // A committee signs for a block some seconds before every node
            // has it, and since Gloas it can sign for one whose payload is
            // never published. The last head that was served stands.
            Err(error) if error.is_missing() => {
                return Ok(self.memory().head.clone().unwrap_or(HeadView {
                    latest: finalized.clone(),
                    finalized,
                    trusted: true,
                    problem: None,
                }));
            }
            Err(error) => return Err(error),
        };
        let view = HeadView {
            latest,
            finalized,
            trusted: true,
            problem: None,
        };
        let mut memory = self.memory();
        for header in [&view.latest, &view.finalized] {
            memory.trusted.insert(header.hash());
            memory.trusted.insert(header.parent_hash());
        }
        memory.head = Some(view.clone());
        Ok(view)
    }

    /// Waits until the head is another block than `after`, for at most
    /// `wait`.
    pub fn wait_head(&self, after: B256, wait: Duration) -> Result<HeadView> {
        let until = Instant::now() + wait;
        loop {
            let head = self.head()?;
            let left = until.saturating_duration_since(Instant::now());
            if head.latest.hash() != after || left.is_zero() {
                return Ok(head);
            }
            if head.trusted && self.store.is_some() {
                // The node is ahead of the committee, so its own head says
                // nothing.
                thread::sleep(left.min(POLL));
            } else {
                self.backend.subscribe(after, left)?;
            }
        }
    }

    /// Checks a header against its hash and takes it, unless it is after the
    /// fork and commits to no Change List.
    fn admit(&self, rlp: &Bytes, hash: B256) -> Result<Header> {
        let header = verify::header(rlp, hash)?;
        if self.network.misses_commitment(&header) {
            return Err(StateError::NoCommitment {
                number: header.number(),
                network: self.network,
            });
        }
        self.memory().headers.insert(hash, header.clone());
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
        let known = self.memory().trusted.contains(&header.hash());
        if known || self.is_ancestor(header, &head)? {
            let mut memory = self.memory();
            memory.trusted.insert(header.hash());
            // A header names its parent.
            memory.trusted.insert(header.parent_hash());
            return Ok(true);
        }
        Ok(false)
    }

    fn is_ancestor(&self, header: &Header, head: &HeadView) -> Result<bool> {
        let mut from = if header.number() <= head.finalized.number() {
            head.finalized.clone()
        } else {
            head.latest.clone()
        };
        let number = header.number();
        let verdict = |found: B256| {
            if found == header.hash() {
                Ok(true)
            } else {
                Err(StateError::NotCanonical {
                    number,
                    hash: header.hash(),
                })
            }
        };
        if number > from.number() {
            return Ok(false);
        }
        if from.number() - number <= WALK {
            while from.number() > number {
                let parent = from.parent_hash();
                if from.number() - 1 == number {
                    return verdict(parent);
                }
                from = self.header(parent)?;
            }
            return verdict(from.hash());
        }
        for _ in 0..HOPS {
            let target = number.max(from.number().saturating_sub(HISTORY_BLOCKS));
            let slot = U256::from(target % HISTORY_BLOCKS);
            let found = match self.slots(HISTORY, &[slot], StatePoint::end(from.hash())) {
                Ok(values) => B256::from(values[0]),
                // The node keeps no state that old, so there is no proof.
                Err(error) if error.is_missing() => return Ok(false),
                Err(error) => return Err(error),
            };
            if found.is_zero() {
                return Ok(false);
            }
            if target == number {
                return verdict(found);
            }
            from = self.header(found)?;
        }
        Ok(false)
    }

    /// Whether the chain has this block now. A block that was dropped by a
    /// reorg is not on it.
    pub fn is_canonical(&self, number: u64, hash: B256) -> Result<bool> {
        let head = self.head()?;
        if self.memory().trusted.contains(&hash) && number <= head.finalized.number() {
            return Ok(true);
        }
        match self.find(BlockId::Number(number)) {
            Ok(header) => Ok(header.hash() == hash),
            Err(error) if error.is_missing() => Ok(false),
            Err(error) => Err(error),
        }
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

    /// The block a transaction is in, and its index there.
    pub fn transaction(&self, hash: B256) -> Result<(Arc<Block>, u32)> {
        let block = self.block(self.backend.block_of(hash)?)?;
        let index = block
            .transactions
            .iter()
            .position(|transaction| *transaction == hash)
            .ok_or_else(|| StateError::Other {
                asked: format!("the block of transaction {hash}"),
                served: format!("block {}, which does not hold it", block.header.number()),
            })?;
        Ok((block, index as u32))
    }

    // --- State at a point ---

    /// What the block itself wrote to a place, up to and with `after`.
    fn written(&self, block: &Block, account: Address, field: Field, after: u32) -> Option<U256> {
        let mut journal = Journal::new();
        journal.advance(
            block.header.number(),
            block.header.hash(),
            block.header.parent_hash(),
            block.input.change_list(),
        );
        journal.value(account, field, block.header.hash(), after)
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
            let block = self.block(at.block)?;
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
            let block = self.block(at.block)?;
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
                    .then(|| self.block(at.block))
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
        self.memory().codes.insert(hash, code.clone());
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
        let target = |pattern, address, beacon| -> Result<Delegate> {
            Ok(Delegate::To(Target {
                pattern,
                address,
                code_hash: self.code_hash(address, at)?,
                beacon,
            }))
        };
        if let Some((pattern, address)) = identity::in_code(&self.code(account, at)?) {
            return Ok(identity(target(pattern, address, None)?));
        }
        let named = identity::proxy_slots();
        let mut slots: Vec<U256> = named.iter().map(|(_, slot)| *slot).collect();
        let safe = identity::is_safe_proxy(code_hash);
        if safe {
            slots.push(U256::ZERO);
        }
        let values = self.slots(account, &slots, at)?;
        for ((pattern, _), value) in named.iter().zip(&values) {
            let Some(address) = identity::as_address(*value) else {
                continue;
            };
            return Ok(identity(match pattern {
                ProxyPattern::Beacon => match self.ask_beacon(address, at)? {
                    Some(implementation) => {
                        target(ProxyPattern::Beacon, implementation, Some(address))?
                    }
                    None => Delegate::Unresolved {
                        pattern: ProxyPattern::Beacon,
                        ask: address,
                    },
                },
                pattern => target(*pattern, address, None)?,
            }));
        }
        if safe && let Some(address) = values.last().copied().and_then(identity::as_address) {
            return Ok(identity(target(ProxyPattern::Safe, address, None)?));
        }
        Ok(identity(Delegate::None))
    }

    /// The implementation a beacon names, read from the slot its own
    /// compiled layout has for it.
    fn ask_beacon(&self, beacon: Address, at: StatePoint) -> Result<Option<Address>> {
        let code_hash = self.code_hash(beacon, at)?;
        let source = present(self.source(beacon, code_hash))?.flatten();
        let slot = source
            .as_ref()
            .and_then(|source| source.storage_layout.as_ref())
            .and_then(identity::beacon_slot);
        let Some(slot) = slot else {
            return Ok(None);
        };
        Ok(identity::as_address(self.slots(beacon, &[slot], at)?[0]))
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
            .chain([U256::ZERO])
            .collect();
        let mut asked: BTreeSet<u32> = BTreeSet::new();
        loop {
            let mut decides: BTreeSet<Address> = BTreeSet::new();
            for (_, identity) in &timeline {
                match identity.delegate {
                    Delegate::To(target) => {
                        decides.insert(target.address);
                        decides.extend(target.beacon);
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
        if let Some((known, asked)) = self.memory().sources.get(&code_hash)
            && (known.is_some() || asked.elapsed() < NO_SOURCE)
        {
            return Ok(known.clone());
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
        self.memory()
            .sources
            .insert(code_hash, (source.clone(), Instant::now()));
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
        let ask = |to: Address, selector: [u8; 4]| -> Result<Option<Address>> {
            let data = [&selector[..], node.as_slice()].concat();
            let kept = self.store.as_ref().and_then(|s| s.call(to, &data, at));
            let result = match kept {
                Some(result) => result,
                None => {
                    let result = self.backend.call(to, &data, at)?;
                    if let Some(store) = &self.store {
                        store.keep_call(to, &data, at, &result);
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
