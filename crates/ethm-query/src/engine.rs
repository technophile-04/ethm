//! The one who is asked, and how one command finds out what it needs.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes, FixedBytes, bytes};
use ethm_providers::{
    AbiLookup, BlockRef, Called, ChainId, ChainProfile, Code, ContractCall, FunctionName, Head,
    Hints, Labels, Looked, MAINNET, NameOrigin, NameProvider, Pinned, ProviderError, Resolution,
    Resolved, ResolvedBy, Rpc, RpcFailure, Selector, StateAnswer, StateQuery, Wanted,
};
use ethm_state::{DelegationRules, ProxyPattern, in_code, pointed};

use crate::{
    amount::Token,
    answer::{Answer, At, CodeCard, Data, Named, NamedView, Party},
    badge::{NameWord, Trust, ValueWord},
    call::Calls,
    decode::Origined,
    known::{Contract, Memory, Names, Questions, Running},
    target::Target,
    units::{POSITIONS, Place, Rule, UnitRules},
};

/// `implementation()`, which a beacon answers.
const IMPLEMENTATION: Bytes = bytes!("5c60da1b");
/// The longest a command waits for names. An answer goes without them.
const NAMES_WITHIN: Duration = Duration::from_secs(5);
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
}

/// Answers `show` and `call` for one chain by what a node says.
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
    named: Arc<Memory<(Address, Bytes), Vec<Address>>>,
}

/// What a handle names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Meant {
    /// An account.
    Account(Address),
    /// A transaction.
    Transaction(B256),
    /// A call with its arguments.
    View(Box<NamedView>),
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

/// The handles of one session.
pub trait Handles {
    /// What a handle such as `@c1` names on this chain.
    fn resolve(&self, handle: &str) -> Result<Meant, HandleError>;

    /// The accounts that have a handle. What was learned of these alone gives
    /// names to an answer that does not ask for them, so that no session sees
    /// what another one did.
    fn accounts(&self) -> Vec<Address>;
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
}

/// What every question has.
#[derive(Clone, Copy)]
pub struct Asked<'a> {
    /// The block to answer at.
    pub at: BlockRef,
    /// The handles of the session.
    pub handles: &'a dyn Handles,
    /// When the one who asks stops waiting.
    pub until: Option<Instant>,
}

/// Why there is no answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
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
    /// The node did not answer.
    #[error(transparent)]
    Node(#[from] RpcFailure),
    /// Somebody else that is needed did not.
    #[error(transparent)]
    Provider(ProviderError),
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
        }
    }

    /// What is this?
    pub fn show(&self, target: &Target, asked: &Asked<'_>) -> Result<Answer, QueryError> {
        self.command(asked).show(target)
    }

    /// What do these functions return? All of them at one block. A call that
    /// fails takes nothing from the others.
    pub fn call(&self, calls: &Calls, asked: &Asked<'_>) -> Result<Answer, QueryError> {
        self.command(asked).call(calls)
    }

    fn command<'a>(&'a self, asked: &Asked<'a>) -> Command<'a> {
        let now = Instant::now();
        let left = asked
            .until
            .map(|until| until.saturating_duration_since(now));
        let wait = left.map_or(NAMES_WITHIN, |left| {
            left.saturating_sub(FOR_THE_NODE).min(NAMES_WITHIN)
        });
        Command {
            engine: self,
            rpc: self.rpc.for_command(),
            at: asked.at,
            head: None,
            is_final: (asked.at == BlockRef::Finalized).then_some(true),
            about: None,
            handles: asked.handles,
            names_until: now + wait,
            wanted: BTreeMap::new(),
            contracts: BTreeMap::new(),
            settled: BTreeSet::new(),
            wallets: BTreeMap::new(),
            tokens: BTreeMap::new(),
            notes: Vec::new(),
            asked_ens: false,
        }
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
    pub(crate) rpc: Rpc,
    /// The block everything is asked at. It has a hash from the first answer
    /// on.
    pub(crate) at: BlockRef,
    pub(crate) head: Option<Head>,
    /// Whether that block is final, when somebody said.
    pub(crate) is_final: Option<bool>,
    /// The block the answer is about, when it is not the one that is asked at.
    pub(crate) about: Option<Option<At>>,
    pub(crate) handles: &'a dyn Handles,
    names_until: Instant,
    /// What the question says of the contracts that it is about.
    wanted: BTreeMap<Address, Wanted>,
    contracts: BTreeMap<Address, Arc<Contract>>,
    /// Those of them that were looked at in the block of the answer.
    settled: BTreeSet<Address>,
    pub(crate) wallets: BTreeMap<Address, Wallet>,
    tokens: BTreeMap<Address, Option<Token>>,
    pub(crate) notes: Vec<String>,
    pub(crate) asked_ens: bool,
}

impl Command<'_> {
    // --- The block ---

    /// Holds the rest of the command to the block with this head.
    pub(crate) fn hold(&mut self, head: Head) {
        self.at = BlockRef::At(head.pinned());
        self.head = Some(head);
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
                Meant::Account(address) => Ok(plain(address)),
                Meant::View(view) => Ok(plain(view.call.spec.target)),
                Meant::Transaction(_) => Err(QueryError::Usage(format!(
                    "{handle} is a transaction, and an account is needed here"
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
            Resolution::Found(found) => Ok(found),
            Resolution::Nothing(step) => Err(QueryError::NoAddress(format!(
                "{name} stands for no address: {step}"
            ))),
        }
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

    pub(crate) fn contract(&self, address: Address) -> Option<Arc<Contract>> {
        self.contracts.get(&address).cloned()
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
        kept.filter(|_| self.rpc.is_public())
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
        for (it, names) in found.into_iter().zip(names) {
            let address = it.address;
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
            names[at] = self.heard(looked).map(Names::from);
        }
        names
    }

    fn heard<T>(&mut self, looked: Looked<T>) -> T {
        for silent in looked.silent {
            self.note(&format!("some names may be missing: {silent}"));
        }
        looked.found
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
        match heard.recv_timeout(left) {
            Ok(looked) => self.heard(looked),
            Err(_) => {
                self.note("the signatures were not there in time, ask again to have them");
                BTreeMap::new()
            }
        }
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
            if let Some(answer) = ask(self)? {
                return Ok(answer);
            }
        }
        Err(QueryError::Provider(ProviderError::Odd {
            provider: self.rpc.node(),
            problem: "it says another thing of whose code runs each time it is asked".into(),
        }))
    }

    // --- Tokens ---

    /// What a token said of itself in this block. The outer None is for one
    /// that was not asked, and the inner one for one that has no decimals.
    fn said(&self, address: Address) -> Option<Option<Token>> {
        if address.is_zero() {
            return Some(Some(Token::native(&self.engine.chain)));
        }
        self.tokens.get(&address).cloned().or_else(|| {
            let kept = self.engine.tokens.get(&(self.block_hash()?, address));
            // A block of a chain on somebody's own machine can be changed.
            kept.filter(|_| self.rpc.is_public())
        })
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
        for question in rule.questions(place) {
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
                && self.rpc.is_public()
            {
                self.engine.tokens.keep((hash, address), token.clone());
            }
            self.tokens.insert(address, token);
        }
    }

    /// Asks the tokens that contracts named, and were not asked yet, what they
    /// are.
    pub(crate) fn learn_named(
        &mut self,
        named: Vec<(ContractCall, Address)>,
    ) -> Result<(), QueryError> {
        let mut by_question: BTreeMap<(Address, Bytes), Vec<Address>> = BTreeMap::new();
        let mut questions = Questions::default();
        for (question, token) in named {
            self.ask_token(&mut questions, token);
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
        questions.hear(self.rpc.call_batch(&questions.calls, at));
        self.hear_tokens(&questions);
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
        Answer {
            chain: ChainId(self.engine.chain.chain_id),
            at,
            trust,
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
