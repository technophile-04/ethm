//! Checked chain data: the only reader of a backend.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    hash::Hash,
    ops::Deref,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::{Duration, Instant},
};

use alloy_consensus::{TxEnvelope, transaction::SignerRecoverable};
use alloy_eips::{Decodable2718, eip7928::AccountChanges};
use alloy_primitives::{
    Address, B256, BloomInput, Bytes, KECCAK256_EMPTY, U256, address, hex, keccak256,
};
use ethm_core::{
    BlockError, BlockInput, ChangeList, Header, NeedSet, Prestate, ValueGrade, VerifyError,
    verify::{self, AccountState},
    wire,
};
use serde::{Deserialize, Serialize};

use crate::{
    backend::{AccountPart, BackendError, BlockId, Capabilities, ServedBlock, StateBackend, Want},
    dev_node::is_dev_node,
    identity::{self, CodeIdentity, Delegate, DelegationRules, ProxyPattern, Target},
    journal::Field,
    known::{Joining, Known},
    network::Network,
    reader::StateReader,
    source::{Fetched, Source, SourceRepo},
    store::Store,
    trust::{HeadTrust, RpcUntrusted, TrustError, TrustedHead},
};

/// The contract of EIP-2935 that keeps the hashes of the last 8,191 blocks.
const HISTORY: Address = address!("0000F90827F1C53a10cb7A02335B175320002935");
const HISTORY_BLOCKS: u64 = 8_191;
/// How many parents to walk before a history proof is cheaper.
const WALK: u64 = 8;
/// How many times to go back 8,191 blocks: about four and a half days.
const HOPS: usize = 4;
/// How far behind the head every node has the state at hand.
const AT_HAND: u64 = 8;
/// How far behind the head state is waited for as long as it takes: the 32
/// blocks of a `tail`, the state before the first of them, and some more for
/// the blocks that come while it is read.
const IN_REACH: u64 = 40;
/// How long a node that did not have some old state is not asked for more of
/// it. One command asks for the same block many times, and the next command
/// may reach another machine behind the same name.
const REFUSED: Duration = Duration::from_secs(10);
/// How long a node that is no dev node is not asked again what it is. One
/// that is a dev node is asked with every question.
const NO_DEV_NODE: Duration = Duration::from_secs(60);
/// Slots per proof request. Nodes refuse very long ones.
const SLOTS_PER_PROOF: usize = 100;
/// Requests at one time to one node.
const PARALLEL: usize = 6;
/// Decoded blocks in memory, and Change Lists.
const BLOCKS: usize = 64;
/// Change Lists to ask for at one time. They fit in memory together.
const LISTS: usize = 48;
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
/// How often to ask for a new signed head, and how long a node's own word for
/// the head is taken.
const POLL: Duration = Duration::from_secs(2);

/// The most characters of what a dev node calls itself.
const CLIENT: usize = 40;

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

    /// Whether it is missing because there is no Change List to have, of any
    /// block of this node or of one whose header commits to none.
    pub fn is_no_change_list(&self) -> bool {
        matches!(self, Self::Backend(BackendError::NoChangeList(_)))
    }

    /// Whether it is missing because it is state from too long ago for this
    /// node. Another node can have it.
    pub fn is_too_old(&self) -> bool {
        matches!(self, Self::Backend(BackendError::TooOld(_)))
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
    /// The block to start from to reach `number`: the final one when headers
    /// alone lead there. Further back it takes a proof, and every node has
    /// the state of the newest block to make it from.
    fn last_before(&self, number: u64) -> &Header {
        let finalized = self.finalized.number();
        if (finalized.saturating_sub(WALK)..=finalized).contains(&number) {
            &self.finalized
        } else {
            &self.latest
        }
    }
}

/// A header and what its block changed, checked against each other. That is
/// all it takes to know that a block did not touch something.
#[derive(Clone, Debug)]
pub struct Listed {
    /// The header.
    pub header: Header,
    /// What the block changed.
    pub change_list: ChangeList,
    /// Whether the header commits to the Change List.
    pub committed: bool,
    /// Whether the header is on the trusted chain.
    pub trusted: bool,
}

impl Listed {
    /// What the block changed of an account, or `None` when the block does
    /// not list it.
    pub fn of(&self, account: Address) -> Option<&AccountChanges> {
        let mut accounts = self.change_list.accounts().iter();
        accounts.find(|changed| changed.address == account)
    }

    /// Whether the whole block can say more of an account: it changed the
    /// account, or the header does not rule out a log of it. A bloom filter
    /// is wrong only by saying yes.
    pub fn may_concern(&self, account: Address) -> bool {
        let changed = self.of(account).is_some_and(|changed| {
            !changed.storage_changes.is_empty()
                || !changed.balance_changes.is_empty()
                || !changed.nonce_changes.is_empty()
                || !changed.code_changes.is_empty()
        });
        let logs = &self.header.fields().logs_bloom;
        changed || logs.contains_input(BloomInput::Raw(account.as_slice()))
    }
}

/// One block whose parts were all checked against its header.
#[derive(Clone, Debug)]
pub struct Block {
    /// The header and the Change List.
    pub listed: Listed,
    /// What to decode.
    pub input: BlockInput,
    /// The hash of each transaction, in block order.
    pub transactions: Vec<B256>,
}

impl Deref for Block {
    type Target = Listed;

    fn deref(&self) -> &Listed {
        &self.listed
    }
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
    /// Change Lists that a header commits to, by block.
    lists: VecDeque<(B256, ChangeList)>,
    /// By hash and whether the header was trusted then.
    blocks: VecDeque<((B256, bool), Arc<Block>)>,
    known: Known,
    codes: HashMap<B256, Bytes>,
    sources: HashMap<B256, Arc<Source>>,
    /// When an account was last found to have no verified source. Another
    /// account with the same code can have one.
    unverified: HashMap<(Address, B256), Instant>,
    /// What a repository says of accounts whose code hash was not known when
    /// it was asked. Whoever needs it first waits for it here.
    ahead: HashMap<Address, Arc<OnceLock<Option<Fetched>>>>,
    /// Held by whoever asks for the source of a contract, so that one who
    /// needs it at the same time waits and asks for nothing.
    asking: HashMap<Address, Arc<Mutex<()>>>,
    /// The last trusted head whose blocks were served.
    head: Option<HeadView>,
    /// The signed heads since that one, which were not.
    unserved: Vec<B256>,
    /// The head by a live node's own word, and when it said so.
    said: Option<(Instant, HeadView)>,
    /// The blocks whose state the backend did not have, when it said so, and
    /// what it said.
    too_old: HashMap<B256, (Instant, String)>,
    /// What the node was when it was last asked.
    node: Option<(Instant, Node)>,
    /// The number of the look at the node that `node` is from. What was asked
    /// for before it is not put in here after it.
    look: u64,
    /// How many looks were started.
    looks: u64,
}

/// What a node says it is.
#[derive(Clone)]
enum Node {
    /// A local simulator, by its own name.
    Dev(String),
    /// Anything else. All it says of state is held against a proof.
    Real,
}

/// A block whose state a node may no longer have at hand.
struct OldState {
    block: B256,
    number: u64,
    /// How many blocks came since.
    behind: u64,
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
    /// Whether state is taken without a proof when the node is a dev node.
    /// Only [`untrusted`](Self::untrusted) sets it.
    takes_word: bool,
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
            store,
            memory: Mutex::default(),
            takes_word: false,
        }
    }

    /// Reads `network` from `backend` for a reader who chose to trust no head.
    ///
    /// Nothing read here is ever graded `chain`. Everything is checked as with
    /// [`new`](Self::new), but for one thing: a node that says it is a dev
    /// node cannot prove the state it made itself, so its word is taken for
    /// it. There is no way to have that and a trusted head, see ADR 0014.
    pub fn untrusted(
        network: Network,
        backend: Arc<dyn StateBackend>,
        sources: Arc<dyn SourceRepo>,
        store: Store,
    ) -> Self {
        Self {
            takes_word: true,
            ..Self::new(network, backend, Arc::new(RpcUntrusted), sources, store)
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

    /// Whether a request takes a round trip to somebody else's machine.
    fn is_live(&self) -> bool {
        self.store.is_some()
    }

    /// Never held while waiting for a backend.
    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // --- Dev nodes ---

    /// Says that a new question starts.
    ///
    /// A dev node can change its state with no new block, and another node can
    /// have taken its place. So what it said is good for one question, and
    /// what it is is asked again. For any other node this does nothing.
    pub fn begin(&self) {
        if !self.takes_word {
            return;
        }
        let mut memory = self.memory();
        if let Some((at, Node::Real)) = &memory.node
            && at.elapsed() < NO_DEV_NODE
        {
            return;
        }
        memory.looks += 1;
        let look = memory.looks;
        drop(memory);
        let node = self.ask_what_it_is();
        let is_dev = |node: Option<&Node>| matches!(node, Some(Node::Dev(_)));
        let mut memory = self.memory();
        // Another question looked later, and its answer came sooner.
        if memory.look > look {
            return;
        }
        // Also when it is a dev node no more: its word is no proof for the
        // node that is there now.
        let before = memory.node.as_ref().map(|(_, node)| node);
        if is_dev(node.as_ref()) || is_dev(before) {
            memory.known = Known::default();
            memory.said = None;
            memory.too_old.clear();
        }
        memory.look = look;
        memory.node = node.map(|node| (Instant::now(), node));
    }

    /// `None` when the node did not answer. Nothing follows from that, so its
    /// state needs a proof.
    fn ask_what_it_is(&self) -> Option<Node> {
        match self.backend.client() {
            Ok(client) if is_dev_node(&client) => {
                Some(Node::Dev(client.chars().take(CLIENT).collect()))
            }
            Err(BackendError::Unreachable { .. }) => None,
            Ok(_) | Err(_) => Some(Node::Real),
        }
    }

    /// The name of the dev node this reads, when its word is taken for its
    /// state. This is the one place that decides that.
    fn dev_node(&self) -> Option<String> {
        if !self.takes_word {
            return None;
        }
        let known = self.memory().node.clone();
        let node = known.map(|(_, node)| node).or_else(|| {
            let node = self.ask_what_it_is()?;
            let mut memory = self.memory();
            let (_, node) = memory.node.get_or_insert((Instant::now(), node));
            Some(node.clone())
        });
        match node? {
            Node::Dev(client) => Some(client),
            Node::Real => None,
        }
    }

    /// Whether the state read here is a dev node's own word. It can then
    /// change with no new block.
    pub fn is_dev_node(&self) -> bool {
        self.dev_node().is_some()
    }

    /// The look that found a dev node, for what is asked of it now.
    fn dev_look(&self) -> Option<u64> {
        self.dev_node()?;
        let memory = self.memory();
        matches!(memory.node, Some((_, Node::Dev(_)))).then_some(memory.look)
    }

    /// An account and some of its slots, by a dev node's word.
    fn told(&self, account: Address, slots: &[U256], at: B256, look: u64) -> Result<Told> {
        let wants = unproven(account, slots, at);
        let mut told = Vec::with_capacity(wants.len());
        for (want, served) in wants.iter().zip(self.ask(&wants)) {
            if let Want::Unproven { part, .. } = want {
                told.push(self.take_unproven(account, *part, at, &served?, look)?);
            }
        }
        let values = told.split_off(3).into_iter().map(|(_, value)| value);
        let slots = slots.iter().copied().zip(values).collect();
        let fields = told.try_into().expect("an account has three fields");
        Ok((fields, slots))
    }

    /// Keeps what a dev node said, until the next question. When that has
    /// started since `look`, it is only given back: another node can be there
    /// now, and nothing would ask it for a proof.
    fn take_unproven(
        &self,
        account: Address,
        part: AccountPart,
        at: B256,
        served: &Bytes,
        look: u64,
    ) -> Result<(Field, U256)> {
        let field = match part {
            AccountPart::Balance => Field::Balance,
            AccountPart::Nonce => Field::Nonce,
            AccountPart::Code => Field::CodeHash,
            AccountPart::Slot(slot) => Field::Slot(slot),
        };
        let value = if part == AccountPart::Code {
            let hash = keccak256(served);
            self.take_code(hash, account, served)?;
            hash.into()
        } else {
            U256::try_from_be_slice(served).ok_or_else(|| StateError::Other {
                asked: format!("one word of {account}"),
                served: format!("{} bytes", served.len()),
            })?
        };
        let mut memory = self.memory();
        if memory.look == look {
            memory.known.prove(account, field, at, value);
        }
        Ok((field, value))
    }

    /// Finds out whether a dev node has the Change List of a block whose
    /// header commits to none. Most have none at all, and the receipts of a
    /// forked block are much to ask for to learn that.
    fn has_list(&self, header: &Header) -> Result<()> {
        if header.change_list_hash().is_some() || !self.is_dev_node() {
            return Ok(());
        }
        match self.backend.change_list(header.hash()) {
            Err(BackendError::NotFound(_)) => Err(BackendError::NoChangeList(format!(
                "{} does not serve Change Lists (EIP-7928): it has none of block {}",
                self.backend.capabilities().name,
                header.number()
            ))
            .into()),
            Err(error) => Err(error.into()),
            Ok(_) => Ok(()),
        }
    }

    // --- Asking for several things at once ---

    /// What the backend says to each of `wants`: one answer for each, in
    /// their order, also when it left some out. Nothing follows from one it
    /// left out, so that is a failed request and not a missing thing.
    ///
    /// State that is out of reach is waited for only as long as the backend
    /// has patience for, and what is not there is not asked for again soon.
    fn ask(&self, wants: &[Want]) -> Vec<Result<Bytes, BackendError>> {
        let Some(old) = self.old_state(wants) else {
            let mut answers = self.fetch(wants, None);
            for answer in &mut answers {
                // Every node has it, so another node is no better.
                if let Err(BackendError::TooOld(problem)) = answer {
                    *answer = Err(BackendError::NotFound(std::mem::take(problem)));
                }
            }
            return answers;
        };
        let known = self.memory().too_old.get(&old.block).cloned();
        if let Some((_, problem)) = known.filter(|(at, _)| at.elapsed() < REFUSED) {
            return vec![Err(BackendError::TooOld(problem)); wants.len()];
        }
        let OldState { number, behind, .. } = old;
        let patience = (behind > IN_REACH).then(|| self.backend.patience());
        let mut answers = self.fetch(wants, patience.flatten());
        let state = format!("the state at block {number}, {behind} blocks behind the head");
        let mut refused = None;
        for answer in &mut answers {
            if let Err(BackendError::TooOld(problem)) = answer {
                *problem = format!("{state}: {problem}");
                refused.get_or_insert_with(|| problem.clone());
            }
        }
        if let Some(problem) = refused {
            let mut memory = self.memory();
            remember(
                &mut memory.too_old,
                BLOCKS,
                old.block,
                (Instant::now(), problem),
            );
        }
        answers
    }

    /// The old state that `wants` are about. All of them are about one block
    /// when one is.
    fn old_state(&self, wants: &[Want]) -> Option<OldState> {
        if !self.is_live() {
            return None;
        }
        let block = wants.iter().find_map(|want| match want {
            Want::Proof { at, .. } | Want::Code { at, .. } | Want::Unproven { at, .. } => Some(*at),
            Want::Header(_) | Want::ChangeList(_) => None,
        })?;
        // What checks a proof needs this header too.
        let number = self.header(block).ok()?.number();
        // Whoever names a block by its hash has not asked for the head yet.
        let behind = self.behind(number).or_else(|| {
            self.head().ok()?;
            self.behind(number)
        })?;
        (behind > AT_HAND).then_some(OldState {
            block,
            number,
            behind,
        })
    }

    /// How far a block is below the last head that was seen here.
    fn behind(&self, number: u64) -> Option<u64> {
        let memory = self.memory();
        let heads = [
            memory.head.as_ref(),
            memory.said.as_ref().map(|(_, head)| head),
        ];
        let head = heads.into_iter().flatten().map(|it| it.latest.number());
        Some(head.max()?.saturating_sub(number))
    }

    /// Whether every node can prove the state of a block, for it is one of
    /// the newest.
    pub fn is_at_hand(&self, block: &Header) -> bool {
        let behind = self.behind(block.number());
        behind.is_some_and(|behind| behind <= AT_HAND)
    }

    fn fetch(
        &self,
        wants: &[Want],
        patience: Option<Duration>,
    ) -> Vec<Result<Bytes, BackendError>> {
        let mut answers = self.backend.fetch_batch(wants, patience);
        answers.resize_with(wants.len(), || {
            Err(BackendError::Unreachable {
                endpoint: self.backend.capabilities().name,
                problem: "left out an answer of a batch".into(),
            })
        });
        answers
    }

    /// Makes sure that each of `wants` is known here, asking for all that are
    /// not in one go. There is one result for each, in their order, and it
    /// says why one of them is not.
    ///
    /// This is only sooner. Everything is checked as it is when it is asked
    /// for by itself, and the readers below find it where they look first.
    fn gather(&self, wants: &[Want]) -> Vec<Result<()>> {
        let Some(look) = self.dev_look() else {
            return self.gather_each(wants, 0);
        };
        let parts: Vec<Vec<Want>> = wants.iter().map(without_proof).collect();
        let mut found = self.gather_each(&parts.concat(), look).into_iter();
        let mut all = |parts: &Vec<Want>| {
            // Each takes its own results, also after one that is an error.
            let results: Vec<Result<()>> = found.by_ref().take(parts.len()).collect();
            results.into_iter().collect()
        };
        parts.iter().map(&mut all).collect()
    }

    /// `look` is the one that found a dev node, for what is not proven.
    fn gather_each(&self, wants: &[Want], look: u64) -> Vec<Result<()>> {
        let mut found: Vec<Option<Result<()>>> = wants
            .iter()
            .map(|want| self.recalls(want).then_some(Ok(())))
            .collect();
        let missing: Vec<Want> = wants
            .iter()
            .zip(&found)
            .filter(|(_, found)| found.is_none())
            .map(|(want, _)| self.unknown(want))
            .collect();
        if missing.is_empty() {
            return wants.iter().map(|_| Ok(())).collect();
        }
        let served = self.ask(&missing);
        let served: Vec<(Want, Result<Bytes, BackendError>)> =
            missing.into_iter().zip(served).collect();
        // Code is held against a hash that a proof in the same batch gives.
        let is_code = |want: &Want| matches!(want, Want::Code { .. });
        let mut taken = in_parallel(&served, |(want, served)| {
            (!is_code(want)).then(|| self.take(want, served.clone()?, look))
        });
        for (taken, (want, served)) in taken.iter_mut().zip(&served) {
            if taken.is_none() {
                *taken = Some(
                    served
                        .clone()
                        .map_err(StateError::from)
                        .and_then(|code| self.take(want, code, look)),
                );
            }
        }
        let mut taken = taken.into_iter().flatten();
        for found in found.iter_mut().filter(|found| found.is_none()) {
            *found = taken.next();
        }
        found.into_iter().flatten().collect()
    }

    /// What of `want` is not known. A backend that has a part of a proof may
    /// not have the rest, and the rest is not needed.
    fn unknown(&self, want: &Want) -> Want {
        let mut want = want.clone();
        if let Want::Proof { account, slots, at } = &mut want {
            let memory = self.memory();
            let value = |slot| {
                memory
                    .known
                    .value(*account, Field::Slot(slot), *at, u32::MAX)
            };
            slots.retain(|slot| value(*slot).is_none());
        }
        want
    }

    /// Whether something is in memory, or on disk and still passes its
    /// check. Then it is in memory after this.
    fn recalls(&self, want: &Want) -> bool {
        match want {
            Want::Header(BlockId::Hash(hash)) => self.known_header(*hash).is_some(),
            // Which block that is changes.
            Want::Header(_) => false,
            Want::ChangeList(hash) => self.known_list(*hash).is_some(),
            Want::Proof { account, slots, at } => {
                self.are_known(*account, slots, *at)
                    || self.kept_proof(*account, slots, *at).is_some()
            }
            Want::Code { holder, at } => {
                let hash = self.known_code_hash(*holder, *at);
                hash.is_some_and(|hash| self.known_code(hash).is_some())
            }
            Want::Unproven { account, part, at } => {
                let known = |field| self.memory().known.value(*account, field, *at, u32::MAX);
                match part {
                    AccountPart::Balance => known(Field::Balance).is_some(),
                    AccountPart::Nonce => known(Field::Nonce).is_some(),
                    AccountPart::Slot(slot) => known(Field::Slot(*slot)).is_some(),
                    AccountPart::Code => {
                        let hash = known(Field::CodeHash).map(B256::from);
                        hash.is_some_and(|hash| self.known_code(hash).is_some())
                    }
                }
            }
        }
    }

    /// Checks one answer and keeps it.
    fn take(&self, want: &Want, served: Bytes, look: u64) -> Result<()> {
        match want {
            Want::Header(BlockId::Hash(hash)) => self.take_header(*hash, &served).map(drop),
            Want::Header(_) => self.take_header(keccak256(&served), &served).map(drop),
            Want::ChangeList(hash) => self.take_list(&self.header(*hash)?, &served).map(drop),
            Want::Proof { account, slots, at } => {
                self.take_proof(*account, slots, *at, &served).map(drop)
            }
            Want::Code { holder, at } => match self.known_code_hash(*holder, *at) {
                Some(hash) if self.known_code(hash).is_some() => Ok(()),
                Some(hash) => self.take_code(hash, *holder, &served),
                None => {
                    Err(BackendError::NotFound(format!("a proof of the code of {holder}")).into())
                }
            },
            Want::Unproven { account, part, at } => self
                .take_unproven(*account, *part, *at, &served, look)
                .map(drop),
        }
    }

    /// Asks for an account with some slots, and for its code, in one go. A
    /// proof that was refused, or a node that is away, is told here. Whatever
    /// else is missing is found out when it is read.
    fn look_ahead(&self, account: Address, slots: Vec<U256>, at: StatePoint) -> Result<()> {
        let at = self.state_before(at)?;
        let proof = Want::Proof { account, slots, at };
        let code = Want::Code {
            holder: account,
            at,
        };
        let mut found = self.gather(&[proof, code]);
        present(found.swap_remove(0)).map(drop)
    }

    /// Asks for all of these places in one go. A problem comes back when one
    /// of them is read.
    pub(crate) fn fetch_ahead(&self, places: BTreeMap<Address, Vec<U256>>, at: StatePoint) {
        if let Ok(at) = self.state_before(at) {
            let proofs = places
                .iter()
                .flat_map(|(account, slots)| proofs(*account, slots, at));
            self.gather(&proofs.collect::<Vec<_>>());
        }
    }

    /// Asks for the headers from block number `first` to right before `last`
    /// in one go, by number. The reader walks from parent to parent, so one
    /// of another chain is never used.
    fn fetch_headers(&self, first: u64, last: &Header) {
        let mut from = last.clone();
        while from.number() > first
            && let Some(parent) = self.known_header(from.parent_hash())
        {
            from = parent;
        }
        let numbers = (first..from.number()).rev();
        let wants: Vec<Want> = numbers
            .map(|number| Want::Header(BlockId::Number(number)))
            .collect();
        // One is asked for by its hash.
        if wants.len() > 1 {
            self.gather(&wants);
        }
    }

    // --- Headers and trust ---

    /// The head as the trusted source sees it. When there is none, or it
    /// cannot be reached, the head is what the backend says and is not
    /// trusted. A source that served something forged is an error.
    pub fn head(&self) -> Result<HeadView> {
        let known = self.memory().head.clone();
        let anchor = if self.is_live() && known.is_none() {
            // The node mostly has the signed blocks as its own head, so on
            // the first look both are asked at the same time.
            thread::scope(|scope| {
                scope.spawn(|| self.said(None));
                self.trust.anchor()
            })
        } else {
            self.trust.anchor()
        };
        let anchor = match anchor {
            Ok(Some(anchor)) => anchor,
            Ok(None) => {
                let dev = self.dev_node();
                let problem =
                    dev.map(|client| format!("{client} is a dev node, and it proves no state"));
                return self.said(problem);
            }
            Err(TrustError::Backend(error)) => return self.said(Some(error.to_string())),
            Err(refused) => return Err(StateError::Trust(refused)),
        };
        if let Some(known) = &known
            && known.latest.hash() == anchor.latest
            && known.finalized.hash() == anchor.finalized
        {
            return Ok(known.clone());
        }
        let ids = [anchor.latest, anchor.finalized].map(BlockId::Hash);
        let mut found = self.gather(&ids.map(Want::Header));
        found.swap_remove(1)?;
        let finalized = self.header(anchor.finalized)?;
        if present(found.swap_remove(0))?.is_none() {
            return Ok(self.unserved_head(anchor.latest, finalized));
        }
        let latest = self.header(anchor.latest)?;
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

    /// The head by the backend's own word.
    fn said(&self, problem: Option<String>) -> Result<HeadView> {
        let (said, look) = {
            let memory = self.memory();
            (memory.said.clone(), memory.look)
        };
        // One command asks for the head many times.
        if let Some((_, head)) = said.filter(|(at, _)| at.elapsed() < POLL) {
            return Ok(HeadView { problem, ..head });
        }
        let ids = [BlockId::Latest, BlockId::Finalized];
        let mut heads = Vec::new();
        for rlp in self.ask(&ids.map(Want::Header)) {
            let rlp = rlp?;
            heads.push(self.take_header(keccak256(&rlp), &rlp)?);
        }
        let [latest, finalized] = <[Header; 2]>::try_from(heads).expect("each want has an answer");
        let head = HeadView {
            latest,
            finalized,
            trusted: false,
            problem,
        };
        if self.is_live() {
            let mut memory = self.memory();
            // As for state: an old head is not for the question after this.
            if memory.look == look {
                memory.said = Some((Instant::now(), head.clone()));
            }
        }
        Ok(head)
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
            if (head.trusted && self.is_live()) || latest.hash() != seen {
                // The node's own head says nothing: it is ahead of the
                // committee, or behind what was seen.
                thread::sleep(left.min(POLL));
            } else {
                self.backend.subscribe(seen, left)?;
                self.memory().said = None;
            }
        }
    }

    /// Checks a header against its hash and takes it, unless it is after the
    /// fork and commits to no Change List.
    ///
    /// A dev node runs the rules of the fork it was started with, whatever time
    /// it is on the network, so its headers can be like that.
    fn admit(&self, rlp: &Bytes, hash: B256) -> Result<Header> {
        let header = verify::header(rlp, hash)?;
        if self.network.misses_commitment(&header) && !self.is_dev_node() {
            return Err(StateError::NoCommitment {
                number: header.number(),
                network: self.network,
            });
        }
        remember(&mut self.memory().headers, HEADERS, hash, header.clone());
        Ok(header)
    }

    fn take_header(&self, hash: B256, rlp: &Bytes) -> Result<Header> {
        let header = self.admit(rlp, hash)?;
        if let Some(store) = &self.store {
            store.keep_header(hash, rlp);
        }
        Ok(header)
    }

    fn known_header(&self, hash: B256) -> Option<Header> {
        if let Some(known) = self.memory().headers.get(&hash) {
            return Some(known.clone());
        }
        let kept = self.store.as_ref()?.header(hash)?;
        self.admit(&kept, hash).ok()
    }

    /// The header with this hash.
    pub fn header(&self, hash: B256) -> Result<Header> {
        match self.known_header(hash) {
            Some(known) => Ok(known),
            None => self.take_header(hash, &self.backend.header(BlockId::Hash(hash))?),
        }
    }

    /// A header the backend chose. Its hash is only what the bytes hash to.
    fn served(&self, id: BlockId) -> Result<Header> {
        let rlp = self.backend.header(id)?;
        self.take_header(keccak256(&rlp), &rlp)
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
            // The last parent is named by its child.
            self.fetch_headers(number + 1, &from);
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
        self.fetch_headers(first, last);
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
        self.record([&block.listed]);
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
        self.record(blocks.iter().map(|block| &block.listed));
        Ok(blocks)
    }

    /// The Change Lists of these headers, which must be a chain, oldest
    /// first.
    pub fn lists(&self, chain: &[Header]) -> Result<Vec<Listed>> {
        // The newest first: a trusted header vouches for its parent.
        for header in chain.iter().rev() {
            self.is_trusted(header)?;
        }
        let lists = self
            .each_list(chain)
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        self.record(&lists);
        Ok(lists)
    }

    /// The Change Lists of the blocks that end at `last`, oldest first: at
    /// most `count`, and fewer when the backend does not have them all. When
    /// there are none to have, that is an error.
    pub fn recent(&self, last: &Header, count: u64) -> Result<Vec<Listed>> {
        let first = last.number().saturating_sub(count.saturating_sub(1));
        self.fetch_headers(first, last);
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
        let mut lists = Vec::new();
        for listed in self.each_list(&chain) {
            match listed {
                Ok(listed) => lists.push(listed),
                Err(error) if lists.is_empty() && error.is_no_change_list() => return Err(error),
                Err(error) if is_absent(&error) => break,
                Err(error) => return Err(error),
            }
        }
        lists.reverse();
        self.record(&lists);
        Ok(lists)
    }

    /// The Change List of each header, asked for some at a time.
    fn each_list(&self, chain: &[Header]) -> Vec<Result<Listed>> {
        let mut lists = Vec::with_capacity(chain.len());
        for some in chain.chunks(LISTS) {
            let (listed, whole): (Vec<&Header>, Vec<&Header>) = some
                .iter()
                .partition(|header| header.change_list_hash().is_some());
            let wants: Vec<Want> = listed
                .iter()
                .map(|header| Want::ChangeList(header.hash()))
                .collect();
            let mut listed = self.gather(&wants).into_iter();
            let mut whole = in_parallel(&whole, |header| self.checked(header.hash())).into_iter();
            for header in some {
                lists.push(if header.change_list_hash().is_some() {
                    let gathered = listed.next().unwrap_or(Ok(()));
                    gathered.and_then(|()| self.list(header))
                } else {
                    let block = whole.next().unwrap_or_else(|| self.checked(header.hash()));
                    block.map(|block| block.listed.clone())
                });
            }
        }
        lists
    }

    /// The Change List of a block, whose header may be read alone.
    pub fn listed(&self, hash: B256) -> Result<Listed> {
        let listed = self.list(&self.header(hash)?)?;
        self.record([&listed]);
        Ok(listed)
    }

    fn list(&self, header: &Header) -> Result<Listed> {
        let hash = header.hash();
        if header.change_list_hash().is_none() {
            // Nothing in the header says that a list is this block's, so it
            // is read with everything that the header does say something of.
            return Ok(self.checked(hash)?.listed.clone());
        }
        let trusted = self.is_trusted(header)?;
        let change_list = match self.known_list(hash) {
            Some(known) => known,
            None => self.take_list(header, &self.backend.change_list(hash)?)?,
        };
        Ok(Listed {
            header: header.clone(),
            change_list,
            committed: true,
            trusted,
        })
    }

    /// Checks a Change List against the header that commits to it.
    fn admit_list(&self, header: &Header, served: &[u8]) -> Result<ChangeList> {
        let hash = header.hash();
        let checked = wire::change_list_rlp(served)
            .map_err(BlockError::from)
            .and_then(|rlp| Ok(verify::change_list(&rlp, header)?));
        let list = checked.map_err(|source| StateError::Block {
            block: hash,
            source,
        })?;
        let mut memory = self.memory();
        memory.lists.push_back((hash, list.clone()));
        if memory.lists.len() > BLOCKS {
            memory.lists.pop_front();
        }
        Ok(list)
    }

    fn take_list(&self, header: &Header, served: &[u8]) -> Result<ChangeList> {
        let list = self.admit_list(header, served)?;
        if let Some(store) = &self.store {
            let rlp = alloy_rlp::encode(header.fields()).into();
            store.keep_change_list(header.hash(), &rlp, served);
        }
        Ok(list)
    }

    /// A Change List that its header commits to, when it was read before.
    fn known_list(&self, hash: B256) -> Option<ChangeList> {
        {
            let memory = self.memory();
            if let Some((_, list)) = memory.lists.iter().find(|(known, _)| *known == hash) {
                return Some(list.clone());
            }
            let mut blocks = memory.blocks.iter().filter(|(_, block)| block.committed);
            if let Some((_, block)) = blocks.find(|((known, _), _)| *known == hash) {
                return Some(block.change_list.clone());
            }
        }
        let kept = self.store.as_ref()?.change_list(hash)?;
        self.admit_list(&self.known_header(hash)?, &kept).ok()
    }

    /// What a block changed, for a look at the state inside it. Whether its
    /// header is trusted is the reader's to know, so the head is not asked
    /// for again with every value.
    fn changes(&self, hash: B256) -> Result<ChangeList> {
        if let Some(known) = self.known_list(hash) {
            return Ok(known);
        }
        let known = {
            let memory = self.memory();
            let mut blocks = memory.blocks.iter();
            let known = blocks.find(|((known, _), _)| *known == hash);
            known.map(|(_, block)| block.change_list.clone())
        };
        known.map_or_else(|| Ok(self.listed(hash)?.change_list), Ok)
    }

    /// Keeps what the blocks of a chain wrote, oldest first.
    fn record<'b>(&self, chain: impl IntoIterator<Item = &'b Listed>) {
        // The lists of a dev node do not have what was changed between blocks.
        if self.is_dev_node() {
            return;
        }
        // What is known is kept by hash, so it needs a list that belongs to
        // the hash and not a trusted one.
        let committed = chain.into_iter().filter(|listed| listed.committed);
        let joining = committed.map(|listed| Joining {
            number: listed.header.number(),
            hash: listed.header.hash(),
            parent: listed.header.parent_hash(),
            list: &listed.change_list,
        });
        let joining: Vec<Joining<'_>> = joining.collect();
        self.memory().known.join(&joining);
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
                self.has_list(&header)?;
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
            listed: Listed {
                header,
                change_list: input.change_list().clone(),
                committed: input.value() == ValueGrade::Chain,
                trusted,
            },
            input: if trusted { input } else { input.untrusted() },
            transactions: transactions.txs().iter().map(|tx| tx.hash).collect(),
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
    fn written(list: &ChangeList, account: Address, field: Field, after: u32) -> Option<U256> {
        let mut changed = list.accounts().iter();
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
            .known
            .value(account, field, at.block, at.after);
        if let Some(value) = known {
            return Ok(value);
        }
        if at.after != u32::MAX {
            let list = self.changes(at.block)?;
            return match Self::written(&list, account, field, at.after) {
                Some(value) => Ok(value),
                None => self.field(account, field, StatePoint::end(self.state_before(at)?)),
            };
        }
        let [balance, nonce, code_hash] =
            self.prove(account, &[], at.block, &mut BTreeMap::new())?;
        Ok(match field {
            Field::Balance => balance.1,
            Field::Nonce => nonce.1,
            Field::CodeHash => code_hash.1,
            Field::Slot(_) => unreachable!("slots are read by `slots`"),
        })
    }

    /// The value of each slot at a point, in the order asked.
    pub fn slots(&self, account: Address, slots: &[U256], at: StatePoint) -> Result<Vec<U256>> {
        let mut found: BTreeMap<U256, U256> = BTreeMap::new();
        self.find_known(account, slots, at, &mut found);
        let mut missing: Vec<U256> = slots
            .iter()
            .copied()
            .filter(|slot| !found.contains_key(slot))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if at.after != u32::MAX && !missing.is_empty() {
            let list = self.changes(at.block)?;
            missing.retain(|slot| {
                let value = Self::written(&list, account, Field::Slot(*slot), at.after);
                if let Some(value) = value {
                    found.insert(*slot, value);
                }
                value.is_none()
            });
            let before = StatePoint::end(self.state_before(at)?);
            let values = self.slots(account, &missing, before)?;
            found.extend(missing.iter().copied().zip(values));
        } else {
            if missing.len() > SLOTS_PER_PROOF {
                let wants: Vec<Want> = proofs(account, &missing, at.block).collect();
                self.gather(&wants).into_iter().collect::<Result<()>>()?;
                self.find_known(account, &missing, at, &mut found);
                missing.retain(|slot| !found.contains_key(slot));
            }
            for some in missing.chunks(SLOTS_PER_PROOF) {
                self.prove(account, some, at.block, &mut found)?;
            }
        }
        Ok(slots.iter().map(|slot| found[slot]).collect())
    }

    /// Puts what is known of these slots at a point into `found`.
    fn find_known(
        &self,
        account: Address,
        slots: &[U256],
        at: StatePoint,
        found: &mut BTreeMap<U256, U256>,
    ) {
        let memory = self.memory();
        for slot in slots {
            let field = Field::Slot(*slot);
            let value = memory.known.value(account, field, at.block, at.after);
            found.extend(value.map(|value| (*slot, value)));
        }
    }

    /// Whether these slots are known at the end of a block, and what code
    /// their account has there.
    fn are_known(&self, account: Address, slots: &[U256], at: B256) -> bool {
        let memory = self.memory();
        let is_known = |field| memory.known.value(account, field, at, u32::MAX).is_some();
        is_known(Field::CodeHash) && slots.iter().all(|slot| is_known(Field::Slot(*slot)))
    }

    /// Fetches and checks the proof of an account and some of its slots. A dev
    /// node has none that would hold, so there it is what the node says.
    fn prove(
        &self,
        account: Address,
        slots: &[U256],
        at: B256,
        found: &mut BTreeMap<U256, U256>,
    ) -> Result<Fields> {
        if let Some(look) = self.dev_look() {
            let (fields, values) = self.told(account, slots, at, look)?;
            found.extend(values);
            return Ok(fields);
        }
        let (state, values) = match self.kept_proof(account, slots, at) {
            Some(kept) => kept,
            None => {
                let mut served = self.ask(&[Want::Proof {
                    account,
                    slots: slots.to_vec(),
                    at,
                }]);
                let served = served.pop().expect("each want has an answer")?;
                self.take_proof(account, slots, at, &served)?
            }
        };
        found.extend(values);
        Ok(fields(&state))
    }

    fn kept_proof(&self, account: Address, slots: &[U256], at: B256) -> Option<Proven> {
        // The head of a new fork is a block of the network. A proof of it says
        // nothing of what a dev node made of its state since.
        if self.is_dev_node() {
            return None;
        }
        let kept = self.store.as_ref()?.proof(account, slots, at)?;
        self.admit_proof(account, slots, at, &kept).ok()
    }

    fn take_proof(
        &self,
        account: Address,
        slots: &[U256],
        at: B256,
        served: &[u8],
    ) -> Result<Proven> {
        let proven = self.admit_proof(account, slots, at, served)?;
        if let Some(store) = &self.store {
            store.keep_proof(account, at, served);
        }
        Ok(proven)
    }

    /// Checks a proof against the state root of a block.
    fn admit_proof(
        &self,
        account: Address,
        slots: &[U256],
        at: B256,
        served: &[u8],
    ) -> Result<Proven> {
        let root = self.header(at)?.state_root();
        let other = |what: String| StateError::Other {
            asked: format!("a proof of {account}"),
            served: what,
        };
        let (claim, claims) = wire::proof(served).map_err(|error| other(error.to_string()))?;
        if claim.address != account {
            return Err(other(format!("one of {}", claim.address)));
        }
        let state = verify::account(&claim, root)?;
        let claims: HashMap<U256, _> = claims.iter().map(|claim| (claim.slot, claim)).collect();
        let values = slots
            .iter()
            .map(|slot| {
                let claim = claims
                    .get(slot)
                    .ok_or_else(|| other(format!("one without slot {slot:#x}")))?;
                Ok((*slot, verify::storage(claim, state.storage_root())?))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut memory = self.memory();
        for (field, value) in fields(&state) {
            memory.known.prove(account, field, at, value);
        }
        for (slot, value) in &values {
            memory.known.prove(account, Field::Slot(*slot), at, *value);
        }
        Ok((state, values))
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
        if let Some(known) = self.known_code(hash) {
            return Ok(known);
        }
        // Code that was set in this very block is in its list, and the node
        // may have other code at the end of the block.
        let in_list = (at.after != u32::MAX)
            .then(|| self.changes(at.block))
            .transpose()?
            .and_then(|list| {
                let changed = list.accounts().iter().filter(|it| it.address == account);
                changed
                    .flat_map(|changed| &changed.code_changes)
                    .map(|change| change.new_code().clone())
                    .find(|code| keccak256(code) == hash)
            });
        let code = match in_list {
            Some(code) => code,
            None => self.backend.code(hash, account, self.state_before(at)?)?,
        };
        self.take_code(hash, account, &code)?;
        Ok(code)
    }

    /// `keccak256` of the code of an account at the end of a block, when that
    /// is known.
    fn known_code_hash(&self, account: Address, at: B256) -> Option<B256> {
        let memory = self.memory();
        let hash = memory.known.value(account, Field::CodeHash, at, u32::MAX);
        hash.map(B256::from)
    }

    /// The code at a point, when nobody has to be asked for it.
    fn recalled_code(&self, account: Address, at: StatePoint) -> Option<Bytes> {
        let at_end = |at: B256| {
            let slots = Vec::new();
            self.recalls(&Want::Proof { account, slots, at })
                .then(|| self.known_code_hash(account, at))?
        };
        let hash = if at.after == u32::MAX {
            at_end(at.block)?
        } else {
            let list = self.known_list(at.block)?;
            match Self::written(&list, account, Field::CodeHash, at.after) {
                Some(hash) => B256::from(hash),
                None => at_end(self.known_header(at.block)?.parent_hash())?,
            }
        };
        self.known_code(hash)
    }

    /// The code with this hash, when it was read before.
    fn known_code(&self, hash: B256) -> Option<Bytes> {
        if hash == KECCAK256_EMPTY || hash.is_zero() {
            return Some(Bytes::new());
        }
        if let Some(known) = self.memory().codes.get(&hash) {
            return Some(known.clone());
        }
        let kept = self.store.as_ref()?.code(hash)?;
        (keccak256(&kept) == hash).then_some(())?;
        remember(&mut self.memory().codes, CODES, hash, kept.clone());
        Some(kept)
    }

    /// Checks code against its hash and keeps it.
    fn take_code(&self, hash: B256, account: Address, code: &Bytes) -> Result<()> {
        let served = keccak256(code);
        if served != hash {
            return Err(StateError::Other {
                asked: format!("the code {hash} of {account}"),
                served: format!("code that hashes to {served}"),
            });
        }
        if let Some(store) = &self.store {
            store.keep_code(hash, code);
        }
        remember(&mut self.memory().codes, CODES, hash, code.clone());
        Ok(())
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
    /// A value that is not known and that the backend does not have is left
    /// out.
    pub fn prestate(
        &self,
        block: &Listed,
        needs: &NeedSet,
        asked: &[Address],
        budget: ProofBudget,
    ) -> Result<Prestate> {
        self.prestate_but_for(is_absent, block, needs, asked, budget)
    }

    /// The same for a job whose result counts what it read: state that is too
    /// old for the node is an error, since another node can have it.
    pub fn prestate_unless_too_old(
        &self,
        block: &Listed,
        needs: &NeedSet,
        asked: &[Address],
        budget: ProofBudget,
    ) -> Result<Prestate> {
        let can_miss = |error: &StateError| is_absent(error) && !error.is_too_old();
        self.prestate_but_for(can_miss, block, needs, asked, budget)
    }

    /// The values from before a block, without those whose error `can_miss`.
    fn prestate_but_for(
        &self,
        can_miss: impl Fn(&StateError) -> bool,
        block: &Listed,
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
        let mut wants: Vec<Want> = Vec::new();
        for (account, slots) in &wanted {
            wants.extend(proofs(*account, slots, before.block));
            if needs.codes.contains(account) {
                wants.push(Want::Code {
                    holder: *account,
                    at: before.block,
                });
            }
        }
        // What the backend does not have is not asked for a second time.
        let mut gone: BTreeSet<Address> = BTreeSet::new();
        for (want, result) in wants.iter().zip(self.gather(&wants)) {
            if let (Want::Proof { account, .. }, Err(error)) = (want, result)
                && is_absent(&error)
            {
                if !can_miss(&error) {
                    return Err(error);
                }
                gone.insert(*account);
            }
        }
        let mut prestate = Prestate::empty();
        for (account, slots) in &wanted {
            let values = if gone.contains(account) {
                None
            } else {
                unless(self.slots(*account, slots, before), &can_miss)?
            };
            let mut found = BTreeMap::new();
            match values {
                Some(values) => found.extend(slots.iter().copied().zip(values)),
                // One of them is not served. The others can be known.
                None => self.find_known(*account, slots, before, &mut found),
            }
            for (slot, value) in found {
                prestate = prestate.with_slot(*account, slot, value);
            }
            if needs.codes.contains(account)
                && let Some(code) = unless(self.code(*account, before), &can_miss)?
                && !code.is_empty()
            {
                prestate = prestate.with_code(*account, code);
            }
        }
        Ok(prestate)
    }

    // --- Code identity and source ---

    /// Which code an account runs at a point. `rules` tell the proxies no
    /// standard does. They are the reader's: two readers of one network can
    /// have two registries.
    pub fn code_identity(
        &self,
        account: Address,
        at: StatePoint,
        rules: &DelegationRules,
    ) -> Result<CodeIdentity> {
        let named = identity::proxy_slots();
        let mut slots: Vec<U256> = named.iter().map(|(_, slot)| *slot).collect();
        // Code that is known can decide by itself. A node that is away then
        // does not matter, for its slots are not needed.
        let decides = |code: Bytes| code.is_empty() || identity::in_code(&code).is_some();
        if !self.recalled_code(account, at).is_some_and(decides) {
            self.look_ahead(account, slots.clone(), at)?;
        }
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
            // Whoever asks what runs mostly reads that code next.
            self.look_ahead(address, Vec::new(), at)?;
            Ok(Delegate::To(Target {
                pattern,
                address,
                code_hash: self.code_hash(address, at)?,
            }))
        };
        if let Some((pattern, address)) = identity::in_code(&self.code(account, at)?) {
            return Ok(identity(target(pattern, address)?));
        }
        let rule = rules.of(code_hash);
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
        block: &Listed,
        rules: &DelegationRules,
    ) -> Result<Vec<(u32, CodeIdentity)>> {
        let hash = block.header.hash();
        let mut timeline = vec![(
            0,
            self.code_identity(account, StatePoint::end(block.header.parent_hash()), rules)?,
        )];
        // Every index at which something that decides the identity could have
        // changed. Asking at one where nothing did costs a lookup.
        let proxy_slots: BTreeSet<U256> = identity::proxy_slots()
            .iter()
            .map(|(_, slot)| *slot)
            .chain(rules.slots())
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
                .change_list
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
                timeline.push((idx, self.code_identity(account, at, rules)?));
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

    /// Asks for the source of a contract before its code hash is proven, and
    /// waits for nothing. [`source`](Self::source) takes the answer when it is
    /// of the code that is proven to be there.
    pub fn source_ahead(&self, address: Address) {
        let Some(store) = &self.store else {
            return;
        };
        {
            let mut memory = self.memory();
            if memory.ahead.contains_key(&address) {
                return;
            }
            // Somebody asked about the code it had, so the answer is here.
            if store.ran(address).is_some() {
                return;
            }
            if memory.ahead.len() >= SOURCES {
                memory.ahead.clear();
            }
            memory.ahead.insert(address, Arc::default());
        }
        let Some(answer) = self.memory().ahead.get(&address).cloned() else {
            return;
        };
        let (sources, chain_id) = (self.sources.clone(), self.network.chain_id());
        thread::spawn(move || {
            answer.get_or_init(|| sources.fetch_ahead(chain_id, address));
        });
    }

    /// The verified source of the code with this hash, which `address` has.
    pub fn source(&self, address: Address, code_hash: B256) -> Result<Option<Arc<Source>>> {
        if let Some(known) = self.known_source(address, code_hash) {
            return Ok(known.source());
        }
        let asking = self.memory().asking.entry(address).or_default().clone();
        let _asking = asking.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = self.known_source(address, code_hash) {
            return Ok(known.source());
        }
        let found = self.find_source(address, code_hash);
        let mut memory = self.memory();
        memory.asking.remove(&address);
        let found = found?;
        match &found {
            Some(source) => remember(&mut memory.sources, SOURCES, code_hash, source.clone()),
            None => {
                let asked = (address, code_hash);
                remember(&mut memory.unverified, HEADERS, asked, Instant::now());
            }
        }
        Ok(found)
    }

    /// What memory has to say of a source, or `None` when it has to be asked
    /// for.
    fn known_source(&self, address: Address, code_hash: B256) -> Option<KnownSource> {
        let memory = self.memory();
        if let Some(known) = memory.sources.get(&code_hash) {
            return Some(KnownSource::Verified(known.clone()));
        }
        let asked = memory.unverified.get(&(address, code_hash))?;
        (asked.elapsed() < NO_SOURCE).then_some(KnownSource::Unverified)
    }

    fn find_source(&self, address: Address, code_hash: B256) -> Result<Option<Arc<Source>>> {
        let kept = self
            .store
            .as_ref()
            .and_then(|store| store.source(code_hash))
            .and_then(|kept| Source::read(&kept, code_hash));
        let source = match kept {
            Some(source) => Some(source),
            None => {
                let chain_id = self.network.chain_id();
                let ahead = self.memory().ahead.get(&address).cloned();
                let ahead = ahead.and_then(|answer| {
                    answer
                        .get_or_init(|| self.sources.fetch_ahead(chain_id, address))
                        .clone()
                });
                self.memory().ahead.remove(&address);
                let body = match ahead {
                    Some(fetched) => fetched?,
                    None => self.sources.fetch(chain_id, address, code_hash)?,
                };
                if let Some(store) = &self.store {
                    store.keep_ran(address, code_hash);
                }
                let read = body.as_ref().and_then(|body| Source::read(body, code_hash));
                if let (Some(store), Some(body), Some(_)) = (&self.store, &body, &read) {
                    store.keep_source(code_hash, body);
                }
                read
            }
        };
        Ok(source.map(Arc::new))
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
        // What a dev node answers can change with no new block.
        let store = self.store.as_ref().filter(|_| !self.is_dev_node());
        let ask = |to: Address, selector: [u8; 4]| -> Result<Option<Address>> {
            let data = [&selector[..], node.as_slice()].concat();
            let kept = store.and_then(|store| store.call(Some(&from), to, &data, at));
            let result = match kept {
                Some(result) => result,
                None => {
                    let result = self.backend.call(to, &data, at)?;
                    if let Some(store) = store {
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

/// What is remembered of the source of an account's code.
enum KnownSource {
    /// This is it.
    Verified(Arc<Source>),
    /// The repository had none a moment ago.
    Unverified,
}

impl KnownSource {
    fn source(self) -> Option<Arc<Source>> {
        match self {
            Self::Verified(source) => Some(source),
            Self::Unverified => None,
        }
    }
}

/// An account with the value of each slot that was asked for.
type Proven = (AccountState, Vec<(U256, U256)>);

/// The same by a dev node's word.
type Told = (Fields, Vec<(U256, U256)>);

/// The balance, the nonce and the hash of the code of an account.
type Fields = [(Field, U256); 3];

/// What a proof says of an account besides its slots.
fn fields(state: &AccountState) -> Fields {
    [
        (Field::Balance, state.balance()),
        (Field::Nonce, U256::from(state.nonce())),
        (Field::CodeHash, U256::from_be_bytes(state.code_hash().0)),
    ]
}

/// Keeps something in memory that can be fetched or proven again. When there
/// is no room, everything of its kind goes.
fn remember<K: Eq + Hash, V>(known: &mut HashMap<K, V>, most: usize, key: K, value: V) {
    if known.len() >= most {
        known.clear();
    }
    known.insert(key, value);
}

/// The proofs that together have these slots of an account at the end of a
/// block, and one of the account alone when there are none.
fn proofs(account: Address, slots: &[U256], at: B256) -> impl Iterator<Item = Want> {
    let alone = slots.is_empty().then_some(slots);
    let some = alone.into_iter().chain(slots.chunks(SLOTS_PER_PROOF));
    some.map(move |slots| Want::Proof {
        account,
        slots: slots.to_vec(),
        at,
    })
}

/// The parts of an account that stand for a proof of it, in the order of
/// [`Fields`] and then the slots.
fn unproven(account: Address, slots: &[U256], at: B256) -> Vec<Want> {
    let fields = [AccountPart::Balance, AccountPart::Nonce, AccountPart::Code];
    let slots = slots.iter().map(|slot| AccountPart::Slot(*slot));
    let parts = fields.into_iter().chain(slots);
    parts
        .map(|part| Want::Unproven { account, part, at })
        .collect()
}

/// What to ask a node for that has no proofs, in place of `want`.
fn without_proof(want: &Want) -> Vec<Want> {
    match want {
        Want::Proof { account, slots, at } => unproven(*account, slots, *at),
        Want::Code { holder, at } => vec![Want::Unproven {
            account: *holder,
            part: AccountPart::Code,
            at: *at,
        }],
        other => vec![other.clone()],
    }
}

/// Whether the backend answered, and does not have it.
fn is_absent(error: &StateError) -> bool {
    matches!(
        error,
        StateError::Backend(
            BackendError::NotFound(_) | BackendError::TooOld(_) | BackendError::NoChangeList(_)
        )
    )
}

/// An answer, or `None` when the backend does not have it. An unreachable
/// backend and a failed check are still errors.
fn present<T>(read: Result<T>) -> Result<Option<T>> {
    unless(read, is_absent)
}

/// An answer, or `None` when its error `can_miss`.
fn unless<T>(read: Result<T>, can_miss: impl Fn(&StateError) -> bool) -> Result<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(error) if can_miss(&error) => Ok(None),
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
