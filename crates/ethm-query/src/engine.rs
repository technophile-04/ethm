//! The one who is asked, and how one command finds out what it needs.

use std::{
    collections::BTreeMap,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes, FixedBytes, bytes};
use ethm_providers::{
    AbiLookup, BlockRef, ChainId, ChainProfile, Code, ContractCall, Head, Hints, Labels, Looked,
    MAINNET, NameOrigin, NameProvider, ProviderError, Resolution, Resolved, ResolvedBy, Rpc,
    RpcFailure, Selector, StateAnswer, StateQuery,
};
use ethm_state::{DelegationRules, ProxyPattern, in_code, pointed};
use ethm_views::ViewCall;

use crate::{
    amount::Token,
    answer::{Answer, At, CodeCard, Data, Named, Party},
    badge::{NameWord, Trust, ValueWord},
    call::Calls,
    decode::Origined,
    known::{Contract, Memory, Names, Questions, Running},
    target::Target,
    units::{POSITIONS, Place, UnitRules},
};

/// `implementation()`, which a beacon answers.
const IMPLEMENTATION: Bytes = bytes!("5c60da1b");
/// The longest a command waits for names. An answer goes without them.
const NAMES_WITHIN: Duration = Duration::from_secs(5);
/// What is left of a deadline for the node after the names were waited for.
const FOR_THE_NODE: Duration = Duration::from_secs(2);
/// How often a contract that changes while it is read is learned again.
const AGAIN: usize = 3;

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
/// It keeps what does not change: the code at an address, the names for it,
/// and what a token calls itself. Balances, slots and what a function returns
/// are asked for by every command, all at one block.
pub struct Engine {
    pub(crate) chain: ChainProfile,
    rpc: Arc<Rpc>,
    abis: Arc<AbiLookup>,
    pub(crate) labels: Labels,
    pub(crate) ens: Option<Arc<dyn NameProvider>>,
    pub(crate) units: Arc<UnitRules>,
    delegation: Arc<DelegationRules>,
    contracts: Arc<Memory<Arc<Contract>>>,
    tokens: Arc<Memory<Option<Token>>>,
}

/// What a handle names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Meant {
    /// An account.
    Account(Address),
    /// A transaction.
    Transaction(B256),
    /// A call with its arguments.
    View(Box<ViewCall>),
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
            contracts: BTreeMap::new(),
            wallets: BTreeMap::new(),
            tokens: BTreeMap::new(),
            notes: Vec::new(),
            asked_ens: false,
        }
    }
}

/// An account with no code of its own, and whose code it runs.
pub(crate) type Wallet = Option<Address>;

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
    contracts: BTreeMap<Address, Arc<Contract>>,
    pub(crate) wallets: BTreeMap<Address, Wallet>,
    pub(crate) tokens: BTreeMap<Address, Option<Token>>,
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
                Meant::View(view) => Ok(plain(view.spec.target)),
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

    pub(crate) fn contract(&self, address: Address) -> Option<Arc<Contract>> {
        self.contracts.get(&address).cloned()
    }

    /// What is kept of a contract, without asking anybody.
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
        let kept = self.engine.contracts.get(address);
        kept.filter(|_| self.rpc.is_public())
    }

    fn is_known(&mut self, address: Address) -> bool {
        self.wallets.contains_key(&address) || self.recall(address).is_some()
    }

    /// The slots of a contract that can say whose code it runs.
    fn slots(&self, address: Address) -> Vec<(Address, B256)> {
        let standard = self.engine.delegation.pointers(B256::ZERO);
        let standard = standard.into_iter().map(|(_, slot)| slot);
        let mut slots: Vec<B256> = standard
            .chain(self.engine.delegation.slots())
            .map(B256::from)
            .collect();
        slots.sort();
        slots.dedup();
        slots.into_iter().map(|slot| (address, slot)).collect()
    }

    /// Those that are not known yet, as things to look at beside a question.
    pub(crate) fn unknown(&mut self, addresses: &[Address]) -> Hints {
        let mut accounts: Vec<Address> = addresses.to_vec();
        accounts.sort();
        accounts.dedup();
        accounts.retain(|it| !self.is_known(*it));
        Hints {
            slots: accounts.iter().flat_map(|it| self.slots(*it)).collect(),
            accounts,
        }
    }

    /// Learns what is at addresses that are not known yet. Nothing is asked
    /// when all are.
    pub(crate) fn learn(&mut self, addresses: &[Address]) -> Result<(), QueryError> {
        let hints = self.unknown(addresses);
        if hints.accounts.is_empty() {
            return Ok(());
        }
        let query = StateQuery {
            hints: hints.clone(),
            ..StateQuery::default()
        };
        let answer = self.rpc.glance(self.at, &query)?;
        self.hold(answer.head);
        self.learned(&hints, &answer)
    }

    /// Takes in what was seen at [`Command::unknown`] addresses: whose code
    /// they run, and the names for it.
    pub(crate) fn learned(
        &mut self,
        hints: &Hints,
        answer: &StateAnswer,
    ) -> Result<(), QueryError> {
        let each = hints.slots.len() / hints.accounts.len().max(1);
        let mut found = Vec::new();
        for (at, address) in hints.accounts.iter().enumerate() {
            let state = answer.hinted_accounts[at].clone()?;
            let code = Code::new(state.code);
            let slots: Vec<(B256, B256)> = (at * each..(at + 1) * each)
                .map(|it| Ok((hints.slots[it].1, answer.hinted_slots[it].clone()?)))
                .collect::<Result<_, RpcFailure>>()?;
            let delegate = in_code(code.bytes());
            if code.bytes().is_empty() || matches!(delegate, Some((ProxyPattern::Delegation, _))) {
                self.wallets.insert(*address, delegate.map(|(_, to)| to));
                continue;
            }
            let pointers = self.engine.delegation.pointers(code.hash());
            let value = |slot: B256| slots.iter().find(|it| it.0 == slot).map(|it| it.1);
            let values = pointers.iter().map(|(_, slot)| value(B256::from(*slot)));
            let values: Vec<_> = values.map(|it| it.unwrap_or_default().into()).collect();
            let runs = delegate.or_else(|| pointed(&pointers, &values));
            found.push((*address, code, slots, runs));
        }
        let mut running: Vec<Option<(ProxyPattern, Address)>> =
            found.iter().map(|(.., runs)| *runs).collect();
        self.follow_beacons(&mut running)?;
        let behind: Vec<Address> = running.iter().flatten().map(|(_, to)| *to).collect();
        let behind = self.codes(&behind)?;

        let mut wanted = Vec::new();
        for ((address, code, ..), runs) in found.iter().zip(&running) {
            wanted.push(match runs {
                None => Some((*address, code.clone())),
                Some((_, to)) => behind.get(to).map(|code| (*to, code.clone())),
            });
        }
        let names = self.names(&wanted);
        for (((address, code, slots, _), runs), names) in found.into_iter().zip(running).zip(names)
        {
            let running = runs.map(|(pattern, address)| Running {
                pattern,
                address,
                code: behind.get(&address).map(CodeCard::of),
            });
            let contract = Arc::new(Contract {
                code: CodeCard::of(&code),
                slots,
                running,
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
    fn follow_beacons(
        &mut self,
        running: &mut [Option<(ProxyPattern, Address)>],
    ) -> Result<(), QueryError> {
        let mut questions = Questions::default();
        let ask = |beacon: Address| ContractCall::new(beacon, IMPLEMENTATION);
        for (_, beacon) in running
            .iter()
            .flatten()
            .filter(|it| it.0 == ProxyPattern::Beacon)
        {
            questions.ask(ask(*beacon));
        }
        if questions.calls.is_empty() {
            return Ok(());
        }
        let at = self.pin()?.pinned();
        questions.hear(self.rpc.call_batch(&questions.calls, at));
        for it in running.iter_mut() {
            if let Some((ProxyPattern::Beacon, beacon)) = *it {
                let said = questions.returned(&ask(beacon));
                let to = said.and_then(|it| crate::units::address_in(&it, 0));
                *it = to.map(|to| (ProxyPattern::Beacon, to));
            }
        }
        Ok(())
    }

    /// The code at addresses, for those that have some.
    pub(crate) fn codes(
        &mut self,
        addresses: &[Address],
    ) -> Result<BTreeMap<Address, Code>, QueryError> {
        let mut accounts = addresses.to_vec();
        accounts.sort();
        accounts.dedup();
        if accounts.is_empty() {
            return Ok(BTreeMap::new());
        }
        let query = StateQuery {
            accounts,
            ..StateQuery::default()
        };
        let at = BlockRef::At(self.pin()?.pinned());
        let answer = self.rpc.read(at, &query)?;
        let mut codes = BTreeMap::new();
        for (address, state) in query.accounts.iter().zip(answer.accounts) {
            let code = state?.code;
            if !code.is_empty() {
                codes.insert(*address, Code::new(code));
            }
        }
        Ok(codes)
    }

    /// The names for code, from whoever answers in time.
    pub(crate) fn names(&mut self, wanted: &[Option<(Address, Code)>]) -> Vec<Option<Names>> {
        let (send, heard) = mpsc::channel();
        let mut waiting = 0;
        for (at, wanted) in wanted.iter().enumerate() {
            let Some((address, code)) = wanted.clone() else {
                continue;
            };
            let (abis, chain_id) = (self.engine.abis.clone(), self.engine.chain.chain_id);
            let send = send.clone();
            waiting += 1;
            // One that comes too late is still kept for the next command.
            thread::spawn(move || {
                let _ = send.send((at, abis.contract(chain_id, address, &code)));
            });
        }
        let mut names: Vec<Option<Names>> = vec![None; wanted.len()];
        while waiting > 0 {
            let left = self.names_until.saturating_duration_since(Instant::now());
            let Ok((at, looked)) = heard.recv_timeout(left) else {
                self.note("the names were not there in time, ask again to have them");
                break;
            };
            waiting -= 1;
            names[at] = self.looked(looked).map(Names::from);
        }
        names
    }

    fn looked<T>(&mut self, looked: Looked<T>) -> T {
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
            Ok(looked) => self.looked(looked),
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

    /// Whether the slots that say whose code runs still hold what they held
    /// when the contract was learned. One that does not is learned again.
    pub(crate) fn is_still(&mut self, address: Address, seen: &[(B256, B256)]) -> bool {
        let Some(known) = self.contract(address) else {
            return true;
        };
        let same = |(slot, value): &(B256, B256)| {
            known.slots.iter().all(|it| it.0 != *slot || it.1 == *value)
        };
        let is_still = seen.iter().all(same);
        if !is_still {
            self.contracts.remove(&address);
            self.engine.contracts.forget(address);
        }
        is_still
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

    /// What is known of a token, without asking anybody.
    pub(crate) fn token(&mut self, address: Address) -> Option<Option<Token>> {
        let known = self.token_kept(address)?;
        self.tokens.insert(address, known.clone());
        Some(known)
    }

    /// The same without taking it into this command.
    pub(crate) fn token_kept(&self, address: Address) -> Option<Option<Token>> {
        if address.is_zero() {
            return Some(Some(Token::native()));
        }
        self.tokens.get(&address).cloned().or_else(|| {
            let kept = self.engine.tokens.get(address);
            kept.filter(|_| self.rpc.is_public())
        })
    }

    pub(crate) fn hear_tokens(&mut self, questions: &Questions) {
        for (address, token) in questions.tokens() {
            // An address with no code yet can be a token later.
            if self.rpc.is_public() && token.is_some() {
                self.engine.tokens.keep(address, token.clone());
            }
            self.tokens.insert(address, token);
        }
    }

    /// Asks the tokens among these that are not known yet what they are.
    pub(crate) fn learn_tokens(&mut self, tokens: &[Address]) -> Result<(), QueryError> {
        let mut questions = Questions::default();
        for token in tokens {
            if self.token(*token).is_none() {
                questions.ask_token(*token);
            }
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

    /// What is known of a contract that this command or this session met.
    pub(crate) fn met(&self, address: Address) -> Option<Arc<Contract>> {
        self.contract(address).or_else(|| {
            let has_handle = self.handles.accounts().contains(&address);
            has_handle.then(|| self.kept(address)).flatten()
        })
    }

    /// An account with the name it has: its Label, or that of its source when
    /// this command or this session met it.
    pub(crate) fn party(&self, address: Address) -> Party {
        let of_label = self.label(address).map(|text| Named {
            text,
            origin: NameOrigin::Label,
        });
        let of_source = self.met(address).and_then(|it| {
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

    /// The ABIs of the contracts this session has met, for errors that come
    /// from further down than the contract that was called.
    pub(crate) fn abis_of_session(&self) -> Vec<Arc<Contract>> {
        let accounts = self.handles.accounts();
        accounts.into_iter().filter_map(|it| self.met(it)).collect()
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
    let session = command.abis_of_session();
    let abis: Vec<Origined<'_>> = callee
        .into_iter()
        .chain(session.iter().map(|it| &**it))
        .filter_map(Contract::abi)
        .collect();
    let none = |_: FixedBytes<4>| Vec::new();
    if let Some(known) = crate::decode::error(data, &abis, &none) {
        return Some(known);
    }
    let selector = Selector::Function(crate::decode::selector(data)?);
    let known = command.signatures(vec![selector]);
    let known = |_: FixedBytes<4>| known.get(&selector).cloned().unwrap_or_default();
    crate::decode::error(data, &[], &known)
}
