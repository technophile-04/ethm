//! `logs`: what contracts emitted in a range of blocks, one by one, by group,
//! or as what moved.
//!
//! The logs are counted, picked and put in order by their raw values. Only
//! then are the tokens and accounts of those that are shown asked what they
//! are called, so a question about 20,000 logs costs as many round trips as
//! one about ten.

mod fetched;
mod picked;

pub(crate) use self::fetched::logs_of;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use self::picked::{Meant, fields_of};
use alloy_json_abi::Event;
use alloy_primitives::{Address, B256, U256, U512};
use ethm_providers::{
    BlockRange, BlockRef, ContractCall, FunctionName, Head, Log, LogFilter, NameOrigin, Resolved,
    ResolvedBy, Rpc, Selector, StateQuery,
};
use ethm_state::{BlockId, Header, State};
use ethm_views::Value;
use serde::{Deserialize, Serialize};

use crate::{
    amount::{Amount, Token},
    answer::{
        Answer, Blocks, Data, Flow, Found, Group, GroupKey, Kind, LogsCard, Money, NetLine,
        Reading, Shown, Subject,
    },
    badge::ValueWord,
    decode,
    engine::{Command, QueryError, head_of},
    events::{Ledger, Thing},
    known::Questions,
    target::BlockAt,
    total::Total,
    units::Source as TokenOf,
};

/// The most logs of one answer.
pub const MOST_EVENTS: usize = 50_000;
/// The most blocks that are read when nothing says which logs to look for.
pub const MOST_WHOLE: u64 = 50;
/// How many blocks are read when nobody says.
pub const USUAL_BLOCKS: u64 = 50;
/// The most kinds of event that a database is asked for.
const MOST_UNKNOWN: usize = 20;
/// The most blocks whose receipts are held against their headers.
const MOST_PROVEN: u64 = 64;

/// What an answer from checked receipts has to say of its amounts.
pub(crate) const WHOLE_NUMBERS: &str =
    "amounts are whole numbers here: only a node says how many decimals a token has";
/// What it has to say when no source of trust is there for its headers.
pub(crate) const UNSIGNED: &str =
    "the receipts match the headers of their blocks, and nobody signed for those headers";

/// How far back a question goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Last {
    /// So many blocks.
    Blocks(u64),
    /// So many seconds.
    Seconds(u64),
}

/// The blocks that a question is about, as they were named.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlocksAsked {
    /// How many, up to the last one.
    pub last: Option<Last>,
    /// The first one.
    pub from: Option<BlockAt>,
    /// The last one. It is the newest when nobody says.
    pub to: Option<BlockAt>,
}

/// What to make of the logs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogsForm {
    /// Each one, the newest first.
    #[default]
    Events,
    /// How many there are for each value of these fields.
    Groups(Vec<String>),
    /// What each account gained and lost.
    Net,
}

/// What `logs` is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogsAsked {
    /// The contracts, and after them the event when one is meant. A last word
    /// that is no Label is an event.
    pub what: Vec<String>,
    /// The blocks.
    pub blocks: BlocksAsked,
    /// Fields that have to have these values.
    pub fields: Vec<(String, String)>,
    /// An account that one of the indexed fields has to name.
    pub involving: Option<String>,
    /// What to make of them.
    pub form: LogsForm,
    /// The field to put them in order by, or `count`.
    pub by: Option<String>,
    /// How many to show. All when nobody says.
    pub most: Option<usize>,
}

/// A log with what it says, before anything in it has a name.
pub(crate) struct Heard {
    pub(crate) log: Log,
    event: Option<(Event, Option<NameOrigin>)>,
    fields: Option<Vec<Shown>>,
}

/// What came of one amount in a group.
#[derive(Clone, Copy, Default)]
struct Sum {
    total: Total,
    /// A log that has it, whose token is the token of all.
    of: usize,
}

/// Whose token an amount is: the field, the contract, the pool when the rule
/// looks at one, and which token of them. Two events of one contract can have
/// amounts of two tokens in one place.
type Unit = (usize, Address, Option<B256>, TokenOf);

impl Heard {
    /// The place of a field.
    fn place(&self, field: &str) -> Option<usize> {
        let (event, _) = self.event.as_ref()?;
        event.inputs.iter().position(|it| it.name == field)
    }

    /// Whether it is an event with this name.
    pub(crate) fn is_called(&self, name: &str) -> bool {
        self.event
            .as_ref()
            .is_some_and(|(event, _)| event.name == name)
    }

    /// The name of its first field that is indexed, which is what others look
    /// for it by.
    pub(crate) fn first_indexed(&self) -> Option<String> {
        let (event, _) = self.event.as_ref()?;
        let field = event.inputs.iter().find(|it| it.indexed)?;
        (!field.name.is_empty()).then(|| field.name.clone())
    }

    fn field(&self, field: &str) -> Option<&Shown> {
        self.fields.as_ref()?.get(self.place(field)?)
    }

    fn kind(&self, names: &BTreeMap<Selector, Vec<String>>) -> Kind {
        if let Some((event, origin)) = &self.event {
            return Kind {
                name: Some(event.name.clone()),
                origin: *origin,
            };
        }
        let topic = self.log.topics.first().map(|it| Selector::Event(*it));
        let signature = topic.and_then(|it| names.get(&it)?.first());
        let name = signature.and_then(|it| Some(it.split_once('(')?.0.to_owned()));
        Kind {
            origin: name.is_some().then_some(NameOrigin::FourByte),
            name,
        }
    }
}

/// The newest block of a question, by whom it comes from.
enum Newest<'s> {
    Told(Head),
    /// `last` is the last block of the range.
    Checked {
        state: &'s State,
        newest: Box<Header>,
        last: Box<Header>,
    },
}

/// Where the logs of a range come from.
enum Source<'s> {
    /// A node, which finds them. `last` is the last block of the range.
    Node { range: BlockRange, last: Head },
    /// The receipts of these blocks, the oldest first.
    Headers {
        state: &'s State,
        headers: Vec<Header>,
    },
}

impl Source<'_> {
    fn range(&self) -> BlockRange {
        match self {
            Self::Node { range, .. } => *range,
            Self::Headers { headers, .. } => {
                let number = |it: Option<&Header>| it.expect("a range has a block").number();
                BlockRange {
                    from: number(headers.first()),
                    to: number(headers.last()),
                }
            }
        }
    }
}

/// How many blocks a question may read.
#[derive(Clone, Copy)]
struct Limit {
    most: u64,
    /// What makes it so.
    of: &'static str,
    /// What to do about it.
    advice: &'static str,
}

impl Limit {
    /// `is_narrow` says that a node can look for the logs: by a contract, or by
    /// a topic. Without either it has to give all that its blocks have.
    fn of(is_narrow: bool, is_checked: bool) -> Self {
        let (most, of, advice) = match (is_narrow, is_checked) {
            (false, _) => (
                MOST_WHOLE,
                "without a contract, an event or --involving",
                ": name one of them, or give a shorter range",
            ),
            (true, true) => (MOST_PROVEN, "with --verify", ""),
            (true, false) => (u64::MAX, "", ""),
        };
        Self { most, of, advice }
    }

    fn check(self, blocks: u64) -> Result<(), QueryError> {
        match blocks > self.most {
            true => Err(self.passed(&blocks.to_string())),
            false => Ok(()),
        }
    }

    fn passed(self, blocks: &str) -> QueryError {
        let Self { most, of, advice } = self;
        QueryError::Usage(format!(
            "{of} at most {most} blocks are read, and that is {blocks}{advice}"
        ))
    }
}

/// What the name of a block says by itself.
enum Known {
    Number(u64),
    /// Only the block says which number it has.
    Named(BlockRef),
}

fn numbered(at: BlockAt, newest: u64) -> Result<Known, QueryError> {
    match (at, at.number(newest)) {
        (_, Some(number)) if number <= newest => Ok(Known::Number(number)),
        (_, Some(number)) => Err(QueryError::Usage(format!(
            "there is no block {number} yet: the newest one here is {newest}"
        ))),
        (BlockAt::Is(at), None) => Ok(Known::Named(at)),
        (BlockAt::Back(back), None) => Err(QueryError::Usage(format!(
            "there is no block {back} before the newest one, which is {newest}"
        ))),
    }
}

/// The first of so many blocks up to `to`.
fn first_of(count: u64, to: u64) -> Result<u64, QueryError> {
    match count {
        0 => Err(QueryError::Usage("the last 0 blocks have nothing".into())),
        _ => Ok((to + 1).saturating_sub(count)),
    }
}

pub(crate) fn in_order(from: u64, to: u64) -> Result<BlockRange, QueryError> {
    match from > to {
        true => Err(QueryError::Usage(format!(
            "the range starts at block {from}, after its end at block {to}"
        ))),
        false => Ok(BlockRange { from, to }),
    }
}

/// The header of a block as a question names it, up to `newest`.
pub(crate) fn checked_block(
    state: &State,
    at: BlockAt,
    newest: &Header,
) -> Result<Header, QueryError> {
    let id = match numbered(at, newest.number())? {
        Known::Number(number) if number == newest.number() => return Ok(newest.clone()),
        Known::Number(number) => BlockId::Number(number),
        Known::Named(BlockRef::Hash(hash)) => BlockId::Hash(hash),
        Known::Named(_) => BlockId::Finalized,
    };
    Ok(state.find(id)?)
}

/// The headers of the blocks that are meant, the oldest first. Each is the
/// parent of the next, up to `last`.
///
/// Which blocks they are is read from these headers alone. A node that says
/// another time or another number of a block would make the range shorter, and
/// nothing in the answer would tell what was left out.
fn checked_blocks(
    state: &State,
    asked: &BlocksAsked,
    newest: &Header,
    last: &Header,
    limit: Limit,
) -> Result<Vec<Header>, QueryError> {
    let to = last.number();
    let first = match (asked.from, asked.last) {
        (Some(at), _) => {
            let number = match numbered(at, newest.number())? {
                Known::Number(number) => number,
                Known::Named(_) => checked_block(state, at, newest)?.number(),
            };
            in_order(number, to)?.from
        }
        (None, Some(Last::Blocks(count))) => first_of(count, to)?,
        (None, None) => first_of(USUAL_BLOCKS, to)?,
        (None, Some(Last::Seconds(seconds))) => {
            let since = last.timestamp().saturating_sub(seconds);
            let headers = state.since(since, last, limit.most)?;
            return headers.ok_or_else(|| limit.passed("more"));
        }
    };
    limit.check(in_order(first, to)?.blocks())?;
    let headers = state.range(first, last)?;
    if let Some(BlockAt::Is(BlockRef::Hash(hash))) = asked.from
        && headers.first().is_none_or(|it| it.hash() != hash)
    {
        return Err(QueryError::Usage(format!(
            "block {hash} is not on the chain that block {to} is on"
        )));
    }
    Ok(headers)
}

impl Command<'_> {
    /// With `proofs` the logs are those that the headers of the blocks commit
    /// to, up to the block that is named beside them, or the newest one that
    /// somebody signed for.
    pub(crate) fn logs(
        mut self,
        asked: &LogsAsked,
        proofs: Option<(&State, BlockAt)>,
    ) -> Result<Answer, QueryError> {
        let newest = match proofs {
            None => Newest::Told(self.pin()?),
            Some((state, at)) => {
                let newest = checked_block(state, at, &state.head()?.latest)?;
                let last = self.pin_proven(state, &asked.blocks, at, &newest)?;
                Newest::Checked {
                    state,
                    newest: newest.into(),
                    last: last.into(),
                }
            }
        };
        let (resolved, event) = self.contracts_and_event(&asked.what)?;
        let contracts: Vec<Address> = resolved.iter().map(|it| it.address).collect();
        let has_topic = event.is_some() || asked.involving.is_some() || !asked.fields.is_empty();
        let limit = Limit::of(has_topic || !contracts.is_empty(), proofs.is_some());
        let source = match &newest {
            Newest::Told(newest) => {
                let range = self.range(&asked.blocks, USUAL_BLOCKS, *newest)?;
                limit.check(range.blocks())?;
                self.hold_last(range.to, *newest)?;
                let last = self.pin()?;
                Source::Node { range, last }
            }
            Newest::Checked {
                state,
                newest,
                last,
            } => {
                let headers = checked_blocks(state, &asked.blocks, newest, last, limit)?;
                Source::Headers { state, headers }
            }
        };
        let range = source.range();
        for contract in &contracts {
            self.wants(*contract, None::<FunctionName>);
        }
        if let [contract] = contracts[..] {
            self.is_target(contract);
        }
        let until = self.until;
        let fetch = |rpc: &Rpc, filters: &[LogFilter]| match &source {
            Source::Node { range, last } => fetched::told(rpc, filters, *range, *last, until),
            Source::Headers { state, headers } => Ok(fetched::proven(state, filters, headers)?),
        };
        // What is kept of the contracts says what to ask for, so the logs are
        // asked for while it is seen whether that still holds.
        let known: Option<Vec<_>> = contracts.iter().map(|it| self.recall(*it)).collect();
        let known = known.and_then(|known| {
            let picked = self.picked(&contracts, event.as_deref(), asked).ok()?;
            Some((known, picked))
        });
        let early = match known {
            None => {
                self.settle(&contracts)?;
                None
            }
            Some((known, picked)) => {
                let logs = self.settle_beside(&contracts, |rpc| fetch(rpc, &picked.filters))?;
                let mut both = contracts.iter().zip(&known);
                let is_same = both.all(|(it, known)| {
                    self.contract(*it).is_some_and(|it| Arc::ptr_eq(&it, known))
                });
                is_same.then_some((picked, logs))
            }
        };
        // A wallet that runs the code of a contract emits what that does.
        let behind = self.delegates_of(&contracts);
        if !behind.is_empty() {
            self.settle(&behind)?;
        }
        let mut wallets = contracts.iter();
        if let Some(wallet) = wallets.find(|it| self.wallets.get(*it) == Some(&None)) {
            return Err(QueryError::Usage(format!(
                "there is no contract at {wallet}, so it emits nothing: `--involving {wallet}` finds the events that name it"
            )));
        }
        let (picked, logs) = match early {
            Some((picked, logs)) => (picked, logs?),
            None => {
                let picked = self.picked(&contracts, event.as_deref(), asked)?;
                let logs = fetch(&self.rpc, &picked.filters)?;
                (picked, logs)
            }
        };
        if logs.left_out > 0 {
            self.note(&format!(
                "block {} alone has {} events more: these are its last {MOST_EVENTS}, so name a contract or an event",
                logs.from, logs.left_out
            ));
        }
        let blocks = Blocks {
            from: logs.from,
            to: range.to,
            seconds: logs.seconds,
            asked: (logs.from != range.from).then_some(range.from),
        };
        let mut heard: Vec<Heard> = logs.logs.into_iter().map(|it| self.hear(it)).collect();
        heard.retain(|it| picked.has(it));

        let meant = &picked.meant;
        let transactions: BTreeSet<B256> = heard.iter().map(|it| it.log.transaction_hash).collect();
        let found = match &asked.form {
            LogsForm::Events => self.each(&heard, asked)?,
            LogsForm::Groups(fields) => self.groups(&heard, meant, fields, asked)?,
            LogsForm::Net => self.net(&heard, asked)?,
        };
        let card = LogsCard {
            targets: self.subjects(&resolved),
            event: match (&event, &meant.events[..]) {
                (Some(_), [event, ..]) => Some(event.name.clone()),
                _ => None,
            },
            blocks,
            stopped: logs.stopped.as_ref().map(ToString::to_string),
            count: heard.len(),
            transactions: transactions.len(),
            kinds: self.kinds(heard.iter()),
            found,
        };
        let names = card.names();
        // Which account a name of ENS stands for is only what a node says.
        let is_proven = logs.is_proven && self.resolved.is_empty();
        if proofs.is_some() {
            self.note(match (is_proven, !self.resolved.is_empty()) {
                (true, _) => WHOLE_NUMBERS,
                (false, true) => {
                    "not proven: which account a name of ENS stands for is what a node says"
                }
                (false, false) => UNSIGNED,
            });
        }
        let mut answer = self.finish(Data::Logs(Box::new(card)), names);
        if is_proven {
            answer.trust.values = ValueWord::Proven;
        }
        Ok(answer)
    }

    /// Holds the command to the last block of a range, so that a contract is
    /// what it was then and a token has the decimals it had. The node need not
    /// have that state any more.
    fn hold_last(&mut self, last: u64, newest: Head) -> Result<(), QueryError> {
        if last != newest.number {
            let last = self.rpc.head(BlockRef::Number(last))?;
            self.hold(last);
            self.newest = Some(newest);
        }
        Ok(())
    }

    /// Holds the command to the last block of the range that is checked. The
    /// block that is named beside it, `at`, only says from where to count, and
    /// need not be on the chain of the range at all.
    fn pin_proven(
        &mut self,
        state: &State,
        asked: &BlocksAsked,
        at: BlockAt,
        newest: &Header,
    ) -> Result<Header, QueryError> {
        let last = match asked.to {
            Some(to) => checked_block(state, to, newest)?,
            None => newest.clone(),
        };
        let is_final = asked.to.unwrap_or(at) == BlockRef::Finalized.into();
        self.is_final = is_final.then_some(true);
        self.hold_checked(&last);
        let latest = head_of(&state.head()?.latest);
        self.newest = (latest.hash != last.hash()).then_some(latest);
        Ok(last)
    }

    /// The accounts of a question as an answer names them.
    pub(crate) fn subjects(&self, resolved: &[Resolved]) -> Vec<Subject> {
        let one = |it: &Resolved| Subject {
            account: self.party(it.address),
            ens_name: match it.by {
                ResolvedBy::Ens { .. } => Some(it.name.clone()),
                ResolvedBy::Label => None,
            },
        };
        resolved.iter().map(one).collect()
    }

    /// The blocks that are meant, all of them up to the head.
    pub(crate) fn range(
        &self,
        asked: &BlocksAsked,
        usual: u64,
        head: Head,
    ) -> Result<BlockRange, QueryError> {
        let number = |at: BlockAt| -> Result<u64, QueryError> {
            Ok(match numbered(at, head.number)? {
                Known::Number(number) => number,
                Known::Named(at) => self.rpc.head(at)?.number,
            })
        };
        let to = asked.to.map_or(Ok(head.number), number)?;
        let from = match (asked.from, asked.last) {
            (Some(from), _) => number(from)?,
            (None, Some(Last::Seconds(seconds))) => {
                let last = match to == head.number {
                    true => head,
                    false => self.rpc.head(BlockRef::Number(to))?,
                };
                let since = last.timestamp.saturating_sub(seconds);
                self.rpc.first_block_since(since, last)?
            }
            (None, Some(Last::Blocks(count))) => first_of(count, to)?,
            (None, None) => first_of(usual, to)?,
        };
        in_order(from, to)
    }

    /// What a log says by itself.
    pub(crate) fn hear(&self, log: Log) -> Heard {
        let event = self.event(&log);
        let fields = event.as_ref();
        let fields = fields.and_then(|(event, _)| decode::fields(event, &log));
        Heard { log, event, fields }
    }

    /// How often there is each kind of event, the most frequent first. A
    /// database is asked for the names of the most frequent that no ABI has.
    pub(crate) fn kinds<'h>(
        &mut self,
        heard: impl Iterator<Item = &'h Heard> + Clone,
    ) -> Vec<(Kind, usize)> {
        let mut open: BTreeMap<B256, (usize, &Log)> = BTreeMap::new();
        for it in heard.clone().filter(|it| it.event.is_none()) {
            if let Some(topic) = it.log.topics.first() {
                open.entry(*topic).or_insert((0, &it.log)).0 += 1;
            }
        }
        let mut open: Vec<(usize, &Log)> = open.into_values().collect();
        open.sort_by_key(|(count, log)| (std::cmp::Reverse(*count), log.topics[0]));
        open.truncate(MOST_UNKNOWN);
        let names = self.signatures_around(open.into_iter().map(|(_, log)| log), Vec::new());
        let mut kinds: Vec<(Kind, usize)> = Vec::new();
        for it in heard {
            let kind = it.kind(&names);
            match kinds.iter_mut().find(|(known, _)| *known == kind) {
                Some((_, count)) => *count += 1,
                None => kinds.push((kind, 1)),
            }
        }
        kinds.sort_by(|(one, times), (other, more)| {
            (one.name.is_none(), more, &one.name).cmp(&(other.name.is_none(), times, &other.name))
        });
        kinds
    }

    // --- One by one ---

    fn each(&mut self, heard: &[Heard], asked: &LogsAsked) -> Result<Found, QueryError> {
        let mut all: Vec<&Heard> = heard.iter().rev().collect();
        if let Some(by) = &asked.by {
            self.can_compare(heard, by)?;
            let has_it = all.iter().any(|it| it.field(by).is_some());
            if !has_it && !heard.is_empty() {
                return Err(no_field(heard, by, "a listing"));
            }
            all.sort_by_key(|it| std::cmp::Reverse(it.field(by).and_then(size)));
        }
        if asked.by.is_some() {
            // Their order is by all of them.
            self.amounts_in(heard.iter().map(|it| &it.log));
        }
        all.truncate(asked.most.unwrap_or(usize::MAX));
        self.amounts_in(all.iter().map(|it| &it.log));
        let logs = || all.iter().map(|it| &it.log);
        let questions = self.settled(|command| command.names_around(&[], logs()))?;
        let signatures = self.signatures_around(logs(), Vec::new());
        let events = logs().map(|log| self.decoded(log, &questions, &signatures));
        Ok(Found::Events(events.collect()))
    }

    /// Whether the values of a field can be put in order: amounts of two tokens
    /// cannot.
    fn can_compare(&self, heard: &[Heard], field: &str) -> Result<(), QueryError> {
        let mut unit = None;
        for it in heard {
            let Some(at) = it.place(field) else { continue };
            let of = self.units_of(it).into_iter().find(|unit| unit.0 == at);
            if *unit.get_or_insert(of) != of {
                return Err(QueryError::Usage(format!(
                    "`{field}` is an amount of more than one token here, and those have no order: pick one contract or pool"
                )));
            }
        }
        Ok(())
    }

    /// The amounts in a log, each with whose token it is of.
    fn units_of(&self, heard: &Heard) -> Vec<Unit> {
        let mut units = Vec::new();
        self.with_event(&heard.log, |_, rule, place| {
            let pool = place.pool.filter(|_| rule.is_of_pool());
            let amounts = rule.amounts(place);
            units.extend(amounts.map(|(at, of)| (at, place.contract, pool, of)));
        });
        units
    }

    /// The same, without those that have no sum.
    fn units_to_add(&self, heard: &Heard) -> Vec<Unit> {
        let mut has_sums = false;
        self.with_event(&heard.log, |_, rule, _| has_sums = rule.has_sums());
        match has_sums {
            true => self.units_of(heard),
            false => Vec::new(),
        }
    }

    // --- By group ---

    fn groups(
        &mut self,
        heard: &[Heard],
        meant: &Meant,
        fields: &[String],
        asked: &LogsAsked,
    ) -> Result<Found, QueryError> {
        #[derive(Default)]
        struct Gathered {
            /// The first log of it, for the values of its key.
            first: usize,
            count: usize,
            sums: BTreeMap<Unit, Sum>,
        }
        let is_known = |field: &String| {
            let mut inputs = meant.events.iter().flat_map(|it| &it.inputs);
            Column::read(field).is_some()
                || inputs.any(|it| it.name == *field)
                || heard.iter().any(|it| it.place(field).is_some())
        };
        if let Some(field) = fields.iter().find(|it| !is_known(it)) {
            return Err(no_field(heard, field, "--group"));
        }
        self.amounts_in(heard.iter().map(|it| &it.log));
        let mut order: Vec<String> = Vec::new();
        let mut all: BTreeMap<String, Gathered> = BTreeMap::new();
        for (at, it) in heard.iter().enumerate() {
            // A log without the field is in no group of it.
            let Some(key) = key(it, fields) else { continue };
            let group = all.entry(key.clone()).or_insert_with(|| {
                order.push(key);
                Gathered {
                    first: at,
                    ..Gathered::default()
                }
            });
            group.count += 1;
            for unit in self.units_to_add(it) {
                let shown = it.fields.as_ref().and_then(|all| all.get(unit.0));
                let Some((count, negative)) = shown.and_then(signed) else {
                    continue;
                };
                let sum = group.sums.entry(unit).or_insert(Sum {
                    of: at,
                    ..Sum::default()
                });
                sum.total.add(count, negative);
            }
        }
        // The newest first among those that are alike.
        order.reverse();
        let of_time = fields
            .iter()
            .all(|it| matches!(Column::read(it), Some(Column::Transaction | Column::Block)));
        match asked.by.as_deref() {
            None if of_time => {}
            None | Some("count") => order.sort_by_key(|it| std::cmp::Reverse(all[it].count)),
            Some(by) => {
                self.can_compare(heard, by)?;
                let place = heard.iter().find_map(|it| it.place(by));
                let has_sum = |at: usize| {
                    let mut units = all.values().flat_map(|it| it.sums.keys());
                    units.any(|unit| unit.0 == at)
                };
                let Some(place) = place.filter(|at| has_sum(*at)) else {
                    if heard.is_empty() {
                        return Ok(Found::groups(fields, Vec::new(), 0));
                    }
                    return Err(no_field(
                        heard,
                        by,
                        "--by with --group, which takes `count` or an amount,",
                    ));
                };
                let sum = |it: &String| {
                    let its = all[it].sums.iter().filter(|(unit, _)| unit.0 == place);
                    its.fold(U512::ZERO, |all, (_, sum)| all + sum.total.size())
                };
                order.sort_by_key(|it| std::cmp::Reverse(sum(it)));
            }
        }
        let total = order.len();
        order.truncate(asked.most.unwrap_or(usize::MAX));

        let chosen: Vec<&Gathered> = order.iter().map(|it| &all[it]).collect();
        let shown: BTreeSet<usize> = chosen
            .iter()
            .flat_map(|it| it.sums.values().map(|sum| sum.of).chain([it.first]))
            .collect();
        let logs = || shown.iter().map(|at| &heard[*at].log);
        let questions = self.settled(|command| command.names_around(&[], logs()))?;
        let signatures = self.signatures_around(logs(), Vec::new());
        let mut read = BTreeMap::new();
        for at in &shown {
            read.insert(*at, self.decoded(&heard[*at].log, &questions, &signatures));
        }
        let groups = chosen.into_iter().map(|it| {
            let first = &read[&it.first];
            let key = fields.iter().map(|field| match Column::read(field) {
                Some(Column::Contract) => GroupKey::Contract(first.emitter.clone()),
                Some(Column::Transaction) => GroupKey::Transaction {
                    hash: first.transaction,
                    block: first.block,
                },
                Some(Column::Block) => GroupKey::Block(first.block),
                Some(Column::Event) => GroupKey::Event(Kind {
                    name: first.name.clone(),
                    origin: first.origin,
                }),
                None => {
                    let place = heard[it.first].place(field);
                    let value = first.fields.as_ref().zip(place);
                    let value = value.and_then(|(all, at)| all.get(at)).cloned();
                    GroupKey::Field(value.expect("a log of the group has the field"))
                }
            });
            // Two units of one token, such as two pools of it, are one sum.
            let mut sums: Vec<(String, Token, Total)> = Vec::new();
            for (unit, sum) in &it.sums {
                let fields = read[&sum.of].fields.as_ref();
                let Some(shown) = fields.and_then(|all| all.get(unit.0)) else {
                    continue;
                };
                let Some(Reading::Amount(amount)) = &shown.reading else {
                    continue;
                };
                let known = sums
                    .iter_mut()
                    .find(|(name, token, _)| *name == shown.name && *token == amount.token);
                match known {
                    Some((.., total)) => total.merge(sum.total),
                    None => sums.push((shown.name.clone(), amount.token.clone(), sum.total)),
                }
            }
            let sums = sums.into_iter().map(|(name, token, total)| {
                let amount = Amount {
                    raw: total.size(),
                    negative: total.is_negative(),
                    token,
                };
                (name, amount)
            });
            Group {
                key: key.collect(),
                count: it.count,
                sums: sums.collect(),
            }
        });
        let groups = groups.collect();
        Ok(Found::groups(fields, groups, total))
    }

    // --- What moved ---

    fn net(&mut self, heard: &[Heard], asked: &LogsAsked) -> Result<Found, QueryError> {
        if asked.by.as_deref().is_some_and(|by| by != "count") {
            return Err(QueryError::Usage(
                "--net is in the order of what each account gained and lost, so without --by"
                    .into(),
            ));
        }
        self.amounts_in(heard.iter().map(|it| &it.log));
        let mut ledger = Ledger::default();
        let mut entered: BTreeMap<Address, usize> = BTreeMap::new();
        for it in heard {
            if self.enter(&mut ledger, &it.log).is_some() {
                *entered.entry(it.log.address).or_default() += 1;
            }
        }
        if entered.is_empty() && !heard.is_empty() {
            return Err(QueryError::Usage(
                "--net needs events that say who gave how much to whom, such as `Transfer`, and there is none among these"
                    .into(),
            ));
        }
        // By token: what is left for each account, the items of a collection
        // counted.
        let mut flows: BTreeMap<Address, Vec<(Address, Tally)>> = BTreeMap::new();
        for (account, left) in ledger.net() {
            let mut tallies: BTreeMap<Address, Tally> = BTreeMap::new();
            for it in left {
                let (token, is_item) = match it.thing {
                    Thing::Token(token) => (token, false),
                    Thing::Item(token, _) => (token, true),
                };
                let tally = tallies.entry(token).or_insert(Tally {
                    total: Total::default(),
                    largest: it.largest,
                    is_item,
                });
                tally.total.merge(it.total);
                if it.largest.0 > tally.largest.0 {
                    tally.largest = it.largest;
                }
            }
            for (token, tally) in tallies {
                if !tally.total.is_zero() {
                    flows.entry(token).or_default().push((account, tally));
                }
            }
        }
        let mut order: Vec<Address> = entered.keys().copied().collect();
        order.sort_by_key(|it| (std::cmp::Reverse(entered[it]), *it));
        let most = asked.most.unwrap_or(usize::MAX);
        // One who wants the largest of each way does not want them of 500 tokens.
        let tokens = order.len();
        order.truncate(most);
        let mut picked = Vec::new();
        for token in order {
            let mut all = flows.remove(&token).unwrap_or_default();
            all.sort_by_key(|(_, it)| std::cmp::Reverse(it.total.size()));
            let accounts = all.len();
            let is_lost = |it: &(Address, Tally)| it.1.total.is_negative();
            let (mut lost, mut gained): (Vec<_>, Vec<_>) = all.into_iter().partition(is_lost);
            lost.truncate(most);
            gained.truncate(most);
            picked.push((token, accounts, gained, lost));
        }
        let mut about: Vec<Address> = Vec::new();
        for (token, _, gained, lost) in &picked {
            about.push(*token);
            about.extend(gained.iter().chain(lost).map(|(account, _)| *account));
        }
        let of_tokens: Vec<Address> = picked.iter().map(|it| it.0).collect();
        self.name_tokens(&of_tokens, &about, Vec::new())?;
        let mut flows = Vec::new();
        for (token, accounts, gained, lost) in picked {
            let line = |(account, tally): (Address, Tally)| {
                let (largest, negative, by) = tally.largest;
                // An item is no amount, so how many there were is a bare number.
                let money = |count, negative| match tally.is_item {
                    true => Money::new(Err(self.party(token)), count, negative),
                    false => self.money(Thing::Token(token), count, negative),
                };
                NetLine {
                    account: self.party(account),
                    net: money(tally.total.size(), tally.total.is_negative()),
                    largest: money(U512::from(largest), negative),
                    by,
                }
            };
            flows.push(Flow {
                token: self.party(token),
                events: entered[&token],
                accounts,
                gained: gained.into_iter().map(line).collect(),
                lost: lost.into_iter().map(line).collect(),
            });
        }
        Ok(Found::Net { flows, tokens })
    }

    /// Asks tokens what they are and `more`, and looks at those of `about` that
    /// the session has met, in one round trip.
    pub(crate) fn name_tokens(
        &mut self,
        tokens: &[Address],
        about: &[Address],
        more: Vec<ContractCall>,
    ) -> Result<Questions, QueryError> {
        self.settled(|command| {
            let mut questions = Questions::default();
            for call in &more {
                questions.ask(call.clone());
            }
            for token in tokens {
                command.ask_token(&mut questions, *token);
            }
            let met = command.met_before(about);
            let look = command.look(&met, &mut questions);
            let needed = command.needed_by(tokens);
            if questions.calls.is_empty() && look.hints.codes.is_empty() {
                command.hold_units(&needed);
                return Ok(Some(questions));
            }
            let query = StateQuery {
                calls: questions.calls.clone(),
                hints: look.hints.clone(),
                ..StateQuery::default()
            };
            let at = command.at;
            let mut answer = command.beside_spans(&needed, |rpc| rpc.read(at, &query))?;
            command.hold(answer.head);
            questions.hear(std::mem::take(&mut answer.calls));
            if !command.looked(&look, &answer, &questions)? {
                return Ok(None);
            }
            command.hear_tokens(&questions);
            command.hold_units(&needed);
            if let Some(failure) = questions.unanswered() {
                command.note(&format!("not every token was read: {failure}"));
            }
            Ok(Some(questions))
        })
    }
}

/// What is left of a token for an account.
struct Tally {
    total: Total,
    largest: (U256, bool, B256),
    is_item: bool,
}

/// What a group can be of besides a field of the event.
enum Column {
    Contract,
    Transaction,
    Block,
    Event,
}

impl Column {
    fn read(text: &str) -> Option<Self> {
        Some(match text {
            "@contract" | "contract" => Self::Contract,
            "@tx" | "tx" => Self::Transaction,
            "@block" | "block" => Self::Block,
            "@event" | "event" => Self::Event,
            _ => return None,
        })
    }
}

/// What tells the group of a log from the others.
fn key(heard: &Heard, fields: &[String]) -> Option<String> {
    let mut key = String::new();
    for field in fields {
        let part = match Column::read(field) {
            Some(Column::Contract) => format!("{:?}", heard.log.address),
            Some(Column::Transaction) => format!("{:?}", heard.log.transaction_hash),
            Some(Column::Block) => format!("{}", heard.log.block_number),
            Some(Column::Event) => format!("{:?}", heard.log.topics.first()),
            None => format!("{:?}", heard.field(field)?.value),
        };
        key += &part;
        key.push('\n');
    }
    Some(key)
}

fn no_field(heard: &[Heard], field: &str, of: &str) -> QueryError {
    let mut events: Vec<Event> = Vec::new();
    for (event, _) in heard.iter().filter_map(|it| it.event.as_ref()) {
        if !events.contains(event) {
            events.push(event.clone());
        }
    }
    QueryError::Usage(match fields_of(&events).as_str() {
        "" => format!("nobody knows the fields of these events, so there is no `{field}` for {of}"),
        fields => format!("there is no field `{field}` for {of}. The fields are {fields}"),
    })
}

/// How much an integer is, and whether it is less than nothing.
fn signed(shown: &Shown) -> Option<(U256, bool)> {
    match &shown.value {
        Value::Uint(value) => Some((*value, false)),
        Value::Int(value) => Some((value.unsigned_abs(), value.is_negative())),
        _ => None,
    }
}

/// What a listing is put in order by: how large a value is, without its sign.
fn size(shown: &Shown) -> Option<U256> {
    signed(shown).map(|(count, _)| count)
}
