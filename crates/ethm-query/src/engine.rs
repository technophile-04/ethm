//! The one who is asked, and how one command finds out what it needs.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use alloy_json_abi::Event;
use alloy_primitives::{Address, B256, Bytes, FixedBytes, bytes};
use ethm_core::{Fact, ValueGrade};
use ethm_providers::{
    AbiLookup, BlockRef, Called, ChainId, ChainProfile, Code, ContractCall, Failure, FunctionName,
    Head, Hints, Labels, Looked, MAINNET, NameOrigin, NameProvider, Pinned, ProviderError,
    Resolution, Resolved, ResolvedBy, Rpc, RpcFailure, Selector, StateAnswer, StateQuery, Wanted,
    Web,
};
use ethm_state::{DelegationRules, Header, ProxyPattern, State, StateError, in_code, pointed};
use ethm_views::{Outcome, RunError, ViewCall, ViewError, ViewSpec, eval_calls_at};

use crate::{
    amount::Token,
    answer::{Answer, At, CodeCard, Data, Named, NamedView, Party, ResolvedName},
    badge::{NameWord, Trust, ValueWord},
    call::Calls,
    decode::Origined,
    diff::DiffAsked,
    known::{Contract, Memory, Names, Questions, Running},
    logs::{self, LogsAsked},
    show::{MOST_HISTORY, USUAL_HISTORY},
    sim::{SimAsked, SimSpec},
    source::SourceWant,
    spans::{Moment, Needed, Said, Spans},
    tail::TailAsked,
    target::{BlockAt, Target},
    units::{POSITIONS, Place, Rule, UnitRules},
    why::WhyAsked,
    writes::{Described, Proofs, Tried},
};

/// `implementation()`, which a beacon answers.
const IMPLEMENTATION: Bytes = bytes!("5c60da1b");
/// The longest a command waits for names. An answer goes without them.
const NAMES_WITHIN: Duration = Duration::from_secs(5);
/// The longest it waits for a signature database. What anybody could have put
/// there is worth less than the names of an ABI.
const SIGNATURES_WITHIN: Duration = Duration::from_millis(1_500);
/// What is left of a deadline for the node after the names were waited for.
const FOR_THE_NODE: Duration = Duration::from_secs(2);
/// How often a contract that changes while it is read is learned again.
const AGAIN: usize = 3;
/// How many contracts are looked up at one time.
const LOOKUPS: usize = 6;

/// Whom an [`Engine`] asks.
pub struct Sources {
    /// The chain.
    pub chain: ChainProfile,
    /// Its node.
    pub rpc: Arc<Rpc>,
    /// Where names of functions, events and errors are looked for.
    pub abis: Arc<AbiLookup>,
    /// The Labels of the chain.
    pub labels: Labels,
    /// ENS, whatever the chain. None when no node on mainnet is known.
    pub ens: Option<Arc<dyn NameProvider>>,
    /// Where the layouts of verified source are. Without it only what getters
    /// return has a name in storage.
    pub web: Option<Arc<dyn Web>>,
}

/// Answers for one chain by what a node says.
///
/// It keeps the names for code, which are looked up elsewhere. Whose code a
/// contract runs is looked at again in each block, and so is everything that
/// a contract says. What a token calls itself is kept for the one block that
/// it said so in.
pub struct Engine {
    pub(crate) chain: ChainProfile,
    rpc: Arc<Rpc>,
    abis: Arc<AbiLookup>,
    pub(crate) labels: Labels,
    pub(crate) ens: Option<Arc<dyn NameProvider>>,
    pub(crate) units: Arc<UnitRules>,
    delegation: Arc<DelegationRules>,
    contracts: Arc<Memory<Address, Arc<Contract>>>,
    /// By the hash of the block and the address: a token can say another thing
    /// in the next block. None is for one that has no decimals.
    tokens: Arc<Memory<(B256, Address), Option<Token>>>,
    /// The tokens that a contract named when it was asked for them. It only
    /// says whom to ask beside the next question.
    pub(crate) named: Arc<Memory<(Address, Bytes), Vec<Address>>>,
    /// What tokens said of their decimals around the blocks of amounts.
    pub(crate) decimals: Arc<Memory<(Moment, Address), Said>>,
    pub(crate) web: Option<Arc<dyn Web>>,
    /// The layouts of verified source, by the hash of the code. None is for
    /// code that has none.
    pub(crate) layouts: Arc<Memory<B256, Option<Described>>>,
    /// What the getters of a contract said of its storage, by the code that it
    /// runs and which of them were tried. None is for one whose functions say
    /// nothing.
    pub(crate) probed: Arc<Memory<Tried, Option<Described>>>,
}

/// What a handle names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Meant {
    /// An account, with the ENS name that a node said has this address, when
    /// the handle came from one.
    Account(Address, Option<String>),
    /// A transaction.
    Transaction(B256),
    /// A write, which only a proven answer has.
    Write(Box<Fact>),
    /// A call with its arguments.
    View(Box<NamedView>),
    /// Transactions that were tried.
    Simulation(Box<SimSpec>),
    /// An event.
    Event {
        /// The hash of its block.
        block: B256,
        /// The transaction that made it.
        transaction: B256,
        /// Its place in the block.
        index: u64,
    },
}

/// Why a handle names nothing that can be asked about.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HandleError {
    /// It never was, or is for something else.
    #[error("{0}")]
    Wrong(String),
    /// Its place was given away.
    #[error("{0}")]
    Gone(String),
}

impl HandleError {
    /// For a question whose answer is told.
    pub(crate) fn is_a_write(handle: &str) -> Self {
        Self::Wrong(format!(
            "{handle} is a write, and `ethm inspect {handle}` has what is behind it"
        ))
    }
}

/// The handles of one session. A command can ask two things at once, so they
/// are read from more than one thread.
pub trait Handles: Sync {
    /// What a handle such as `@c1` names on this chain.
    fn resolve(&self, handle: &str) -> Result<Meant, HandleError>;

    /// The accounts that have a handle. What was learned of these alone gives
    /// names to an answer that does not ask for them, so that no session sees
    /// what another one did.
    fn accounts(&self) -> Vec<Address>;

    /// The Views that have a handle, the one that was used last first.
    fn views(&self) -> Vec<NamedView>;

    /// The last block in which these accounts were looked at, with none for
    /// every account.
    fn place(&self, accounts: &[Address]) -> Option<Pinned>;
}

/// A session without handles.
pub struct NoHandles;

impl Handles for NoHandles {
    fn resolve(&self, handle: &str) -> Result<Meant, HandleError> {
        Err(HandleError::Wrong(format!("there is no {handle} here")))
    }

    fn accounts(&self) -> Vec<Address> {
        Vec::new()
    }

    fn views(&self) -> Vec<NamedView> {
        Vec::new()
    }

    fn place(&self, _: &[Address]) -> Option<Pinned> {
        None
    }
}

/// What every question has.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    /// The block to answer at.
    pub at: BlockAt,
    /// The handles of the session.
    pub handles: &'a dyn Handles,
    /// When the one who asks stops waiting.
    pub until: Option<Instant>,
}

/// Why there is no answer.
#[derive(Clone, Debug, thiserror::Error)]
pub enum QueryError {
    /// The question is wrong, whatever the chain holds.
    #[error("{0}")]
    Usage(String),
    /// A handle names nothing.
    #[error(transparent)]
    Handle(#[from] HandleError),
    /// A name stands for no address.
    #[error("{0}")]
    NoAddress(String),
    /// Nobody has the source, or that part of it.
    #[error("{0}")]
    NoSource(String),
    /// The node did not answer.
    #[error(transparent)]
    Node(#[from] RpcFailure),
    /// Somebody else that is needed did not.
    #[error(transparent)]
    Provider(ProviderError),
    /// What was served could not be checked, or did not pass.
    #[error(transparent)]
    Proof(Arc<StateError>),
    /// The EVM of this program could not run something.
    #[error("{0}")]
    Run(String),
}

/// The head that a checked header is.
pub(crate) fn head_of(header: &Header) -> Head {
    let fields = header.fields();
    Head {
        number: header.number(),
        hash: header.hash(),
        parent_hash: header.parent_hash(),
        timestamp: header.timestamp(),
        has_change_list: header.change_list_hash().is_some(),
        gas_limit: fields.gas_limit,
        base_fee: fields.base_fee_per_gas,
        beneficiary: fields.beneficiary,
        mix_hash: fields.mix_hash,
        excess_blob_gas: fields.excess_blob_gas,
    }
}

impl QueryError {
    /// Whether something was served that does not pass its check. One that is
    /// only missing is no such thing.
    pub(crate) fn is_failed_check(&self) -> bool {
        matches!(self, Self::Proof(error) if !error.is_missing())
    }

    /// A block is not what it was when the command started. No answer is of
    /// two blocks, and none leaves out what the first one had.
    pub(crate) fn replaced(rpc: &Rpc) -> Self {
        Self::Provider(ProviderError::Odd {
            provider: rpc.node(),
            problem: "the newest block was replaced while it was read, ask again".into(),
        })
    }
}

impl From<RunError> for QueryError {
    fn from(error: RunError) -> Self {
        match error {
            RunError::Node(failure) => Self::Node(failure),
            RunError::View(ViewError::State(error)) => error.into(),
            RunError::View(other) => Self::Run(other.to_string()),
        }
    }
}

impl From<ViewError> for QueryError {
    fn from(error: ViewError) -> Self {
        RunError::from(error).into()
    }
}

impl From<StateError> for QueryError {
    fn from(error: StateError) -> Self {
        Self::Proof(Arc::new(error))
    }
}

impl From<ProviderError> for QueryError {
    fn from(error: ProviderError) -> Self {
        match error {
            ProviderError::Node(failure) => Self::Node(failure),
            other => Self::Provider(other),
        }
    }
}

impl Engine {
    /// An engine that asks these.
    pub fn new(sources: Sources) -> Self {
        let Sources {
            chain,
            rpc,
            abis,
            labels,
            ens,
            web,
        } = sources;
        Self {
            chain,
            rpc,
            abis,
            labels,
            ens,
            units: Arc::default(),
            delegation: Arc::default(),
            contracts: Arc::default(),
            tokens: Arc::default(),
            named: Arc::default(),
            decimals: Arc::default(),
            web,
            layouts: Arc::default(),
            probed: Arc::default(),
        }
    }

    /// The same engine, with all it knows, under other Labels. A user can
    /// write one down between two commands.
    #[must_use]
    pub fn with_labels(&self, labels: Labels) -> Self {
        Self {
            chain: self.chain.clone(),
            rpc: self.rpc.clone(),
            abis: self.abis.clone(),
            labels,
            ens: self.ens.clone(),
            units: self.units.clone(),
            delegation: self.delegation.clone(),
            contracts: self.contracts.clone(),
            tokens: self.tokens.clone(),
            named: self.named.clone(),
            decimals: self.decimals.clone(),
            web: self.web.clone(),
            layouts: self.layouts.clone(),
            probed: self.probed.clone(),
        }
    }

    /// What is this?
    pub fn show(&self, target: &Target, asked: &Asked<'_>) -> Result<Answer, QueryError> {
        self.show_with(target, None, asked)
    }

    /// The same with so many of the last transactions of a wallet, where others
    /// have the usual few.
    pub fn show_with(
        &self,
        target: &Target,
        history: Option<usize>,
        asked: &Asked<'_>,
    ) -> Result<Answer, QueryError> {
        if history.is_some_and(|it| !(1..=MOST_HISTORY).contains(&it)) {
            return Err(QueryError::Usage(format!(
                "a history has 1 to {MOST_HISTORY} transactions"
            )));
        }
        // A block that is named is the block to answer at.
        let at = match target {
            Target::Block(at) => *at,
            _ => asked.at,
        };
        let command = self.command(&Asked { at, ..*asked })?;
        let mut answer = command.show(target, history.unwrap_or(USUAL_HISTORY))?;
        if history.is_some() && !matches!(answer.data, Data::Wallet(_)) {
            let note = "a history is of a wallet, and this is none";
            answer.trust.notes.push(note.into());
        }
        Ok(answer)
    }

    /// What do these functions return? All of them at one block. A call that
    /// fails takes nothing from the others. With `proofs` they run here on
    /// state that was held against the header of the block.
    pub fn call(
        &self,
        calls: &Calls,
        proofs: Option<&State>,
        asked: &Asked<'_>,
    ) -> Result<Answer, QueryError> {
        let mut command = self.beside(proofs.is_some(), asked)?;
        if let Some(state) = proofs {
            command.prove_on(state)?;
        }
        command.call(calls)
    }

    /// What would these transactions do? With `proofs` they start from state
    /// that was held against the header of the block.
    pub fn sim(
        &self,
        sim: &SimAsked,
        proofs: Option<Proofs<'_>>,
        asked: &Asked<'_>,
    ) -> Result<Answer, QueryError> {
        self.beside(proofs.is_some(), asked)?.sim(sim, proofs)
    }

    /// The simulation that a handle names, run again on the same state.
    pub fn sim_of(
        &self,
        handle: &str,
        proofs: Option<Proofs<'_>>,
        asked: &Asked<'_>,
    ) -> Result<Answer, QueryError> {
        self.beside(proofs.is_some(), asked)?.sim_of(handle, proofs)
    }

    /// What moved this View, or why did this transaction revert?
    pub fn why(&self, why: &WhyAsked, asked: &Asked<'_>) -> Result<Answer, QueryError> {
        self.command(asked)?.why(why)
    }

    /// What does the handle of an event name? With `proofs` it is what the
    /// header of its block commits to.
    pub fn event(
        &self,
        handle: &str,
        proofs: Option<&State>,
        asked: &Asked<'_>,
    ) -> Result<Answer, QueryError> {
        self.command(asked)?.event_of(handle, proofs)
    }

    /// What did these contracts emit? With `proofs` it is what the headers of
    /// the blocks commit to, and nothing that only a node says is a value.
    pub fn logs(
        &self,
        logs: &LogsAsked,
        proofs: Option<&State>,
        asked: &Asked<'_>,
    ) -> Result<Answer, QueryError> {
        let Some(state) = proofs else {
            return self.command(asked)?.logs(logs, None);
        };
        // Which block is meant is for the headers to say, so nobody is asked.
        let newest = Asked {
            at: BlockAt::default(),
            ..*asked
        };
        self.command(&newest)?.logs(logs, Some((state, asked.at)))
    }

    /// What happened in the last blocks?
    pub fn tail(&self, tail: &TailAsked, asked: &Asked<'_>) -> Result<Answer, QueryError> {
        self.command(asked)?.tail(tail)
    }

    /// What is the source of the code that this contract runs?
    pub fn source(
        &self,
        target: &str,
        want: &SourceWant,
        asked: &Asked<'_>,
    ) -> Result<Answer, QueryError> {
        self.command(asked)?.source(target, want)
    }

    /// What changed of a contract between two blocks?
    pub fn diff(&self, diff: &DiffAsked, asked: &Asked<'_>) -> Result<Answer, QueryError> {
        self.command(asked)?.diff(diff)
    }

    /// A command for something that may be asked with proof. Which block is
    /// meant is for the headers to say then, so the node is not asked.
    fn beside<'a>(&'a self, is_proven: bool, asked: &Asked<'a>) -> Result<Command<'a>, QueryError> {
        if !is_proven {
            return self.command(asked);
        }
        let mut command = self.command(&Asked {
            at: BlockAt::default(),
            ..*asked
        })?;
        command.asked_at = asked.at;
        Ok(command)
    }

    pub(crate) fn command<'a>(&'a self, asked: &Asked<'a>) -> Result<Command<'a>, QueryError> {
        let now = Instant::now();
        let left = asked
            .until
            .map(|until| until.saturating_duration_since(now));
        let wait = left.map_or(NAMES_WITHIN, |left| {
            left.saturating_sub(FOR_THE_NODE).min(NAMES_WITHIN)
        });
        let mut command = Command {
            engine: self,
            rpc: Arc::new(self.rpc.for_command()),
            asked_at: asked.at,
            at: BlockRef::Latest,
            head: None,
            is_final: (asked.at == BlockRef::Finalized.into()).then_some(true),
            until: asked.until,
            about: None,
            handles: asked.handles,
            names_until: now + wait,
            wanted: BTreeMap::new(),
            contracts: BTreeMap::new(),
            settled: BTreeSet::new(),
            wallets: BTreeMap::new(),
            tokens: BTreeMap::new(),
            replaced: BTreeSet::new(),
            written: Vec::new(),
            notes: Vec::new(),
            asked_ens: false,
            resolved: Vec::new(),
            only_proven: false,
            proven: None,
            newest: None,
            is_without_state: false,
            spans: Spans::default(),
            sources: None,
        };
        command.at = command.find(asked.at)?;
        Ok(command)
    }
}

/// An account with no code of its own, and whose code it runs.
pub(crate) type Wallet = Option<Address>;

/// What is looked at beside a question, so that what is known of contracts is
/// of the block of the answer. See [`Command::look`].
#[derive(Default)]
pub(crate) struct Look {
    /// Those that nothing is known of.
    fresh: Vec<Address>,
    /// Those that were known before.
    known: Vec<Address>,
    pub(crate) hints: Hints,
    /// Whether the block has a hash, so that all of it is of that block. What
    /// is seen without one only says what to ask, and is looked at again.
    is_exact: bool,
}

impl Look {
    fn is_empty(&self) -> bool {
        self.fresh.is_empty() && self.known.is_empty()
    }

    fn code<'a>(&self, answer: &'a StateAnswer, of: Address) -> Option<&'a RpcAnswer<Bytes>> {
        let at = self.hints.codes.iter().position(|it| *it == of)?;
        answer.hinted_codes.get(at)
    }

    fn slot<'a>(
        &self,
        answer: &'a StateAnswer,
        of: Address,
        slot: B256,
    ) -> Option<&'a RpcAnswer<B256>> {
        let at = self.hints.slots.iter().position(|it| *it == (of, slot))?;
        answer.hinted_slots.get(at)
    }
}

type RpcAnswer<T> = Result<T, RpcFailure>;

/// A contract that was seen for the first time, before its names are known.
struct Found {
    address: Address,
    code: Code,
    slots: Vec<(B256, B256)>,
    /// Whose code it runs, and how it names that one.
    runs: Option<(ProxyPattern, Address)>,
    /// The beacon that said so.
    beacon: Option<Address>,
}

/// One command while it is answered.
pub(crate) struct Command<'a> {
    pub(crate) engine: &'a Engine,
    pub(crate) rpc: Arc<Rpc>,
    /// The block that the question names, as it was named.
    pub(crate) asked_at: BlockAt,
    /// The block everything is asked at. It has a hash from the first answer
    /// on.
    pub(crate) at: BlockRef,
    pub(crate) head: Option<Head>,
    /// Whether that block is final, when somebody said.
    pub(crate) is_final: Option<bool>,
    /// The block the answer is about, when it is not the one that is asked at.
    pub(crate) about: Option<Option<At>>,
    pub(crate) handles: &'a dyn Handles,
    /// When the one who asks stops waiting.
    pub(crate) until: Option<Instant>,
    names_until: Instant,
    /// What the question says of the contracts that it is about.
    wanted: BTreeMap<Address, Wanted>,
    contracts: BTreeMap<Address, Arc<Contract>>,
    /// Those of them that were looked at in the block of the answer.
    settled: BTreeSet<Address>,
    pub(crate) wallets: BTreeMap<Address, Wallet>,
    tokens: BTreeMap<Address, Option<Token>>,
    /// Accounts whose code the question takes to be another. What is known of
    /// the code that they have says nothing of that one.
    pub(crate) replaced: BTreeSet<Address>,
    /// Events whose whole signature is in the question.
    pub(crate) written: Vec<Event>,
    pub(crate) notes: Vec<String>,
    pub(crate) asked_ens: bool,
    /// The ENS names that the question has an address from, in its own words
    /// or by way of a handle.
    pub(crate) resolved: Vec<ResolvedName>,
    /// Whether every value has to be proven. The block is out of a checked
    /// header then, and nothing of a token is asked.
    pub(crate) only_proven: bool,
    /// Where contracts are asked when every value has to be proven. Without it
    /// none is asked then.
    pub(crate) proven: Option<OnProof<'a>>,
    /// The newest block, when the question is about an older one. A node need
    /// not have the state of that, and what it emitted can be told without.
    pub(crate) newest: Option<Head>,
    /// Whether the state of the block could not be had, so that no token can
    /// say what it was then.
    is_without_state: bool,
    /// In which blocks there are amounts, and what tokens said there.
    pub(crate) spans: Spans,
    /// What was said of code while its names were looked up, by its address and
    /// its hash, for a question that is about its source. It can be a megabyte,
    /// so no other keeps it.
    pub(crate) sources: Option<BTreeMap<(Address, B256), ethm_providers::Described>>,
}

/// Runs calls here on proven state.
pub(crate) struct OnProof<'a> {
    state: &'a State,
    header: Header,
    /// Whether all that was read so far is what somebody signed for.
    pub(crate) is_signed: bool,
}

impl OnProof<'_> {
    /// What calls return at the end of the block, in the form that a node says
    /// it in. A run that breaks a rule of the EVM is a revert with no bytes.
    fn answers(&mut self, calls: &[ContractCall]) -> Result<Vec<Called>, QueryError> {
        let of = |it: &ContractCall| {
            let (target, call) = (it.to, it.data.clone());
            (it.from, ViewSpec { target, call })
        };
        let specs: Vec<_> = calls.iter().map(of).collect();
        let runs = eval_calls_at(self.state, &self.header, &specs)?;
        self.is_signed &= runs.iter().all(|it| it.inputs == ValueGrade::Chain);
        let said = runs.into_iter().map(|it| match it.outcome {
            Outcome::Returned(bytes) => Called::Returned(bytes),
            Outcome::Reverted(bytes) => Called::Reverted(bytes),
            Outcome::Halted(_) => Called::Reverted(Bytes::new()),
        });
        Ok(said.collect())
    }
}

impl<'a> Command<'a> {
    /// Holds the command to a block with a checked header, and to what runs on
    /// its proven state.
    fn prove_on(&mut self, state: &'a State) -> Result<(), QueryError> {
        let newest = state.head()?.latest;
        let header = logs::checked_block(state, self.asked_at, &newest)?;
        self.hold_checked(&header);
        self.proven = Some(OnProof {
            state,
            header,
            is_signed: true,
        });
        Ok(())
    }
}

impl Command<'_> {
    /// Asks contracts at the end of the block of the answer, and of nobody but
    /// the state that was proven when the answer is held to that.
    pub(crate) fn ask_contracts(
        &mut self,
        calls: &[ContractCall],
        at: Pinned,
        needed: &Needed,
    ) -> Result<Vec<RpcAnswer<Called>>, QueryError> {
        match &mut self.proven {
            Some(proven) => Ok(proven.answers(calls)?.into_iter().map(Ok).collect()),
            None => Ok(self.beside_spans(needed, |rpc| rpc.call_batch(calls, at))),
        }
    }

    // --- The block ---

    /// The block as a node can be asked for it.
    pub(crate) fn find(&self, at: BlockAt) -> Result<BlockRef, QueryError> {
        match at {
            BlockAt::Is(at) => Ok(at),
            BlockAt::Back(back) => {
                let head = self.rpc.head(BlockRef::Latest)?.number;
                let number = at.number(head).ok_or_else(|| {
                    QueryError::Usage(format!(
                        "there is no block {back} before the newest one, which is {head}"
                    ))
                })?;
                Ok(BlockRef::Number(number))
            }
        }
    }

    /// Holds the rest of the command to the block with this head. A block that
    /// was checked is held for good: what a node says of its number and its
    /// time is no better than what its header says.
    pub(crate) fn hold(&mut self, head: Head) {
        if self.only_proven && self.head.is_some() {
            return;
        }
        self.at = BlockRef::At(head.pinned());
        self.head = Some(head);
    }

    /// Holds the command to a block that was checked, and to what is proven.
    pub(crate) fn hold_checked(&mut self, header: &Header) {
        self.hold(head_of(header));
        self.only_proven = true;
    }

    /// The hash of the block, once there is one.
    fn block_hash(&self) -> Option<B256> {
        match self.at {
            BlockRef::Hash(hash) | BlockRef::At(Pinned { hash, .. }) => Some(hash),
            _ => None,
        }
    }

    pub(crate) fn pin(&mut self) -> Result<Head, QueryError> {
        if let Some(head) = self.head {
            return Ok(head);
        }
        let head = self.rpc.head(self.at)?;
        self.hold(head);
        Ok(head)
    }

    // --- Targets ---

    /// The address that text stands for. A symbol that a token gives itself is
    /// no name: only a Label or ENS says which address is meant.
    pub(crate) fn address(&mut self, text: &str) -> Result<Resolved, QueryError> {
        let target = Target::read(text).map_err(QueryError::Usage)?;
        self.account(&target)
    }

    pub(crate) fn account(&mut self, target: &Target) -> Result<Resolved, QueryError> {
        let plain = |address| Resolved {
            name: String::new(),
            address,
            by: ResolvedBy::Label,
        };
        match target {
            Target::Account(address) => Ok(plain(*address)),
            Target::Handle(handle) => match self.handles.resolve(handle)? {
                Meant::Account(address, name) => {
                    let name = name.map(|name| ResolvedName { name, address });
                    self.came_from(&name);
                    Ok(plain(address))
                }
                Meant::View(view) => {
                    let target = view.call.spec.target;
                    let of_target = |it: &&ResolvedName| it.address == target;
                    self.came_from(view.resolved.iter().filter(of_target));
                    Ok(plain(target))
                }
                Meant::Transaction(_) => Err(QueryError::Usage(format!(
                    "{handle} is a transaction, and an account is needed here"
                ))),
                Meant::Write(_) => Err(HandleError::is_a_write(handle).into()),
                Meant::Event { .. } => Err(QueryError::Usage(format!(
                    "{handle} is an event, and an account is needed here"
                ))),
                Meant::Simulation(_) => Err(QueryError::Usage(format!(
                    "{handle} is a simulation, and an account is needed here"
                ))),
            },
            Target::Label(name) => match self.engine.labels.resolve(name, self.at)? {
                Resolution::Found(found) => Ok(found),
                Resolution::Nothing(_) => {
                    Err(QueryError::Usage(no_label(name, &self.engine.chain.name)))
                }
            },
            Target::Ens(name) => self.ens(name),
            Target::Transaction(_) | Target::Block(_) => Err(QueryError::Usage(
                "an account is needed here, and not a block or a transaction".into(),
            )),
        }
    }

    fn ens(&mut self, name: &str) -> Result<Resolved, QueryError> {
        let ens = self.engine.ens.as_ref().ok_or_else(|| {
            QueryError::Usage(format!("no node on mainnet is known to ask for {name}"))
        })?;
        self.asked_ens = true;
        let at = self.ens_block()?;
        match ens.resolve(name, at)? {
            Resolution::Found(found) => {
                self.came_from([&ResolvedName {
                    name: name.to_owned(),
                    address: found.address,
                }]);
                Ok(found)
            }
            Resolution::Nothing(step) => Err(QueryError::NoAddress(format!(
                "{name} stands for no address: {step}"
            ))),
        }
    }

    /// Notes the names that addresses in the question were given by.
    pub(crate) fn came_from<'n>(&mut self, names: impl IntoIterator<Item = &'n ResolvedName>) {
        for it in names {
            if !self.resolved.contains(it) {
                self.resolved.push(it.clone());
            }
        }
    }

    /// Those of them that are for an address in this call.
    pub(crate) fn resolved_in(&self, view: &ViewCall) -> Vec<ResolvedName> {
        let ViewSpec { target, call } = &view.spec;
        let has = |it: &&ResolvedName| {
            *target == it.address || call.windows(20).any(|bytes| bytes == it.address.as_slice())
        };
        self.resolved.iter().filter(has).cloned().collect()
    }

    /// The block to ask ENS at. ENS is on mainnet, so a block of another chain
    /// says nothing to it.
    pub(crate) fn ens_block(&mut self) -> Result<BlockRef, QueryError> {
        match self.engine.chain.chain_id == MAINNET.chain_id {
            true => self.pin().map(|head| BlockRef::At(head.pinned())),
            false => Ok(BlockRef::Latest),
        }
    }

    // --- Contracts ---

    /// Notes what a question says of a contract that it is about.
    pub(crate) fn wants(&mut self, address: Address, function: Option<FunctionName>) {
        let wanted = self.wanted.entry(address).or_default();
        wanted.functions.extend(function);
    }

    /// The same, when it is the one contract that the user named.
    pub(crate) fn is_target(&mut self, address: Address) {
        self.wanted.entry(address).or_default().is_target = true;
    }

    /// The contract whose code runs when an address is called: the one there,
    /// or the one that a wallet delegates to. None when the question gives the
    /// account other code, for that runs then and not what it delegates to.
    ///
    /// None too when a wallet delegates to a proxy that looks up in storage whose
    /// code to run. It looks in that of the wallet then, and what is known here
    /// is what it finds in its own.
    pub(crate) fn runs_at(&self, address: Address) -> Option<Arc<Contract>> {
        if self.has_other_code(address) {
            return None;
        }
        let Some(delegate) = self.wallets.get(&address).copied().flatten() else {
            return self.contract(address);
        };
        let holds = |it: &Arc<Contract>| {
            let running = it.running.as_ref();
            running.is_none_or(|it| it.pattern.is_in_code())
        };
        self.contract(delegate).filter(holds)
    }

    /// The contracts whose code these run as wallets, of those that were looked
    /// at.
    pub(crate) fn delegates_of(&self, accounts: &[Address]) -> Vec<Address> {
        let behind = accounts.iter().filter_map(|it| *self.wallets.get(it)?);
        behind.collect()
    }

    /// What is known of a contract, unless it runs code that the question
    /// takes to be another.
    pub(crate) fn contract(&self, address: Address) -> Option<Arc<Contract>> {
        let known = self.contracts.get(&address)?;
        (!self.is_replaced(address, known)).then(|| known.clone())
    }

    /// What was learned of a contract, whatever code the question gives it.
    pub(crate) fn learned_of(&self, address: Address) -> Option<Arc<Contract>> {
        self.contracts.get(&address).cloned()
    }

    /// Whether the question gives an account other code than it has.
    pub(crate) fn has_other_code(&self, address: Address) -> bool {
        let known = self.contracts.get(&address);
        self.replaced.contains(&address) || known.is_some_and(|it| self.is_replaced(address, it))
    }

    fn is_replaced(&self, address: Address, known: &Contract) -> bool {
        let behind = known.running.as_ref().map(|it| it.address);
        let mut codes = [Some(address), behind].into_iter().flatten();
        codes.any(|it| self.replaced.contains(&it))
    }

    /// What is kept of a contract, without asking anybody. It may be of
    /// another block, so [`Command::look`] has to go out beside the question.
    pub(crate) fn recall(&mut self, address: Address) -> Option<Arc<Contract>> {
        if let Some(known) = self.contract(address) {
            return Some(known);
        }
        let kept = self.kept(address)?;
        self.contracts.insert(address, kept.clone());
        Some(kept)
    }

    /// A chain on somebody's own machine can start again with other code at
    /// the same address, so nothing is kept of that.
    fn kept(&self, address: Address) -> Option<Arc<Contract>> {
        let kept = self.engine.contracts.get(&address);
        kept.filter(|it| self.rpc.is_public() && !self.is_replaced(address, it))
    }

    /// The slots of a contract that can say whose code it runs.
    fn slots(&self) -> Vec<B256> {
        let standard = self.engine.delegation.pointers(B256::ZERO);
        let standard = standard.into_iter().map(|(_, slot)| slot);
        let mut slots: Vec<B256> = standard
            .chain(self.engine.delegation.slots())
            .map(B256::from)
            .collect();
        slots.sort();
        slots.dedup();
        slots
    }

    /// What to look at beside a question, for all that is known of these
    /// contracts to be of its block. What a beacon has to say is one of the
    /// `questions`.
    pub(crate) fn look(&mut self, addresses: &[Address], questions: &mut Questions) -> Look {
        let mut look = Look {
            is_exact: self.block_hash().is_some(),
            ..Look::default()
        };
        let slots = self.slots();
        let addresses: BTreeSet<Address> = addresses.iter().copied().collect();
        for address in addresses {
            if self.settled.contains(&address) {
                continue;
            }
            let mut codes = vec![address];
            match self.recall(address) {
                Some(known) => {
                    codes.extend(known.running.as_ref().map(|it| it.address));
                    if let Some(beacon) = known.beacon {
                        questions.ask(ContractCall::new(beacon, IMPLEMENTATION));
                    }
                    look.known.push(address);
                }
                None => look.fresh.push(address),
            }
            for code in codes {
                if !look.hints.codes.contains(&code) {
                    look.hints.codes.push(code);
                }
            }
            let slots = slots.iter().map(|slot| (address, *slot));
            look.hints.slots.extend(slots);
        }
        look
    }

    /// Takes in what [`Command::look`] saw. False when a contract that was
    /// known runs other code now, or when nobody said: then it is known no
    /// more, and the question has to be asked again.
    pub(crate) fn looked(
        &mut self,
        look: &Look,
        answer: &StateAnswer,
        questions: &Questions,
    ) -> Result<bool, QueryError> {
        let mut is_same = true;
        for address in &look.known {
            let known = self.contract(*address);
            if !known.is_some_and(|it| is_still(*address, &it, look, answer, questions)) {
                is_same = false;
                self.contracts.remove(address);
                self.engine.contracts.forget(address);
            } else if look.is_exact {
                self.settled.insert(*address);
            }
        }
        self.learned(look, answer)?;
        if look.is_exact {
            self.settled.extend(&look.fresh);
        }
        Ok(is_same)
    }

    /// Learns what is at addresses that nothing is known of yet. Nothing is
    /// asked when something is known of all of them.
    pub(crate) fn learn(&mut self, addresses: &[Address]) -> Result<(), QueryError> {
        let mut fresh = addresses.to_vec();
        fresh.retain(|it| self.recall(*it).is_none() && !self.wallets.contains_key(it));
        self.settle(&fresh)
    }

    /// Whether nothing is known of an address that was not seen in the block of
    /// the answer.
    pub(crate) fn is_settled(&self, address: Address) -> bool {
        self.settled.contains(&address)
            || !(self.contracts.contains_key(&address) || self.wallets.contains_key(&address))
    }

    /// Drops what is known of contracts and was not seen in the block of the
    /// answer, for an answer that goes on without it.
    pub(crate) fn drop_unsettled(&mut self) {
        self.contracts.retain(|it, _| self.settled.contains(it));
    }

    /// Learns what is at addresses, in the block of the answer once that has a
    /// hash.
    pub(crate) fn settle(&mut self, addresses: &[Address]) -> Result<(), QueryError> {
        self.settled(|command| {
            let mut questions = Questions::default();
            let look = command.look(addresses, &mut questions);
            if look.is_empty() {
                return Ok(Some(()));
            }
            let query = StateQuery {
                calls: questions.calls.clone(),
                hints: look.hints.clone(),
                ..StateQuery::default()
            };
            let mut answer = command.rpc.glance(command.at, &query)?;
            command.hold(answer.head);
            questions.hear(std::mem::take(&mut answer.calls));
            let is_same = command.looked(&look, &answer, &questions)?;
            Ok(is_same.then_some(()))
        })
    }

    /// Asks for something while [`Command::settle`] learns what is at
    /// addresses. It is for what does not depend on that.
    ///
    /// A check that failed is said before anything else that went wrong. What
    /// a node does not have can be answered without proof, and that must not
    /// take the place of a proof that does not hold.
    pub(crate) fn settle_beside<T: Send>(
        &mut self,
        addresses: &[Address],
        beside: impl FnOnce(&Rpc) -> Result<T, QueryError> + Send,
    ) -> Result<Result<T, QueryError>, QueryError> {
        let rpc = self.rpc.clone();
        let (settled, came) = thread::scope(|scope| {
            let beside = scope.spawn(move || beside(&rpc));
            (self.settle(addresses), beside.join())
        });
        let came = came.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        match came {
            Err(error) if error.is_failed_check() => Err(error),
            came => settled.map(|()| came),
        }
    }

    /// Those of these addresses that this session has met before.
    pub(crate) fn met_before(&mut self, addresses: &[Address]) -> Vec<Address> {
        let mine: BTreeSet<Address> = self.handles.accounts().into_iter().collect();
        let mut met = addresses.to_vec();
        met.retain(|it| mine.contains(it) && self.recall(*it).is_some());
        met
    }

    /// Takes in what the session has met of these addresses. An answer goes
    /// without their names when nobody says whether they still hold.
    pub(crate) fn meet(&mut self, addresses: &[Address]) {
        let met = self.met_before(addresses);
        if let Err(error) = self.settle(&met) {
            self.drop_unsettled();
            self.note(&format!("some names are missing: {error}"));
        }
    }

    /// Learns the contracts that a look saw for the first time: whose code
    /// they run, and the names for it.
    fn learned(&mut self, look: &Look, answer: &StateAnswer) -> Result<(), QueryError> {
        let missing = "each was asked";
        let mut found = Vec::new();
        for address in &look.fresh {
            let code = look.code(answer, *address).expect(missing).clone()?;
            let code = Code::new(code);
            let mut slots = Vec::new();
            for slot in self.slots() {
                let value = look.slot(answer, *address, slot).expect(missing);
                slots.push((slot, value.clone()?));
            }
            let delegate = in_code(code.bytes());
            if code.bytes().is_empty() || matches!(delegate, Some((ProxyPattern::Delegation, _))) {
                self.wallets.insert(*address, delegate.map(|(_, to)| to));
                continue;
            }
            self.wallets.remove(address);
            let pointers = self.engine.delegation.pointers(code.hash());
            let value = |slot: B256| slots.iter().find(|it| it.0 == slot).map(|it| it.1);
            let values = pointers.iter().map(|(_, slot)| value(B256::from(*slot)));
            let values: Vec<_> = values.map(|it| it.unwrap_or_default().into()).collect();
            let runs = delegate.or_else(|| pointed(&pointers, &values));
            let beacon = runs.filter(|it| it.0 == ProxyPattern::Beacon);
            found.push(Found {
                address: *address,
                code,
                slots,
                runs,
                beacon: beacon.map(|it| it.1),
            });
        }
        if found.is_empty() {
            return Ok(());
        }
        self.follow_beacons(&mut found)?;
        let behind: Vec<Address> = found.iter().filter_map(|it| Some(it.runs?.1)).collect();
        let behind = self.codes(&behind)?;

        let mut wanted = Vec::new();
        for it in &found {
            let of = self.wanted.get(&it.address).cloned().unwrap_or_default();
            wanted.push(match it.runs {
                None => Some((it.address, it.code.clone(), of)),
                Some((_, to)) => behind.get(&to).map(|code| (to, code.clone(), of)),
            });
        }
        let names = self.names(wanted);
        for (it, mut names) in found.into_iter().zip(names) {
            let address = it.address;
            if let Some(names) = &mut names
                && it.runs.is_some()
                && names.origin == NameOrigin::LocalAbi
                && let Some(own) = self.engine.abis.built_here(address, &it.code)
            {
                names.beside(own.abi);
            }
            let contract = Arc::new(Contract {
                code: CodeCard::of(&it.code),
                slots: it.slots,
                beacon: it.beacon,
                running: it.runs.map(|(pattern, address)| Running {
                    pattern,
                    address,
                    code: behind.get(&address).map(CodeCard::of),
                }),
                names,
            });
            // Without names it may only be that nobody answered in time.
            if self.rpc.is_public() && contract.names.is_some() {
                self.engine.contracts.keep(address, contract.clone());
            }
            self.contracts.insert(address, contract);
        }
        Ok(())
    }

    /// A beacon says by a function whose code runs, and the contracts behind
    /// it take that one.
    fn follow_beacons(&mut self, found: &mut [Found]) -> Result<(), QueryError> {
        let mut questions = Questions::default();
        for beacon in found.iter().filter_map(|it| it.beacon) {
            questions.ask(ContractCall::new(beacon, IMPLEMENTATION));
        }
        if questions.calls.is_empty() {
            return Ok(());
        }
        let at = self.pin()?.pinned();
        questions.hear(self.rpc.call_batch(&questions.calls, at));
        for it in found {
            let Some(beacon) = it.beacon else { continue };
            let said = questions.answer_to(&ContractCall::new(beacon, IMPLEMENTATION));
            let said = said.expect("each was asked").clone()?;
            // One that names nothing leaves a proxy that runs nothing.
            it.runs = implementation(&said).map(|to| (ProxyPattern::Beacon, to));
        }
        Ok(())
    }

    /// The code at addresses, for those that have some.
    fn codes(&mut self, addresses: &[Address]) -> Result<BTreeMap<Address, Code>, QueryError> {
        let mut accounts = addresses.to_vec();
        accounts.sort();
        accounts.dedup();
        if accounts.is_empty() {
            return Ok(BTreeMap::new());
        }
        let query = StateQuery {
            hints: Hints {
                codes: accounts,
                ..Hints::default()
            },
            ..StateQuery::default()
        };
        let at = BlockRef::At(self.pin()?.pinned());
        let answer = self.rpc.read(at, &query)?;
        let mut codes = BTreeMap::new();
        for (address, code) in query.hints.codes.iter().zip(answer.hinted_codes) {
            let code = code?;
            if !code.is_empty() {
                codes.insert(*address, Code::new(code));
            }
        }
        Ok(codes)
    }

    /// The names for code, from whoever answers in time.
    fn names(&mut self, wanted: Vec<Option<(Address, Code, Wanted)>>) -> Vec<Option<Names>> {
        let mut names: Vec<Option<Names>> = vec![None; wanted.len()];
        let holder =
            |it: &Option<(Address, Code, _)>| Some((it.as_ref()?.0, it.as_ref()?.1.hash()));
        let holders: Vec<Option<(Address, B256)>> = wanted.iter().map(holder).collect();
        let work: Vec<_> = wanted.into_iter().enumerate().collect();
        let work: Vec<_> = work
            .into_iter()
            .filter_map(|(at, it)| Some((at, it?)))
            .collect();
        let mut waiting = work.len();
        let (send, heard) = mpsc::channel();
        let work = Arc::new(Mutex::new(work.into_iter()));
        for _ in 0..waiting.min(LOOKUPS) {
            let (abis, chain_id) = (self.engine.abis.clone(), self.engine.chain.chain_id);
            let (send, work) = (send.clone(), work.clone());
            let until = self.names_until;
            // One that comes too late is still kept for the next command, and
            // none is begun once nobody waits for it.
            thread::spawn(move || {
                let next = || {
                    let next = work.lock().unwrap_or_else(PoisonError::into_inner).next();
                    next.filter(|_| Instant::now() < until)
                };
                while let Some((at, (address, code, wanted))) = next() {
                    let looked = abis.contract(chain_id, address, &code, &wanted);
                    let _ = send.send((at, looked));
                }
            });
        }
        while waiting > 0 {
            let left = self.names_until.saturating_duration_since(Instant::now());
            let Ok((at, looked)) = heard.recv_timeout(left) else {
                self.note("the names were not there in time, ask again to have them");
                break;
            };
            waiting -= 1;
            let described = self.heard(looked);
            if let (Some(sources), Some(it), Some(holder)) =
                (&mut self.sources, &described, holders[at])
            {
                sources.insert(holder, it.clone());
            }
            names[at] = described.map(Names::from);
        }
        names
    }

    fn heard<T>(&mut self, looked: Looked<T>) -> T {
        for silent in looked.silent {
            self.note(&format!("some names may be missing: {silent}"));
        }
        looked.found
    }

    /// Who the code with this hash is from, with its source. The names of a
    /// contract are kept without that, so it is looked up for who asks. The
    /// node is asked for the code again then, and must say the same.
    pub(crate) fn described(
        &mut self,
        holder: Address,
        code_hash: B256,
    ) -> Result<Option<ethm_providers::Described>, QueryError> {
        let sources = self.sources.as_mut();
        let said = sources.and_then(|it| it.remove(&(holder, code_hash)));
        if let Some(said) = said.filter(|it| !it.files.is_empty()) {
            return Ok(Some(said));
        }
        let code = self.codes(&[holder])?.remove(&holder);
        let Some(code) = code.filter(|it| it.hash() == code_hash) else {
            return Err(self.unsettled());
        };
        let looked = self
            .engine
            .abis
            .source(self.engine.chain.chain_id, holder, &code);
        Ok(self.heard(looked))
    }

    /// The signatures that a database has for selectors.
    pub(crate) fn signatures(&mut self, wanted: Vec<Selector>) -> BTreeMap<Selector, Vec<String>> {
        if wanted.is_empty() {
            return BTreeMap::new();
        }
        let (send, heard) = mpsc::channel();
        let abis = self.engine.abis.clone();
        thread::spawn(move || {
            let _ = send.send(abis.signatures(&wanted));
        });
        let left = self.names_until.saturating_duration_since(Instant::now());
        let left = left.min(SIGNATURES_WITHIN);
        match heard.recv_timeout(left) {
            Ok(looked) => self.heard(looked),
            Err(_) => {
                self.note("the signatures were not there in time, ask again to have them");
                BTreeMap::new()
            }
        }
    }

    /// Gives the names of an answer that took long the time that those of every
    /// other have, as far as somebody waits for it.
    pub(crate) fn wait_for_signatures(&mut self) {
        let soon = Instant::now() + SIGNATURES_WITHIN;
        let soon = self.until.map_or(soon, |until| until.min(soon));
        self.names_until = self.names_until.max(soon);
    }

    /// Says once what the answer goes without.
    pub(crate) fn note(&mut self, text: &str) {
        if !self.notes.iter().any(|it| it == text) {
            self.notes.push(text.into());
        }
    }

    /// Runs `ask` again when a contract in it changed in between.
    pub(crate) fn settled<T>(
        &mut self,
        mut ask: impl FnMut(&mut Self) -> Result<Option<T>, QueryError>,
    ) -> Result<T, QueryError> {
        for _ in 0..AGAIN {
            match ask(self) {
                Ok(Some(answer)) => return Ok(answer),
                Ok(None) => {}
                Err(QueryError::Node(failure)) if failure.failure == Failure::TooOld => {
                    self.go_on_without_state(failure)?;
                }
                Err(error) => return Err(error),
            }
        }
        Err(self.unsettled())
    }

    /// The node contradicts itself about the block of the answer.
    fn unsettled(&self) -> QueryError {
        QueryError::Provider(ProviderError::Odd {
            provider: self.rpc.node(),
            problem: "it says another thing of whose code runs each time it is asked".into(),
        })
    }

    /// Names what an older block emitted by what there is now, when nobody has
    /// the state of that block. An amount is not scaled then: its token could
    /// have had other decimals.
    fn go_on_without_state(&mut self, failure: RpcFailure) -> Result<(), QueryError> {
        let Some(newest) = self.newest.take() else {
            return Err(failure.into());
        };
        let number = self.head.map_or(newest.number, |head| head.number);
        self.hold(newest);
        // What is proven is of its own block still, and only the names are not.
        self.at = BlockRef::At(newest.pinned());
        self.settled.clear();
        self.is_without_state = true;
        self.note(&format!(
            "the node has no state of block {number} any more, so the names are of the newest block and amounts are whole numbers: name an archive node with --rpc"
        ));
        Ok(())
    }

    // --- Tokens ---

    /// Whether what a contract said is kept for the next question. What is kept
    /// has no place for who said it, so nothing is when an archive was of help:
    /// the next answer would have its word and not its name (ADR 0020). Nor is
    /// it on somebody's own machine, where a block can be changed.
    pub(crate) fn keeps_what_was_said(&self) -> bool {
        let archives = self.rpc.asked_archives();
        self.rpc.is_public() && !archives.iter().any(|it| it.answered)
    }

    /// What a token said of itself in this block. The outer None is for one
    /// that was not asked, and the inner one for one that has no decimals.
    fn said(&self, address: Address) -> Option<Option<Token>> {
        if address.is_zero() {
            return Some(Some(Token::native(&self.engine.chain)));
        }
        if self.has_no_units() {
            return Some(None);
        }
        if self.proven.is_some() {
            return self.tokens.get(&address).cloned();
        }
        self.tokens.get(&address).cloned().or_else(|| {
            let kept = self.engine.tokens.get(&(self.block_hash()?, address));
            // A block of a chain on somebody's own machine can be changed.
            kept.filter(|_| self.rpc.is_public())
        })
    }

    /// Whether no token is asked what it is, and every amount is a whole
    /// number.
    pub(crate) fn has_no_units(&self) -> bool {
        (self.only_proven && self.proven.is_none()) || self.is_without_state
    }

    /// Leaves the amounts of a token whole numbers for the rest of the answer.
    pub(crate) fn take_unit(&mut self, token: Address) {
        self.tokens.insert(token, None);
    }

    /// The token at an address. None when it has no decimals, or when nobody
    /// said.
    pub(crate) fn token(&self, address: Address) -> Option<Token> {
        self.said(address).flatten()
    }

    /// Asks a token what it is, unless it said so in this block.
    pub(crate) fn ask_token(&self, questions: &mut Questions, token: Address) {
        if self.said(token).is_none() {
            questions.ask_token(token);
        }
    }

    /// Asks what a rule has to know, beside the question that it is for.
    pub(crate) fn ask_rule(&self, questions: &mut Questions, rule: &Rule, place: &Place<'_>) {
        for token in rule.tokens(place) {
            self.ask_token(questions, token);
        }
        let asked = match self.has_no_units() {
            true => Vec::new(),
            false => rule.questions(place),
        };
        for question in asked {
            let named = self.engine.named.get(&(question.to, question.data.clone()));
            questions.ask(question);
            // They are most likely the same again.
            for token in named.unwrap_or_default() {
                self.ask_token(questions, token);
            }
        }
    }

    pub(crate) fn hear_tokens(&mut self, questions: &Questions) {
        for (address, token) in questions.tokens() {
            if let Some(hash) = self.block_hash()
                && self.keeps_what_was_said()
                && self.proven.is_none()
            {
                self.engine.tokens.keep((hash, address), token.clone());
            }
            // One that lost its unit in this answer does not get it back.
            self.tokens.entry(address).or_insert(token);
        }
    }

    /// Asks the tokens that contracts named what they are, unless each of them
    /// said so already, and beside it what decimals they had where they are
    /// needed.
    pub(crate) fn learn_named(
        &mut self,
        named: Vec<(ContractCall, Address)>,
        needed: &Needed,
    ) -> Result<(), QueryError> {
        let mut by_question: BTreeMap<(Address, Bytes), Vec<Address>> = BTreeMap::new();
        let mut questions = Questions::default();
        let is_open = named.iter().any(|(_, token)| self.said(*token).is_none());
        for (question, token) in named {
            if is_open && !token.is_zero() {
                questions.ask_token(token);
            }
            let of = by_question.entry((question.to, question.data));
            of.or_default().push(token);
        }
        for (question, tokens) in by_question {
            self.engine.named.keep(question, tokens);
        }
        if questions.calls.is_empty() {
            return Ok(());
        }
        let at = self.pin()?.pinned();
        let calls = questions.calls.clone();
        let said = self.ask_contracts(&calls, at, needed)?;
        questions.hear(said);
        self.hear_tokens(&questions);
        if let Some(failure) = questions.unanswered() {
            self.note(&format!("not every token was read: {failure}"));
        }
        Ok(())
    }

    // --- What goes into an answer ---

    pub(crate) fn label(&self, address: Address) -> Option<String> {
        let names = self.engine.labels.reverse(&[address], self.at);
        names.ok()?.pop().flatten()
    }

    /// The contract as the Unit Rules see it. `pool` is what may name a pool.
    pub(crate) fn place<'l>(
        &self,
        contract: Address,
        label: Option<&'l str>,
        pool: Option<B256>,
    ) -> Place<'l> {
        let positions = self.engine.labels.resolve(POSITIONS, self.at);
        Place {
            contract,
            label,
            positions: match positions {
                Ok(Resolution::Found(found)) => Some(found.address),
                _ => None,
            },
            pool,
        }
    }

    /// An account with the name it has: its Label, or that of its source when
    /// this command knows it. See [`Command::meet`].
    pub(crate) fn party(&self, address: Address) -> Party {
        let of_label = self.label(address).map(|text| Named {
            text,
            origin: NameOrigin::Label,
        });
        let of_source = self.contract(address).and_then(|it| {
            let names = it.names.as_ref().filter(|it| !it.name.is_empty())?;
            Some(Named {
                text: names.name.clone(),
                origin: names.origin,
            })
        });
        let name = match (of_label, of_source) {
            // The two agree, and the source says more.
            (Some(label), Some(source)) if label.text == source.text => Some(source),
            (label, source) => label.or(source),
        };
        Party { address, name }
    }

    /// The contracts this session has met that have an error with this
    /// selector, for one that comes from further down than the contract that
    /// was called.
    fn met_with_error(&mut self, selector: FixedBytes<4>) -> Vec<Arc<Contract>> {
        let has_it = |it: &Address| {
            let known = self.contract(*it).or_else(|| self.kept(*it));
            let names = known.as_ref().and_then(|it| it.names.as_ref());
            names.is_some_and(|it| it.abi.errors().any(|it| it.selector() == selector))
        };
        let accounts = self.handles.accounts().into_iter();
        let accounts: Vec<Address> = accounts.filter(has_it).collect();
        self.meet(&accounts);
        accounts
            .iter()
            .filter_map(|it| self.contract(*it))
            .collect()
    }

    pub(crate) fn finish(self, data: Data, names: Vec<Option<NameWord>>) -> Answer {
        let asked_at = self.head.map(|head| At {
            number: head.number,
            hash: head.hash,
            time: Some(head.timestamp),
            is_final: self.is_final,
        });
        let at = self.about.unwrap_or(asked_at);
        // Nothing here was checked, whoever said it.
        let mut trust = Trust::of(self.rpc.node(), [ValueWord::Rpc], names);
        trust.notes = self.notes;
        trust.asked_too(self.rpc.asked_archives());
        Answer {
            chain: ChainId(self.engine.chain.chain_id),
            at,
            trust,
            resolved: self.resolved,
            data,
        }
    }
}

/// Whether all that says whose code a contract runs is what it was.
fn is_still(
    address: Address,
    known: &Contract,
    look: &Look,
    answer: &StateAnswer,
    questions: &Questions,
) -> bool {
    let runs = |of: Address, code: Option<&CodeCard>| match look.code(answer, of) {
        Some(Ok(said)) => {
            let said = (!said.is_empty()).then(|| Code::new(said.clone()).hash());
            said == code.map(|it| it.hash)
        }
        _ => false,
    };
    let holds = |(slot, value): &(B256, B256)| matches!(look.slot(answer, address, *slot), Some(Ok(said)) if said == value);
    let behind = known.running.as_ref();
    let is_named = known.beacon.is_none_or(|beacon| {
        let said = questions.answer_to(&ContractCall::new(beacon, IMPLEMENTATION));
        match said {
            Some(Ok(said)) => implementation(said) == behind.map(|it| it.address),
            _ => false,
        }
    });
    is_named
        && runs(address, Some(&known.code))
        && known.slots.iter().all(holds)
        && behind.is_none_or(|it| runs(it.address, it.code.as_ref()))
}

/// The address that a beacon gives.
fn implementation(said: &Called) -> Option<Address> {
    match said {
        Called::Returned(bytes) => crate::units::address_in(bytes, 0).filter(|it| !it.is_zero()),
        Called::Reverted(_) => None,
    }
}

/// What to say of a word that is no Label.
pub fn no_label(name: &str, chain: &str) -> String {
    format!(
        "`{name}` is no label on {chain}: give its address. A symbol is not enough, since any token can have it"
    )
}

/// An error by the ABIs in their order, and then by a database.
pub(crate) fn error_of(
    command: &mut Command<'_>,
    data: &[u8],
    callee: Option<&Contract>,
) -> Option<crate::answer::DecodedError> {
    let none = |_: FixedBytes<4>| Vec::new();
    let callee: Vec<Origined<'_>> = callee.and_then(Contract::abi).into_iter().collect();
    if let Some(known) = crate::decode::error(data, &callee, &none) {
        return Some(known);
    }
    let selector = crate::decode::selector(data)?;
    let session = command.met_with_error(selector);
    let abis = session.iter().filter_map(|it| it.abi());
    let abis: Vec<Origined<'_>> = abis.collect();
    if let Some(known) = crate::decode::error(data, &abis, &none) {
        return Some(known);
    }
    let selector = Selector::Function(selector);
    let known = command.signatures(vec![selector]);
    let known = |_: FixedBytes<4>| known.get(&selector).cloned().unwrap_or_default();
    crate::decode::error(data, &[], &known)
}
