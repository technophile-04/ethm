//! What each verb reads.

mod why;

use std::{
    collections::{BTreeMap, BTreeSet},
    iter,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    thread,
    time::Duration,
};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_core::{
    AccountFacts, Coverage, CrossCheck, Fact, FactKind, FactStream, Header, HintSet, LayoutSet,
    Verdict, prepare, prepare_for,
};
use ethm_eip8317::{Contradiction, EntryPath, Layout, LayoutEnvelope, LayoutId};
use ethm_providers::{BlockRef, Labels, NameProvider, Resolution, in_parallel};
use ethm_query::{BlockAt, Proofs, no_label};
use ethm_registry::{ChooseError, Described, Getters, Given, Layouts, Pinned, from_source};
use ethm_state::{
    Block, BlockId, CodeIdentity, HeadView, Listed, ProofBudget, Source, State, StateError,
    StatePoint,
};
use ethm_views::ViewCall;
use serde_json::json;

use crate::{
    protocol::{
        Answer, Baseline, BlockLine, Card, Changes, Cursor, Failed, FailedKind, Inspected,
        LayoutLine, LiveValue, Names, RangeDiff, Read, Reorg, Seen, Shown, Since, SlotCheck,
        SlotVerdict, SourceAnswer, SourceLine, SourcePart, SourceWant, Standing, TAIL, Tail,
        TailBlock, Target, Thing, Upgrade, Verb, Version,
    },
    session::{Mark, Note, Session, key, usage},
};

/// The blocks a card counts writes and looks for upgrades in.
const RECENT: u64 = 4;
/// The most blocks one `diff` reads.
const RANGE: u64 = 256;
/// The most contracts of a transaction a layout is looked up for.
const DESCRIBED: usize = 8;
/// The most accounts of a whole block that are looked up in the registry.
/// What code each of them runs takes a node some proofs.
const REGISTERED: usize = 24;
/// What a baseline calls the hash of the code that ran.
const CODE: &str = "code";
/// What a baseline calls the digest of a whole answer.
const ANSWER: &str = "answer";
/// The most fixed slots a card reads.
const CARD_SLOTS: usize = 256;

type Result<T, E = Failed> = std::result::Result<T, E>;

impl From<StateError> for Failed {
    fn from(error: StateError) -> Self {
        (&error).into()
    }
}

impl From<&StateError> for Failed {
    fn from(error: &StateError) -> Self {
        Self {
            kind: if error.is_too_old() {
                FailedKind::TooOld
            } else if error.is_missing() {
                FailedKind::Missing
            } else {
                FailedKind::Check
            },
            message: error.to_string(),
        }
    }
}

impl From<ChooseError> for Failed {
    fn from(error: ChooseError) -> Self {
        match error {
            ChooseError::State(error) => error.into(),
            ChooseError::Registry(_) => Self {
                kind: FailedKind::Check,
                message: error.to_string(),
            },
            ChooseError::Given(_) => usage(error.to_string()),
        }
    }
}

fn missing(message: String) -> Failed {
    Failed {
        kind: FailedKind::Missing,
        message,
    }
}

/// An answer that is ready.
pub(crate) struct Answered {
    pub(crate) answer: Answer,
    /// What was wrong with the head it was held against.
    pub(crate) problem: Option<String>,
    /// What the session is to remember once the answer is on its way.
    pub(crate) notes: Vec<Note>,
}

/// One chain as the daemon reads it, and what its contracts said of
/// themselves.
pub(crate) struct OpenChain {
    pub(crate) state: State,
    pub(crate) getters: Getters,
    at_hand: OnceLock<Arc<OpenChain>>,
}

impl OpenChain {
    /// What an answer of the other path can be proven with.
    pub(crate) fn proofs(&self) -> Proofs<'_> {
        Proofs {
            state: &self.state,
            getters: &self.getters,
        }
    }

    pub(crate) fn new(state: State) -> Self {
        Self {
            state,
            getters: Getters::default(),
            at_hand: OnceLock::new(),
        }
    }

    /// The same chain for a question that does not wait for a trusted head.
    pub(crate) fn at_hand(&self) -> Arc<Self> {
        let open = || Arc::new(Self::new(self.state.at_hand()));
        self.at_hand.get_or_init(open).clone()
    }
}

/// One request being answered.
pub(crate) struct Reader<'a> {
    state: &'a State,
    /// Locked for a moment at a time, and never while something is fetched.
    session: &'a Mutex<Session>,
    read: &'a Read,
    /// What the user and this build call addresses. A Label says which one is
    /// meant and proves nothing about it.
    labels: &'a Labels,
    layouts: Layouts<'a>,
    /// Why there is no registry, when the user named one.
    no_registry: Option<String>,
    /// What the session is to remember when the answer is on its way.
    notes: Mutex<Vec<Note>>,
    /// What was wrong with the head this answer was last held against.
    head_problem: Mutex<Option<String>>,
}

/// What a handle, an address or a name was resolved to.
enum Subject {
    Account(Address, Option<String>),
    Transaction(B256),
    Write(Box<Fact>),
    View(Box<ViewCall>),
    Block,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(
        OpenChain { state, getters, .. }: &'a OpenChain,
        session: &'a Mutex<Session>,
        read: &'a Read,
        labels: &'a Labels,
        registry: Option<Arc<Pinned>>,
        no_registry: Option<String>,
    ) -> Result<Self> {
        let given = read
            .layouts
            .iter()
            .map(|given| {
                let layout = Layout::parse(&given.file)
                    .map_err(|error| usage(format!("a given layout: {error}")))?;
                let envelope = given
                    .envelope
                    .as_ref()
                    .map(|envelope| LayoutEnvelope::parse(envelope))
                    .transpose()
                    .map_err(|error| usage(format!("a given envelope: {error}")))?;
                if let Some(envelope) = &envelope {
                    envelope
                        .check(&layout)
                        .map_err(|error| usage(format!("a given envelope: {error}")))?;
                }
                Ok(Given { layout, envelope })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            state,
            session,
            read,
            labels,
            layouts: Layouts::new(state, given, registry).asking(getters),
            no_registry,
            notes: Mutex::default(),
            head_problem: Mutex::default(),
        })
    }

    /// The answer, and what the session is to remember with it.
    pub(crate) fn answer(self) -> Result<Answered> {
        let answer = match &self.read.verb {
            Verb::Show {
                target,
                check_slots,
            } => Answer::Shown(match self.subject(target)? {
                Subject::Account(account, name) => {
                    Shown::Contract(Box::new(self.card(account, name, check_slots)?))
                }
                _ if !check_slots.is_empty() => {
                    return Err(usage("a slot can only be checked on a contract"));
                }
                Subject::Transaction(hash) => {
                    let (block, index) = self.transaction(hash)?;
                    let shown = self.changes(&block, Some(index), None)?;
                    Shown::Changes(Box::new(self.compared(shown, &format!("tx {hash}"))?))
                }
                Subject::Write(fact) => {
                    let block = self.state.block(fact.at.block_hash)?;
                    let of = format!(
                        "write {}",
                        key(self.read.chain.into(), &Thing::Write(fact.clone()))
                    );
                    let shown = self.changes(&block, None, Some(*fact))?;
                    Shown::Changes(Box::new(self.compared(shown, &of)?))
                }
                Subject::View(_) => {
                    return Err(usage(
                        "a View is run again by `ethm call` and explained by `ethm why`, with its handle",
                    ));
                }
                Subject::Block => {
                    let header = self.asked()?;
                    let block = self.state.block(header.hash())?;
                    let shown = self.changes(&block, None, None)?;
                    let of = format!("block {:?}", self.read.block);
                    Shown::Changes(Box::new(self.compared(shown, &of)?))
                }
            }),
            Verb::Tail {
                contracts,
                from,
                last,
                moves,
                after,
                wait_ms,
            } => Answer::Tail(Box::new(self.tail(
                contracts,
                (*from, *last),
                *moves,
                *after,
                Duration::from_millis(*wait_ms),
            )?)),
            Verb::Diff {
                contract,
                after,
                last,
            } => Answer::Diff(Box::new(self.diff(contract, *after, *last)?)),
            Verb::Inspect { target } => Answer::Inspected(Box::new(self.inspect(target)?)),
            Verb::Source { contract, want } => {
                Answer::Source(Box::new(self.source(contract, want)?))
            }
            Verb::Why(why) => self.why(why)?,
        };
        let notes = self.notes.into_inner();
        let problem = self.head_problem.into_inner();
        Ok(Answered {
            answer,
            problem: problem.unwrap_or_else(PoisonError::into_inner),
            notes: notes.unwrap_or_else(PoisonError::into_inner),
        })
    }

    /// The head, whose trouble is told with the answer. Others read the same
    /// chain at the same time, so it is kept here and not with the chain.
    fn head(&self) -> Result<HeadView> {
        Ok(self.used(self.state.head()?))
    }

    /// The block that the question is about.
    fn asked(&self) -> Result<Header> {
        self.find(self.read.block)
    }

    fn find(&self, at: BlockAt) -> Result<Header> {
        let id = match at {
            BlockAt::Is(BlockRef::Latest) => BlockId::Latest,
            BlockAt::Is(BlockRef::Finalized) => BlockId::Finalized,
            BlockAt::Is(BlockRef::Number(number)) => BlockId::Number(number),
            BlockAt::Is(
                BlockRef::Hash(hash) | BlockRef::At(ethm_providers::Pinned { hash, .. }),
            ) => BlockId::Hash(hash),
            BlockAt::Back(back) => {
                let head = self.state.head()?.latest.number();
                let number = head.checked_sub(back).ok_or_else(|| {
                    usage(format!(
                        "there is no block {back} before the newest one, which is {head}"
                    ))
                })?;
                BlockId::Number(number)
            }
        };
        Ok(self.state.find(id)?)
    }

    fn used(&self, head: HeadView) -> HeadView {
        let problem = self.head_problem.lock();
        *problem.unwrap_or_else(PoisonError::into_inner) = head.problem.clone();
        head
    }

    fn note(&self, note: Note) {
        let mut notes = self.notes.lock().unwrap_or_else(PoisonError::into_inner);
        notes.push(note);
    }

    fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // --- What was named ---

    fn labelled(&self, name: &str) -> Result<Address> {
        // Labels are files on this machine, so the block is no matter.
        match self.labels.resolve(name, BlockRef::Latest) {
            Ok(Resolution::Found(found)) => Ok(found.address),
            _ => Err(usage(no_label(name, self.read.chain.name()))),
        }
    }

    fn subject(&self, target: &Target) -> Result<Subject> {
        Ok(match target {
            Target::Account(account) => Subject::Account(*account, None),
            Target::Name(name) => {
                let at = self.asked()?.hash();
                let found = self.state.resolve_name(name, at)?.ok_or_else(|| {
                    missing(format!(
                        "{name} points to no address on {}",
                        self.read.chain
                    ))
                })?;
                Subject::Account(found, Some(name.clone()))
            }
            Target::Label(name) => Subject::Account(self.labelled(name)?, None),
            Target::Transaction(hash) => Subject::Transaction(*hash),
            Target::Block => Subject::Block,
            Target::Handle(handle) => {
                let thing = self.session().resolve(handle, self.read.chain.into())?;
                match thing {
                    Thing::Account(account) => Subject::Account(account, None),
                    Thing::Transaction(hash) => {
                        // It may be in another block since, or in none. A
                        // node that does not know it at all says neither.
                        match self.state.transaction(hash)? {
                            Some((block, _)) if self.stands(&block.header)? => {}
                            Some(_) => return Err(reorged(handle, "its block")),
                            None => return Err(reorged(handle, "the transaction")),
                        }
                        Subject::Transaction(hash)
                    }
                    Thing::Write(fact) => {
                        let at = fact.at;
                        if !self.state.is_canonical(at.block_number, at.block_hash)? {
                            let block = format!("block {} {}", at.block_number, at.block_hash);
                            return Err(reorged(handle, &block));
                        }
                        Subject::Write(fact)
                    }
                    Thing::View(view) => Subject::View(Box::new(view.call)),
                    Thing::Simulation(_) => {
                        return Err(usage(format!(
                            "{handle} is a simulation: `ethm inspect {handle}` has all of it"
                        )));
                    }
                    Thing::Event { .. } => {
                        return Err(usage(format!(
                            "{handle} is an event: `ethm inspect {handle}` has all of it"
                        )));
                    }
                }
            }
        })
    }

    fn account(&self, target: &Target) -> Result<(Address, Option<String>)> {
        match self.subject(target)? {
            Subject::Account(account, name) => Ok((account, name)),
            _ => Err(usage("this command takes a contract")),
        }
    }

    fn transaction(&self, hash: B256) -> Result<(Arc<Block>, u32)> {
        let found = self.state.transaction(hash)?;
        found.ok_or_else(|| missing(format!("transaction {hash} is in no block yet")))
    }

    fn stands(&self, header: &Header) -> Result<bool> {
        Ok(self.state.is_canonical(header.number(), header.hash())?)
    }

    fn line(&self, header: &Header) -> Result<BlockLine> {
        let head = self.head()?;
        Ok(line(&head, header, self.state.is_trusted(header)?))
    }

    // --- Decoding ---

    /// Everything a block says, with prior values for the accounts asked about
    /// and with the places the registry knows for what the block leaves open.
    fn decode(
        &self,
        block: &Block,
        layouts: &LayoutSet,
        asked: &[Address],
        budget: ProofBudget,
    ) -> Result<FactStream> {
        let hints = HintSet::default();
        let prepared = prepare(&block.input, layouts, &hints);
        let supplied = self.layouts.supplied(&prepared.unplaced())?;
        let prepared = prepared.hinted(supplied);
        let prestate = self
            .state
            .prestate(block, &prepared.needs(), asked, budget)?;
        Ok(prepared.decode(&prestate))
    }

    /// What a block says of the accounts asked about, which is the same and
    /// takes less work.
    fn decode_for(
        &self,
        block: &Block,
        layouts: &LayoutSet,
        asked: &[Address],
    ) -> Result<AccountFacts> {
        let hints = HintSet::default();
        let prepared = prepare_for(&block.input, layouts, &hints, asked);
        let supplied = self.layouts.supplied(&prepared.unplaced())?;
        let prepared = prepared.hinted(supplied);
        let needs = prepared.needs();
        let budget = ProofBudget::ASKED;
        let prestate = self.state.prestate(block, &needs, asked, budget)?;
        Ok(prepared.decode(&prestate))
    }

    /// The whole of each block that `reads` accepts, fetched at the same
    /// time. Nearly every block does nothing to a contract, and its Change
    /// List is enough to know that.
    fn whole(
        &self,
        lists: &[Listed],
        reads: impl Fn(&Listed) -> bool + Sync,
    ) -> Result<Vec<Option<Arc<Block>>>> {
        in_parallel(lists, |listed| {
            let whole = reads(listed).then(|| self.state.block(listed.header.hash()));
            Ok(whole.transpose()?)
        })
        .into_iter()
        .collect()
    }

    /// Accounts to describe in a block: those asked about, and those a given
    /// layout is for.
    fn with_given(&self, block: &Listed, asked: &[Address]) -> Result<Vec<Address>> {
        let mut described = asked.to_vec();
        for account in self.layouts.given_in(block)? {
            if !described.contains(&account) {
                described.push(account);
            }
        }
        Ok(described)
    }

    /// More accounts to describe in a block nobody asked for one account of:
    /// those the registry has a layout for, and that wrote most.
    fn registered(&self, block: &Block, described: &[Address]) -> Result<Vec<Address>> {
        let mut found = self.layouts.registered_in(block, REGISTERED)?.named;
        found.retain(|account| !described.contains(account));
        Ok(found)
    }

    /// Why some name may be missing that would be there otherwise.
    fn problem(&self) -> Option<String> {
        self.layouts.problem().or_else(|| self.no_registry.clone())
    }

    /// Refuses a request whose given layouts are for other code: the reader
    /// would take the answer for one that used them.
    fn uses_given(&self, used: bool) -> Result<()> {
        if self.layouts.given().is_empty() || used {
            return Ok(());
        }
        Err(usage(
            "the given layout names neither this contract nor the code it runs in its context",
        ))
    }

    /// Whether a given layout describes one of these accounts somewhere in a
    /// block.
    fn given_describes(&self, layouts: &LayoutSet, accounts: &[Address]) -> bool {
        accounts
            .iter()
            .flat_map(|account| [layouts.at(*account, 0), layouts.at(*account, u32::MAX)])
            .flatten()
            .any(|layout| self.layouts.is_given(layout))
    }

    fn changes(&self, block: &Block, tx: Option<u32>, write: Option<Fact>) -> Result<Changes> {
        let idx = tx.map(|tx| tx + 1);
        let mut asked: Vec<Address> = Vec::new();
        let mut unread: Vec<Address> = Vec::new();
        // Whose code would name a write. State that is not served only leaves
        // them without a name.
        let mut subjects: Vec<Address> = write.iter().map(|fact| fact.account).collect();
        if let Some(idx) = idx {
            // The contracts the transaction wrote to most.
            let mut wrote: Vec<(usize, Address)> = block
                .input
                .change_list()
                .accounts()
                .iter()
                .map(|changed| {
                    let writes = changed
                        .storage_changes
                        .iter()
                        .filter(|slot| {
                            slot.changes
                                .iter()
                                .any(|change| change.block_access_index.0 == u64::from(idx))
                        })
                        .count();
                    (writes, changed.address)
                })
                .filter(|(writes, _)| *writes > 0)
                .collect();
            wrote.sort_by_key(|(writes, account)| (usize::MAX - writes, *account));
            subjects.extend(
                wrote
                    .into_iter()
                    .take(DESCRIBED)
                    .map(|(_, account)| account),
            );
        }
        let served = in_parallel(&subjects, |account| {
            match self.layouts.timeline(*account, block) {
                Ok(_) => Ok(true),
                Err(error) if error.is_missing() => Ok(false),
                Err(error) => Err(error),
            }
        });
        for (account, served) in subjects.into_iter().zip(served) {
            if served? {
                asked.push(account);
            } else {
                unread.push(account);
            }
        }
        let described = self.with_given(block, &asked)?;
        let others = match (tx, &write) {
            (None, None) => self.registered(block, &described)?,
            _ => Vec::new(),
        };
        let layouts = self.layouts.assign(block, &described, &others)?;
        // With no code to compare with, nothing says that it is for another.
        self.uses_given(!unread.is_empty() || self.given_describes(&layouts, &described))?;
        let stream = self.decode(block, &layouts, &asked, ProofBudget::ASKED)?;
        // The write as it reads with today's evidence.
        let write = write.map(|held| {
            stream
                .facts
                .iter()
                .find(|fact| same_place(fact, &held))
                .cloned()
                .unwrap_or(held)
        });
        Ok(Changes {
            block: self.line(&block.header)?,
            transactions: block.transactions.clone(),
            tx,
            write,
            contradictions: used_and_wrong(
                &layouts,
                &stream.contradictions,
                stream
                    .facts
                    .iter()
                    .filter(|fact| idx.is_none_or(|idx| fact.at.idx == idx)),
            ),
            names: self.names(&described, StatePoint::end(block.header.hash()))?,
            unread,
            source_problem: self.problem(),
            stream,
            since: None,
            unchanged: false,
        })
    }

    /// Holds changes against the session's baseline. A block does not change,
    /// but what is known about its names can, a reorg can put a transaction
    /// into another block, and `latest` is soon another block.
    fn compared(&self, mut changes: Changes, of: &str) -> Result<Changes> {
        if self.read.delta == Baseline::Ignore {
            return Ok(changes);
        }
        let digest = keccak256(
            serde_json::to_vec(&json!([
                Bytes::from(changes.stream.encode()),
                changes.tx,
                changes
                    .write
                    .as_ref()
                    .map(|write| Bytes::from(write.encode())),
                changes.block.standing,
                changes.contradictions,
                changes.names,
                changes.unread,
            ]))
            .unwrap_or_default(),
        );
        let digest = Bytes::from(digest);
        let of = format!("show {} {of}", self.read.chain);
        let (before, reorged) = self.baseline(&of)?;
        changes.since = Some(Since {
            block: before.as_ref().map(|mark| mark.at.number),
            reorged,
        });
        changes.unchanged = before.is_some_and(|mark| mark.values.get(ANSWER) == Some(&digest));
        let mark = Mark {
            at: Cursor {
                number: changes.block.number,
                hash: changes.block.hash,
            },
            values: BTreeMap::from([(ANSWER.into(), digest)]),
        };
        self.note(Note::Mark(of, mark));
        Ok(changes)
    }

    fn names(&self, accounts: &[Address], at: StatePoint) -> Result<Names> {
        let mut names = Names::new();
        let found = in_parallel(accounts, |account| {
            let identity = self.layouts.identity(*account, at)?;
            self.layouts.name(&identity)
        });
        for (account, name) in accounts.iter().zip(found) {
            if let Some(name) = name? {
                names.insert(*account, name);
            }
        }
        Ok(names)
    }

    // --- show <contract> ---

    fn card(
        &self,
        account: Address,
        name: Option<String>,
        check_slots: &[(U256, String)],
    ) -> Result<Card> {
        self.state.source_ahead(account);
        let header = self.asked()?;
        let at = StatePoint::end(header.hash());
        let identity = self.layouts.identity(account, at)?;
        let block = self.line(&header)?;
        // None of these needs another. What they found is put together
        // below, always in the same order.
        let (named, recent, token) = thread::scope(|scope| {
            let recent = scope.spawn(|| self.recent(account, &header, &identity));
            let token = scope.spawn(|| self.token(&identity, at));
            let named = self.sources(account, &identity, at);
            (named, joined(recent), joined(token))
        });
        let Sources {
            source,
            proxy_source,
            described,
            version,
        } = named?;
        self.uses_given(
            described
                .as_ref()
                .is_some_and(|described| self.layouts.is_given(&described.layout)),
        )?;

        let (upgrades, recent, mut wrong) = recent?;
        let mut values = match &described {
            Some(described) => self.values(account, described, &header, &mut wrong)?,
            None => Vec::new(),
        };
        let slot_checks = check_slots
            .iter()
            .map(|(slot, expected)| SlotCheck {
                slot: *slot,
                expected: expected.clone(),
                verdict: described.as_ref().map_or(SlotVerdict::NoLayout, |d| {
                    slot_verdict(d, &wrong, *slot, expected)
                }),
            })
            .collect();

        let running = identity.running().map_or(B256::ZERO, |(_, code)| code);
        let of = format!("{} {account:#x}", self.read.chain);
        let looked = self.session().ran(&of, header.number(), running);
        self.note(Note::Ran(of.clone(), header.number(), running));
        let compared = self.since(&format!("show {of}"), &header, running, &mut values)?;
        // With a baseline, the last look is the baseline and not a look
        // without `--delta` that came after it.
        let (ran_before, upgrades) = match compared.since.and_then(|since| since.block) {
            Some(block) => (
                compared.ran_before,
                upgrades
                    .into_iter()
                    .filter(|found: &Upgrade| found.block > block)
                    .collect(),
            ),
            None => (looked, upgrades),
        };
        Ok(Card {
            block,
            account,
            name,
            balance: self.state.balance(account, at)?,
            identity,
            source: source.as_deref().map(source_line),
            proxy_source: proxy_source.as_deref().map(source_line),
            source_problem: self.problem(),
            layout: described.as_ref().map(layout_line),
            token: token?,
            version,
            values,
            unchanged: compared.unchanged,
            upgrades,
            ran_before,
            recent,
            contradictions: wrong,
            slot_checks,
            since: compared.since,
        })
    }

    /// What describes a contract. The values at its fixed slots are fetched
    /// as soon as it says which those are.
    fn sources(
        &self,
        account: Address,
        identity: &CodeIdentity,
        at: StatePoint,
    ) -> Result<Sources> {
        let running = identity.running().map(|(running, _)| running);
        let proxied = identity.has_code() && running != Some(account);
        let (source, proxy_source) = thread::scope(|scope| {
            let own = || self.layouts.source_of(account, identity.code_hash);
            let own = proxied.then(|| scope.spawn(own));
            let source = self.layouts.source(identity);
            (source, own.map(joined).transpose())
        });
        let (source, proxy_source) = (source?, proxy_source?.flatten());
        let described = self.layouts.describe(identity, at.block)?;
        let version = thread::scope(|scope| {
            let version = scope.spawn(|| self.version(identity, at));
            if let Some(described) = &described {
                // They are kept, and a problem comes back when they are read.
                let _ = self.state.slots(account, &fixed(&described.layout), at);
            }
            joined(version)
        })?;
        Ok(Sources {
            source,
            proxy_source,
            described,
            version,
        })
    }

    /// The values at the fixed slots of a layout.
    ///
    /// A slot holds its layout to the same rule as a write: bits that no
    /// value explains, or a value that is none of its type, show the entry
    /// wrong. That goes into `wrong`, and no value of the entry is given.
    fn values(
        &self,
        account: Address,
        described: &Described,
        header: &Header,
        wrong: &mut Vec<(B256, Contradiction)>,
    ) -> Result<Vec<LiveValue>> {
        let layout = &described.layout;
        let slots = fixed(layout);
        let held = self
            .state
            .slots(account, &slots, StatePoint::end(header.hash()))?;
        let mut found = Vec::new();
        for (slot, held) in slots.into_iter().zip(held) {
            let located = layout.locate(slot, None);
            let decoded = layout.decode(&located, held, None);
            if let Some((kind, mask)) = decoded.contradiction() {
                for hit in &located.hits {
                    let entry = hit.label.first().map_or("", String::as_str);
                    if !contradicted(described, wrong, hit.layout, entry) {
                        let shown = Contradiction {
                            kind,
                            entry: entry.into(),
                            block: header.number(),
                            // It is what the block ends with.
                            idx: u32::MAX,
                            account,
                            slot,
                            mask,
                        };
                        wrong.push((hit.layout.0, shown));
                    }
                }
            }
            found.push((slot, located, decoded));
        }
        let mut values = Vec::new();
        for (slot, located, decoded) in found {
            for (hit, value) in located.hits.iter().zip(decoded.values) {
                let entry = hit.label.first().map_or("", String::as_str);
                if contradicted(described, wrong, hit.layout, entry) {
                    continue;
                }
                values.push(LiveValue {
                    slot,
                    label: value.label,
                    kind: value.kind,
                    lo: value.lo,
                    bits: value.bits,
                    value: value.new,
                    old: None,
                    valid: value.valid,
                    enum_name: value.enum_name,
                    grades: described
                        .envelopes
                        .iter()
                        .find(|envelope| envelope.layout() == hit.layout)
                        .map(|envelope| envelope.name_grades(&hit.name()))
                        .unwrap_or_default(),
                });
            }
        }
        Ok(values)
    }

    /// Keeps the values that changed since the session's baseline, and moves
    /// the baseline here.
    fn since(
        &self,
        of: &str,
        header: &Header,
        running: B256,
        values: &mut Vec<LiveValue>,
    ) -> Result<Compared> {
        if self.read.delta == Baseline::Ignore {
            return Ok(Compared::default());
        }
        let key = |value: &LiveValue| format!("{:#x}:{}", value.slot, value.lo);
        let mut seen: BTreeMap<String, Bytes> = values
            .iter()
            .map(|value| (key(value), value.value.clone()))
            .collect();
        seen.insert(CODE.into(), Bytes::copy_from_slice(running.as_slice()));
        let mark = Mark {
            at: Cursor {
                number: header.number(),
                hash: header.hash(),
            },
            values: seen,
        };
        let (before, reorged) = self.baseline(of)?;
        self.note(Note::Mark(of.into(), mark));
        let mut compared = Compared {
            since: Some(Since {
                block: before.as_ref().map(|mark| mark.at.number),
                reorged,
            }),
            ..Compared::default()
        };
        let Some(before) = before else {
            return Ok(compared);
        };
        compared.ran_before = before
            .values
            .get(CODE)
            .filter(|code| code[..] != running[..] && code.len() == 32)
            .map(|code| (before.at.number, B256::from_slice(code)));
        let all = values.len();
        values.retain_mut(|value| {
            let old = before.values.get(&key(value));
            let changed = old != Some(&value.value);
            value.old = old.filter(|_| changed).cloned();
            changed
        });
        compared.unchanged = all - values.len();
        Ok(compared)
    }

    /// The session's baseline for something, when it asked for one and its
    /// block still stands, and whether a reorg took it.
    fn baseline(&self, of: &str) -> Result<(Option<Mark>, bool)> {
        if self.read.delta != Baseline::Since {
            return Ok((None, false));
        }
        let mark = self.session().mark(of).cloned();
        let Some(mark) = mark else {
            return Ok((None, false));
        };
        if self.state.is_canonical(mark.at.number, mark.at.hash)? {
            Ok((Some(mark), false))
        } else {
            Ok((None, true))
        }
    }

    /// Upgrades and writes in the last few blocks, and what those writes
    /// show wrong about the layout.
    #[allow(clippy::type_complexity)]
    fn recent(
        &self,
        account: Address,
        last: &Header,
        identity: &CodeIdentity,
    ) -> Result<(Vec<Upgrade>, Option<Seen>, Vec<(B256, Contradiction)>)> {
        let blocks = if identity.has_code() {
            self.state.recent(last, RECENT)?
        } else {
            Vec::new()
        };
        let Some(first) = blocks.first() else {
            return Ok((Vec::new(), None, Vec::new()));
        };
        let mut coverage = Coverage::default();
        let mut upgrades = Vec::new();
        let mut wrong = Vec::new();
        for block in &blocks {
            upgrades.extend(self.steps(account, block)?);
            let changed = block.of(account);
            if changed.is_none_or(|changed| changed.storage_changes.is_empty()) {
                continue;
            }
            let layouts = self.layouts.assign(block, &[account], &[])?;
            let whole = self.state.block(block.header.hash())?;
            let said = self.decode_for(&whole, &layouts, &[account])?;
            add(&mut coverage, Coverage::of(&said.facts));
            wrong.extend(used_and_wrong(&layouts, &said.contradictions, &said.facts));
        }
        upgrades.reverse();
        Ok((
            upgrades,
            Some(Seen {
                from: first.header.number(),
                to: last.number(),
                writes: coverage.writes,
                named: coverage.named,
                located: coverage.located,
                dark: coverage.dark,
            }),
            wrong,
        ))
    }

    /// The changes of the code an account runs in one block.
    fn steps(&self, account: Address, block: &Listed) -> Result<Vec<Upgrade>> {
        let timeline = match self.layouts.timeline(account, block) {
            Ok(timeline) => timeline,
            // The state before the block is gone, so there is nothing to
            // compare with.
            Err(error) if error.is_missing() => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        if timeline.len() < 2 {
            return Ok(Vec::new());
        }
        let whole = self.state.block(block.header.hash())?;
        Ok(timeline
            .windows(2)
            .map(|pair| Upgrade {
                block: block.header.number(),
                idx: pair[1].0,
                transaction: transaction_at(&whole.transactions, pair[1].0),
                before: pair[0].1,
                after: pair[1].1,
            })
            .collect())
    }

    // --- tail ---

    fn tail(
        &self,
        contracts: &[Target],
        (from, count): (Option<BlockAt>, Option<u64>),
        moves: bool,
        after: Option<Cursor>,
        wait: Duration,
    ) -> Result<Tail> {
        let mut asked: Vec<Address> = contracts
            .iter()
            .map(|contract| Ok(self.account(contract)?.0))
            .collect::<Result<_>>()?;
        asked.sort_unstable();
        asked.dedup();
        // A reader who looks at one contract has not looked at another.
        let of = std::iter::once(self.read.chain.to_string())
            .chain(asked.iter().map(|account| format!("{account:#x}")))
            .collect::<Vec<_>>()
            .join(" ");
        let cursor = after.or_else(|| {
            // A reset looks at the newest block, as the first look does.
            let resumes = self.read.delta != Baseline::Reset;
            resumes.then(|| self.session().cursor(&of)).flatten()
        });

        let mut head = self.head()?;
        let is_named = from.is_some() || count.is_some();
        if !is_named
            && let Some(cursor) = cursor
            && !wait.is_zero()
        {
            head = self.used(self.state.wait_head(cursor.number, cursor.hash, wait)?);
        }
        let last = match self.read.block {
            BlockAt::Is(BlockRef::Latest) => head.latest.clone(),
            other => self.find(other)?,
        };
        let from = match (from, count) {
            (Some(from), _) => Some(self.find(from)?.number()),
            (None, Some(0)) => return Err(usage("0 blocks are none to read")),
            (None, Some(count)) => Some((last.number() + 1).saturating_sub(count)),
            (None, None) => None,
        };
        let (mut first, reorg) = match (from, cursor) {
            (Some(from), _) => (from, None),
            (None, None) => (last.number(), None),
            (None, Some(cursor)) => self.resume(cursor)?,
        };
        let mut skipped = None;
        let mut blocks = Vec::new();
        if first <= last.number() {
            if last.number() - first >= TAIL {
                let shown = last.number() - TAIL + 1;
                skipped = Some((first, shown - 1));
                first = shown;
            }
            let chain = self.state.range(first, &last)?;
            if asked.is_empty() {
                let whole = self.state.blocks(&chain)?;
                blocks = first_and_then_all(&whole, |block| {
                    self.tail_block(&head, block, Some(block), &asked)
                })?;
            } else {
                let lists = self.state.lists(&chain)?;
                let whole = self.whole(&lists, |listed| {
                    asked.iter().any(|account| listed.may_concern(*account))
                })?;
                let read: Vec<_> = lists.iter().zip(whole).collect();
                blocks = first_and_then_all(&read, |(listed, whole)| {
                    self.tail_block(&head, listed, whole.as_deref(), &asked)
                })?;
            }
        }
        let mut reached = Cursor {
            number: last.number(),
            hash: last.hash(),
        };
        if let (None, None, Some(cursor)) = (from, reorg, cursor)
            && reached.number < cursor.number
        {
            // The node fell behind what was read already.
            reached = cursor;
        }
        if moves {
            self.note(Note::Cursor(of, reached));
        }
        Ok(Tail {
            head: reached,
            names: self.names(&asked, StatePoint::end(last.hash()))?,
            contracts: asked,
            blocks,
            skipped,
            reorg,
            source_problem: self.problem(),
        })
    }

    /// The first block after a cursor. When a reorg dropped the cursor's
    /// block, that is the one after the last block that still stands.
    fn resume(&self, cursor: Cursor) -> Result<(u64, Option<Reorg>)> {
        if self.state.is_canonical(cursor.number, cursor.hash)? {
            return Ok((cursor.number + 1, None));
        }
        let mut at = self.state.header(cursor.hash)?;
        while !self.stands(&at)? {
            at = self.state.header(at.parent_hash())?;
        }
        let reorg = Reorg {
            ancestor: at.number(),
            dropped: cursor.number - at.number(),
        };
        Ok((at.number() + 1, Some(reorg)))
    }

    /// One block of a `tail`. Without the `whole` of it, nothing in it is
    /// about the accounts asked about.
    fn tail_block(
        &self,
        head: &HeadView,
        listed: &Listed,
        whole: Option<&Block>,
        asked: &[Address],
    ) -> Result<TailBlock> {
        let mut upgrades = Vec::new();
        for account in asked {
            upgrades.extend(self.steps(*account, listed)?);
        }
        let mut found = TailBlock {
            block: line(head, &listed.header, listed.trusted),
            transactions: whole.map(|block| block.transactions.clone()),
            coverage: Coverage::default(),
            facts: Vec::new(),
            contradictions: Vec::new(),
            failed_checks: 0,
            upgrades,
        };
        let Some(block) = whole else {
            if !found.upgrades.is_empty() {
                // What it runs changed, and nothing of its own did.
                let block = self.state.block(listed.header.hash())?;
                found.transactions = Some(block.transactions.clone());
            }
            return Ok(found);
        };
        let described = self.with_given(block, asked)?;
        let others = if asked.is_empty() {
            self.registered(block, &described)?
        } else {
            Vec::new()
        };
        let layouts = self.layouts.assign(block, &described, &others)?;
        let said = if asked.is_empty() {
            let stream = self.decode(block, &layouts, asked, ProofBudget::TAIL)?;
            AccountFacts {
                facts: stream.facts,
                contradictions: stream.contradictions,
                checks: stream.header.checks,
            }
        } else {
            self.decode_for(block, &layouts, asked)?
        };
        let failed = |check: &&CrossCheck| check.verdict != Verdict::Matched;
        found.failed_checks = said.checks.iter().filter(failed).count() as u32;
        found.contradictions = used_and_wrong(&layouts, &said.contradictions, &said.facts);
        found.coverage = Coverage::of(&said.facts);
        found.facts = said.facts;
        Ok(found)
    }

    // --- diff ---

    fn diff(
        &self,
        contract: &Target,
        after: Option<BlockAt>,
        last_blocks: Option<u64>,
    ) -> Result<RangeDiff> {
        let (account, _) = self.account(contract)?;
        let to = self.asked()?;
        let of = format!("diff {} {account:#x}", self.read.chain);
        let (mark, reorged) = self.baseline(&of)?;
        let before_all = || usage("there is no block before the first one");
        let start = match (after, last_blocks, &mark) {
            (Some(after), _, _) => self.find(after)?.number(),
            (None, Some(last), _) => to.number().checked_sub(last).ok_or_else(before_all)?,
            (None, None, Some(mark)) => mark.at.number,
            (None, None, None) => to.number().checked_sub(1).ok_or_else(before_all)?,
        };
        if start > to.number() {
            return Err(usage(format!(
                "the range starts at block {start}, after its end at block {}",
                to.number()
            )));
        }
        if to.number() - start > RANGE {
            return Err(usage(format!(
                "the range is {} blocks, and at most {RANGE} are read at once",
                to.number() - start
            )));
        }
        let since = (self.read.delta != Baseline::Ignore).then_some(Since {
            block: mark.as_ref().map(|mark| mark.at.number),
            reorged,
        });

        let chain = self.state.range(start, &to)?;
        let from = chain[0].clone();
        let blocks = self.state.lists(&chain[1..])?;
        let net = self.net(account, &from, &blocks)?;
        if self.read.delta != Baseline::Ignore {
            let at = Cursor {
                number: to.number(),
                hash: to.hash(),
            };
            let values = BTreeMap::new();
            self.note(Note::Mark(of, Mark { at, values }));
        }
        Ok(RangeDiff {
            account,
            after: self.line(&from)?,
            to: self.line(&to)?,
            names: self.names(&[account], StatePoint::end(to.hash()))?,
            facts: net.facts,
            by: net.by,
            writes: net.writes,
            restored: net.restored,
            upgrades: net.upgrades,
            contradictions: net.contradictions,
            source_problem: self.problem(),
            since,
        })
    }

    /// The net changes of an account over a chain of blocks that starts
    /// after `from`.
    fn net(&self, account: Address, from: &Header, blocks: &[Listed]) -> Result<Net> {
        // Every slot the range writes, proven once at its start. The rest of
        // the way the journal knows them.
        let start = StatePoint::end(from.hash());
        let written: BTreeSet<U256> = blocks
            .iter()
            .filter_map(|block| block.of(account))
            .flat_map(|changed| &changed.storage_changes)
            .map(|slot| slot.slot)
            .collect();
        let written: Vec<U256> = written.into_iter().collect();
        let base: BTreeMap<U256, U256> = written
            .iter()
            .copied()
            .zip(self.state.slots(account, &written, start)?)
            .collect();

        let mut net = Net::default();
        let mut last: BTreeMap<(u8, U256), LastWrite> = BTreeMap::new();
        let mut used_given = false;
        let whole = self.whole(blocks, |block| {
            block.of(account).is_some_and(|changed| {
                !changed.storage_changes.is_empty() || !changed.balance_changes.is_empty()
            })
        })?;
        for (listed, whole) in blocks.iter().zip(whole) {
            net.upgrades.extend(self.steps(account, listed)?);
            // A file that was given may only be for the code of a block that
            // changed nothing.
            if whole.is_none() && self.layouts.given().is_empty() {
                continue;
            }
            let layouts = self.layouts.assign(listed, &[account], &[])?;
            used_given |= self.given_describes(&layouts, &[account]);
            let Some(block) = whole else {
                continue;
            };
            let said = self.decode_for(&block, &layouts, &[account])?;
            net.contradictions
                .extend(used_and_wrong(&layouts, &said.contradictions, &said.facts));
            for fact in said.facts {
                let slot = match &fact.kind {
                    FactKind::Storage(storage) => {
                        net.writes += 1;
                        storage.slot
                    }
                    FactKind::Balance => U256::ZERO,
                    // An upgrade says more than a code hash, and a nonce
                    // only counts.
                    FactKind::Nonce | FactKind::Code => continue,
                };
                let layout = layouts.at(account, fact.at.idx).cloned();
                let by = transaction_at(&block.transactions, fact.at.idx);
                last.insert((fact.kind.tag(), slot), LastWrite { fact, layout, by });
            }
        }
        if !blocks.is_empty() {
            self.uses_given(used_given)?;
        }
        for ((_, slot), LastWrite { fact, layout, by }) in last {
            let old = match fact.kind {
                FactKind::Storage(_) => base[&slot],
                _ => self.state.balance(account, start)?,
            };
            if fact.new == old {
                net.restored += u64::from(fact.storage().is_some());
                continue;
            }
            // One block that shows an entry wrong takes its name out of the
            // whole range.
            let contradicted =
                fact.storage()
                    .and_then(|s| s.naming.as_ref())
                    .is_some_and(|naming| {
                        net.contradictions.iter().any(|(file, shown)| {
                            *file == naming.layout.0 && Some(shown.entry.as_str()) == naming.entry()
                        })
                    });
            let layout = layout.as_ref().filter(|_| !contradicted);
            net.facts.push(fact.since(Some(old), layout));
            net.by.push(by);
        }
        Ok(net)
    }

    // --- inspect ---

    fn inspect(&self, target: &Target) -> Result<Inspected> {
        match self.subject(target)? {
            Subject::Account(..) => Err(usage(
                "a contract is inspected by its card, and not by one line of evidence",
            )),
            Subject::Transaction(hash) => {
                let (block, index) = self.transaction(hash)?;
                let view = &block.input.txs()[index as usize];
                // The same reading `show` gives, so the two never count
                // differently.
                let shown = self.changes(&block, Some(index), None)?;
                Ok(Inspected::Transaction {
                    block: shown.block,
                    hash,
                    index,
                    to: view.to,
                    input: view.input.clone(),
                    logs: view.logs.len(),
                    coverage: Coverage::of(
                        shown
                            .stream
                            .facts
                            .iter()
                            .filter(|fact| fact.at.idx == index + 1),
                    ),
                    contradictions: shown.contradictions,
                    unread: shown.unread,
                    source_problem: shown.source_problem,
                })
            }
            Subject::Write(fact) => {
                let block = self.state.block(fact.at.block_hash)?;
                let shown = self.changes(&block, None, Some(*fact.clone()))?;
                let fact = Box::new(shown.write.unwrap_or(*fact));
                let at = StatePoint {
                    block: fact.at.block_hash,
                    after: fact.at.idx,
                };
                // The write is known without it, so a node that keeps no state
                // that old takes only this line away.
                let identity = match self.layouts.identity(fact.account, at) {
                    Ok(identity) => Some(identity),
                    Err(error) if error.is_missing() => None,
                    Err(error) => return Err(error.into()),
                };
                let named = fact
                    .storage()
                    .and_then(|storage| storage.naming.as_ref())
                    .map(|naming| naming.layout);
                let evidence = match (named, &identity) {
                    (Some(LayoutId(id)), Some(identity)) => self
                        .layouts
                        .describe(identity, at.block)?
                        .and_then(|described| {
                            described
                                .envelopes
                                .iter()
                                .find(|envelope| envelope.layout().0 == id)
                                .map(|envelope| Bytes::from(envelope.to_json()))
                        }),
                    _ => None,
                };
                Ok(Inspected::Write {
                    block: shown.block,
                    transaction: transaction_at(&block.transactions, fact.at.idx),
                    fact,
                    identity,
                    evidence,
                    contradictions: shown.contradictions,
                })
            }
            Subject::View(_) => Err(usage("`ethm why` with --all lists everything a View reads")),
            Subject::Block => Err(usage("no handle names a block")),
        }
    }

    // --- source ---

    fn source(&self, contract: &Target, want: &SourceWant) -> Result<SourceAnswer> {
        let (account, _) = self.account(contract)?;
        let header = self.asked()?;
        let identity = self
            .layouts
            .identity(account, StatePoint::end(header.hash()))?;
        if !identity.has_code() {
            return Err(missing(format!(
                "{account} has no code at block {}",
                header.number()
            )));
        }
        let Some((running, code_hash)) = identity.running() else {
            return Err(missing(format!(
                "{account} is a beacon proxy, and nothing proven says which address its beacon returns, so what it runs is not known"
            )));
        };
        let source = self.state.source(running, code_hash)?.ok_or_else(|| {
            missing(format!(
                "no verified source for {running}, whose code hash is {code_hash}"
            ))
        })?;
        let of = format!("source {} {account:#x} {want:?}", self.read.chain);
        let (mut unchanged_since, mut since) = (None, None);
        if self.read.delta != Baseline::Ignore {
            let ran = Bytes::copy_from_slice(code_hash.as_slice());
            let (before, reorged) = self.baseline(&of)?;
            since = Some(Since {
                block: before.as_ref().map(|mark| mark.at.number),
                reorged,
            });
            unchanged_since = before
                .filter(|mark| mark.values.get(CODE) == Some(&ran))
                .map(|mark| mark.at.number);
            let mark = Mark {
                at: Cursor {
                    number: header.number(),
                    hash: header.hash(),
                },
                values: BTreeMap::from([(CODE.into(), ran)]),
            };
            self.note(Note::Mark(of, mark));
        }
        let part = if unchanged_since.is_some() {
            SourcePart::Files(Vec::new())
        } else {
            source_part(&source, want)?
        };
        Ok(SourceAnswer {
            block: self.line(&header)?,
            identity,
            source: source_line(&source),
            part,
            unchanged_since,
            since,
        })
    }
}

/// What describes a contract.
struct Sources {
    source: Option<Arc<Source>>,
    /// The one of the proxy, when the contract is one.
    proxy_source: Option<Arc<Source>>,
    described: Option<Described>,
    version: Option<Version>,
}

/// The fixed slots of a layout that a card reads.
fn fixed(layout: &Layout) -> Vec<U256> {
    let mut slots = layout.scalar_slots();
    slots.truncate(CARD_SLOTS);
    slots
}

/// What a thread found. A panic in it goes on here.
fn joined<T>(thread: thread::ScopedJoinHandle<'_, T>) -> T {
    let ended = thread.join();
    ended.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// A card held against the session's baseline.
#[derive(Default)]
struct Compared {
    since: Option<Since>,
    unchanged: usize,
    ran_before: Option<(u64, B256)>,
}

/// The last write of a range to one slot or balance.
struct LastWrite {
    fact: Fact,
    /// The layout in force at the write.
    layout: Option<Layout>,
    /// The transaction that made it.
    by: Option<B256>,
}

#[derive(Default)]
struct Net {
    facts: Vec<Fact>,
    by: Vec<Option<B256>>,
    writes: u64,
    restored: u64,
    upgrades: Vec<Upgrade>,
    contradictions: Vec<(B256, Contradiction)>,
}

fn reorged(handle: &str, what: &str) -> Failed {
    Failed {
        kind: FailedKind::RefReorged,
        message: format!("{handle}: a reorg dropped {what}"),
    }
}

pub(crate) fn line(head: &HeadView, header: &Header, trusted: bool) -> BlockLine {
    BlockLine {
        number: header.number(),
        hash: header.hash(),
        finalized: header.number() <= head.finalized.number(),
        standing: match (trusted, header.change_list_hash()) {
            (false, _) => Standing::UntrustedHeader,
            (true, None) => Standing::NoCommitment,
            (true, Some(_)) => Standing::Checked,
        },
    }
}

fn add(to: &mut Coverage, more: Coverage) {
    to.writes += more.writes;
    to.named += more.named;
    to.located += more.located;
    to.dark += more.dark;
}

/// Reads the first of `items` alone and then the others at the same time. The
/// first one finds what the others use too, such as the getters of a contract.
/// One after another, a node that takes seconds for each block would take
/// minutes for them all, and the first blocks would be old by the end.
fn first_and_then_all<T: Sync, R: Send>(
    items: &[T],
    read: impl Fn(&T) -> Result<R> + Sync,
) -> Result<Vec<R>> {
    let Some((first, others)) = items.split_first() else {
        return Ok(Vec::new());
    };
    let first = read(first)?;
    iter::once(Ok(first))
        .chain(in_parallel(others, read))
        .collect()
}

fn transaction_at(transactions: &[B256], idx: u32) -> Option<B256> {
    transactions.get(idx.checked_sub(1)? as usize).copied()
}

/// Whether two Facts are of the same write, whatever each knows about it.
fn same_place(one: &Fact, other: &Fact) -> bool {
    one.at == other.at
        && one.account == other.account
        && one.kind.tag() == other.kind.tag()
        && one.storage().map(|storage| storage.slot) == other.storage().map(|storage| storage.slot)
}

/// What a block shows wrong about the layouts of these Facts. The block
/// keeps the first such write of an entry, which can be another account's.
fn used_and_wrong<'f>(
    layouts: &LayoutSet,
    contradictions: &[(LayoutId, Contradiction)],
    facts: impl IntoIterator<Item = &'f Fact>,
) -> Vec<(B256, Contradiction)> {
    if contradictions.is_empty() {
        return Vec::new();
    }
    let used: BTreeSet<LayoutId> = facts
        .into_iter()
        .filter(|fact| fact.storage().is_some())
        .filter_map(|fact| layouts.at(fact.account, fact.at.idx))
        .flat_map(Layout::parts)
        .copied()
        .collect();
    contradictions
        .iter()
        .filter(|(file, _)| used.contains(file))
        .map(|(file, shown)| (file.0, shown.clone()))
        .collect()
}

fn source_line(source: &Source) -> SourceLine {
    SourceLine {
        name: source.name.clone(),
        compiler: source.compiler.clone(),
        matched: source.matched,
    }
}

fn layout_line(described: &Described) -> LayoutLine {
    LayoutLine {
        id: described.layout.id().0,
        grade: described.grade,
    }
}

/// Whether an entry of a layout was shown wrong: here, or in the evidence
/// that came with the file.
fn contradicted(
    described: &Described,
    wrong: &[(B256, Contradiction)],
    file: LayoutId,
    entry: &str,
) -> bool {
    let here = wrong.iter().map(|(file, shown)| (*file, shown));
    let supplied = described.envelopes.iter().flat_map(|envelope| {
        let shown = envelope.contradictions().iter();
        shown.map(|shown| (envelope.layout().0, shown))
    });
    here.chain(supplied)
        .any(|(of, shown)| of == file.0 && shown.entry == entry)
}

/// Compares the name a reader expects at a slot with the layout.
fn slot_verdict(
    described: &Described,
    wrong: &[(B256, Contradiction)],
    slot: U256,
    expected: &str,
) -> SlotVerdict {
    let layout = &described.layout;
    let hits = layout.locate(slot, None).hits;
    let mut found: Vec<String> = Vec::new();
    for hit in &hits {
        let name = hit.label.join(".");
        if !found.contains(&name) {
            found.push(name);
        }
    }
    let entry = |name: &str| name.split('.').next().unwrap_or_default().to_owned();
    // A mapping has nothing at its own slot, and it is declared there.
    let declared = layout.label_at(slot);
    if declared == Some(expected)
        || found
            .iter()
            .any(|name| name == expected || entry(name) == expected)
    {
        let shown_wrong = layout
            .parts()
            .iter()
            .any(|file| contradicted(described, wrong, *file, &entry(expected)));
        return if shown_wrong {
            SlotVerdict::Contradicted
        } else {
            SlotVerdict::Match
        };
    }
    SlotVerdict::Mismatch {
        found: if found.is_empty() {
            declared.map(str::to_owned).into_iter().collect()
        } else {
            found
        },
        actual: layout
            .slot_of(&EntryPath::named(expected))
            .ok()
            .map(|path| path.eval()),
    }
}

fn source_part(source: &Source, want: &SourceWant) -> Result<SourcePart> {
    Ok(match want {
        SourceWant::Files => SourcePart::Files(
            source
                .files
                .iter()
                .map(|(path, text)| (path.clone(), text.len()))
                .collect(),
        ),
        SourceWant::Abi => SourcePart::Abi(source.abi.clone()),
        SourceWant::Layout => {
            let converted = from_source(source).map_err(|error| missing(error.to_string()))?;
            SourcePart::Layout(serde_json::from_slice(&converted.file).unwrap_or_default())
        }
        SourceWant::File(wanted) => {
            // The end of a path is enough when only one file has it.
            let ends = |path: &str| {
                path == wanted
                    || path
                        .strip_suffix(wanted.as_str())
                        .is_some_and(|before| before.ends_with('/'))
            };
            let exact = source.files.get_key_value(wanted);
            let mut matching = source.files.iter().filter(|(path, _)| ends(path));
            let (path, text) = match (exact, matching.next(), matching.next()) {
                (Some(exact), _, _) | (None, Some(exact), None) => exact,
                (None, None, _) => {
                    return Err(missing(format!("the source has no file {wanted}")));
                }
                (None, Some((one, _)), Some((other, _))) => {
                    return Err(usage(format!(
                        "{wanted} can be {one} or {other}, give more of the path"
                    )));
                }
            };
            SourcePart::File {
                path: path.clone(),
                text: text.clone(),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        time::Instant,
    };

    use super::*;

    #[test]
    fn the_first_is_read_alone_and_the_others_at_the_same_time() {
        let (started, done) = (AtomicUsize::new(0), AtomicBool::new(false));
        let read = |item: &usize| {
            if *item == 0 {
                thread::sleep(Duration::from_millis(50));
                done.store(true, SeqCst);
                return Ok((*item, started.load(SeqCst) == 0));
            }
            let after_the_first = done.load(SeqCst);
            started.fetch_add(1, SeqCst);
            // One that is read alone never sees the other start.
            let late = Instant::now() + Duration::from_secs(5);
            while started.load(SeqCst) < 2 && Instant::now() < late {
                thread::yield_now();
            }
            Ok((*item, after_the_first && started.load(SeqCst) == 2))
        };
        let found = first_and_then_all(&[0, 1, 2], read).unwrap();
        assert_eq!(found, [(0, true), (1, true), (2, true)]);
        let none: Vec<usize> = first_and_then_all(&[], |item: &usize| Ok(*item)).unwrap();
        assert!(none.is_empty());
    }
}
