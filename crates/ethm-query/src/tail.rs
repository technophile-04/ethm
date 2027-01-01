//! `tail`: what happened in the last blocks, around some accounts or in all.

use std::{
    collections::{BTreeMap, BTreeSet},
    thread,
};

use alloy_primitives::{Address, B256, b256};
use ethm_providers::{
    Block, BlockRange, BlockRef, Called, ContractCall, FunctionName, LogFilter, OrderedLogs,
    Pinned, Rpc, RpcFailure, Selector, StateQuery, Transaction, in_parallel,
};
use ethm_views::Outcome;
use serde::{Deserialize, Serialize};

use crate::{
    answer::{
        Answer, BlockLine, Blocks, Data, Followed, Kind, NamedView, Shown, TailBlock, TailCard,
        TailTransaction, Tailed, ViewMove,
    },
    decode,
    engine::{Command, QueryError},
    events::{Ledger, Thing},
    known::Questions,
    logs::{BlocksAsked, Heard},
    spans::{Moment, Needed},
};

/// How many blocks the first look reads when nobody says.
pub const USUAL_TAIL: u64 = 10;
/// The most blocks of one look.
pub const MOST_TAIL: u64 = 100;
/// The most when no account is named, since each is read whole.
pub const MOST_TAIL_WHOLE: u64 = 50;
/// How many blocks to ask for in one request.
const TOGETHER: usize = 4;
/// The most Views that are followed.
const MOST_VIEWS: usize = 4;
/// The most transactions that are asked whether they succeeded.
const MOST_ASKED: usize = 40;
/// `Transfer(address,address,uint256)`.
const TRANSFER: B256 = b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

/// What `tail` is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailAsked {
    /// The accounts. Every block whole when there is none.
    pub targets: Vec<String>,
    /// The blocks. When none are named it goes on after `since`.
    pub blocks: BlocksAsked,
    /// The last block of the look before. When nobody says, the session does.
    pub since: Option<Pinned>,
}

/// A View with what it returned at some blocks.
pub(crate) struct Watched {
    pub(crate) view: NamedView,
    /// Without the blocks at whose end it did not return.
    pub(crate) values: BTreeMap<u64, Vec<Shown>>,
    /// The blocks for which the node did not say what it returned. That says
    /// nothing of whether it did.
    pub(crate) unsaid: BTreeSet<u64>,
}

impl Command<'_> {
    pub(crate) fn tail(mut self, asked: &TailAsked) -> Result<Answer, QueryError> {
        let head = self.pin()?;
        let mut resolved = Vec::new();
        for target in &asked.targets {
            let one = self.address(target)?;
            if resolved
                .iter()
                .all(|it: &ethm_providers::Resolved| it.address != one.address)
            {
                resolved.push(one);
            }
        }
        let most = match resolved.is_empty() {
            true => MOST_TAIL_WHOLE,
            false => MOST_TAIL,
        };
        let is_named = asked.blocks != BlocksAsked::default();
        let addresses: Vec<Address> = resolved.iter().map(|it| it.address).collect();
        let since = asked.since.or_else(|| self.handles.place(&addresses));
        let since = since.filter(|_| !is_named);
        let last_ones = |to: u64| BlockRange {
            from: (to + 1).saturating_sub(USUAL_TAIL),
            to,
        };
        // What was read before may not be on the chain any more, and nobody
        // says how much of it. Then the last blocks are read again.
        let mut is_reorg = false;
        let (mut range, mut skipped) = match since {
            // The node can be behind what was read already.
            Some(since) if since.number > head.number || since == head.pinned() => {
                return Ok(self.nothing_new(&resolved, since));
            }
            // The newest block is as high as the last one and is another one.
            Some(since) if since.number == head.number => {
                is_reorg = true;
                (last_ones(head.number), None)
            }
            Some(since) => {
                let from = since.number + 1;
                let first = from.max((head.number + 1).saturating_sub(most));
                let range = BlockRange {
                    from: first,
                    to: head.number,
                };
                (range, (first > from).then_some(from))
            }
            None => (self.range(&asked.blocks, USUAL_TAIL, head)?, None),
        };
        if range.blocks() > most {
            return Err(QueryError::Usage(format!(
                "at most {most} blocks are read here, and that is {}: `ethm logs` takes a longer range",
                range.blocks()
            )));
        }
        let mut found = self.around(&resolved, range)?;
        if let Some(since) = since
            && !is_reorg
            && skipped.is_none()
            && found.parent != since.hash
        {
            is_reorg = true;
            skipped = None;
            range.from = last_ones(range.to).from.min(range.from);
            found = self.around(&resolved, range)?;
        }
        if let Some(first) = skipped {
            self.note(&format!(
                "blocks {first} to {} were not read: at most {most} are read at once",
                range.from - 1
            ));
        }
        if is_reorg {
            self.note("blocks that were shown before are not on the chain any more, so the last ones are here again");
        }
        let card = TailCard {
            targets: self.subjects(&resolved),
            blocks: Blocks {
                from: range.from,
                to: range.to,
                seconds: found.seconds,
                asked: None,
            },
            followed: found.followed,
            found: found.tailed,
            has_change_lists: found.has_change_lists,
            last: found.last,
            is_reorg,
        };
        let names = card.names();
        Ok(self.finish(Data::Tail(Box::new(card)), names))
    }

    fn nothing_new(self, resolved: &[ethm_providers::Resolved], since: Pinned) -> Answer {
        let card = TailCard {
            targets: self.subjects(resolved),
            blocks: Blocks {
                from: since.number + 1,
                to: since.number,
                seconds: None,
                asked: None,
            },
            followed: Vec::new(),
            found: match resolved.is_empty() {
                true => Tailed::Blocks(Vec::new()),
                false => Tailed::Targets(Vec::new()),
            },
            has_change_lists: false,
            last: since,
            is_reorg: false,
        };
        let names = card.names();
        self.finish(Data::Tail(Box::new(card)), names)
    }

    fn around(
        &mut self,
        resolved: &[ethm_providers::Resolved],
        range: BlockRange,
    ) -> Result<Around, QueryError> {
        match resolved.is_empty() {
            true => self.all_of(range),
            false => {
                let targets: Vec<Address> = resolved.iter().map(|it| it.address).collect();
                self.about(&targets, range)
            }
        }
    }

    // --- Every block whole ---

    fn all_of(&mut self, range: BlockRange) -> Result<Around, QueryError> {
        let numbers: Vec<u64> = (range.from..=range.to).collect();
        let rpc = &self.rpc;
        let whole = in_parallel(&numbers, |it| rpc.whole_block(BlockRef::Number(*it)));
        let whole = whole.into_iter().collect::<Result<Vec<_>, _>>()?;
        let blocks: Vec<&Block> = whole.iter().map(|it| &it.block).collect();
        let ends = self.one_chain(&blocks)?;
        let mut lines = Vec::new();
        for it in &whole {
            lines.push(BlockLine {
                number: it.block.number,
                hash: it.block.hash,
                time: it.block.timestamp,
                block: self.block_card(it),
            });
        }
        Ok(ends.with(Tailed::Blocks(lines), Vec::new()))
    }

    /// Checks that blocks follow each other, and says what is around them.
    fn one_chain(&self, blocks: &[&Block]) -> Result<Ends, QueryError> {
        let is_next = |pair: &[&Block]| pair[1].parent_hash == pair[0].hash;
        let (Some(first), Some(last)) = (blocks.first(), blocks.last()) else {
            return Err(QueryError::Usage("there is no block to read".into()));
        };
        let is_head = self
            .head
            .is_none_or(|head| head.number != last.number || head.hash == last.hash);
        if !blocks.windows(2).all(is_next) || !is_head {
            return Err(QueryError::replaced(&self.rpc));
        }
        Ok(Ends {
            first: first.number,
            parent: first.parent_hash,
            last: Pinned {
                number: last.number,
                hash: last.hash,
            },
            seconds: last.timestamp.checked_sub(first.timestamp),
            has_change_lists: last.block_access_list_hash.is_some(),
        })
    }

    // --- Around some accounts ---

    fn about(&mut self, targets: &[Address], range: BlockRange) -> Result<Around, QueryError> {
        for target in targets {
            self.wants(*target, None::<FunctionName>);
        }
        if let [target] = targets {
            self.is_target(*target);
        }
        let words: Vec<B256> = targets.iter().map(|it| it.into_word()).collect();
        let moves = |topics| LogFilter {
            addresses: Vec::new(),
            topics,
        };
        // Whether a target is a contract is learned at the same time. One that
        // is none emits nothing.
        let filters = [
            moves(vec![vec![TRANSFER], words.clone()]),
            moves(vec![vec![TRANSFER], Vec::new(), words]),
            LogFilter {
                addresses: targets.to_vec(),
                topics: Vec::new(),
            },
        ];
        let numbers: Vec<u64> = (range.from..=range.to).collect();
        let chunks: Vec<&[u64]> = numbers.chunks(TOGETHER).collect();
        let (blocks, logs) = self.settle_beside(targets, |rpc| {
            Ok(thread::scope(|scope| {
                let logs = scope.spawn(|| in_parallel(&filters, |it| rpc.logs(it, range)));
                let blocks = in_parallel(&chunks, |it| rpc.blocks(it));
                (blocks, logs.join())
            }))
        })??;
        let logs = logs.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        let blocks: Result<Vec<Block>, RpcFailure> = blocks.into_iter().flatten().collect();
        let blocks = blocks?;
        let ends = self.one_chain(&blocks.iter().collect::<Vec<_>>())?;
        let mut all = OrderedLogs::default();
        for logs in logs {
            let added = all.add(logs?);
            added.map_err(|_| QueryError::replaced(&self.rpc))?;
        }
        let mut heard: BTreeMap<u64, Vec<Heard>> = BTreeMap::new();
        for ((number, _), log) in all.into_places() {
            let of_block = usize::try_from(number - range.from).ok();
            let block = of_block.and_then(|at| blocks.get(at));
            if block.is_none_or(|it| it.hash != log.block_hash) {
                return Err(QueryError::replaced(&self.rpc));
            }
            heard.entry(number).or_default().push(self.hear(log));
        }

        self.amounts_in(heard.values().flatten().map(|it| &it.log));

        // The transactions that are about them, by their block.
        let is_about = |it: &&Transaction, logs: &[Heard]| {
            targets.contains(&it.from)
                || it.to.is_some_and(|to| targets.contains(&to))
                || logs
                    .iter()
                    .any(|heard| heard.log.transaction_hash == it.hash)
        };
        let mut about: Vec<(&Block, Vec<&Transaction>)> = Vec::new();
        for block in &blocks {
            let logs = heard.get(&block.number).map_or(&[][..], Vec::as_slice);
            let its = block.transactions.iter().filter(|it| is_about(it, logs));
            let its: Vec<&Transaction> = its.collect();
            if !its.is_empty() {
                about.push((block, its));
            }
        }
        let logs = || heard.values().flatten().map(|it| &it.log);
        let called: Vec<Address> = about
            .iter()
            .flat_map(|(_, its)| its.iter().filter_map(|it| it.to))
            .collect();
        let rpc = self.rpc.clone();
        let (succeeded, named) = thread::scope(|scope| {
            let succeeded = scope.spawn(|| succeeded(&rpc, targets, &about, &heard));
            let mut names = || {
                let met = self.met_before(&called);
                let questions = self.settled(|command| command.names_around(&met, logs()))?;
                let selectors: BTreeSet<Selector> = about
                    .iter()
                    .flat_map(|(_, its)| its)
                    .filter(|it| it.to.is_some() && self.function(it).is_none())
                    .filter_map(|it| decode::selector(&it.input).map(Selector::Function))
                    .collect();
                let selectors = selectors.into_iter().collect();
                Ok::<_, QueryError>((questions, self.signatures_around(logs(), selectors)))
            };
            let named = names();
            (succeeded.join(), named)
        });
        let (succeeded, unsaid) =
            succeeded.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        if let Some(note) = unsaid.note() {
            self.note(&note);
        }
        let (questions, signatures) = named?;

        let watched = self.watched(targets, &ends, &about)?;
        let mut each = Vec::new();
        let mut before = range.from.saturating_sub(1);
        for (block, its) in &about {
            let logs = heard.get(&block.number).map_or(&[][..], Vec::as_slice);
            let mut all = Ledger::default();
            let mut transactions = Vec::new();
            for it in its {
                let own = || {
                    logs.iter()
                        .filter(|heard| heard.log.transaction_hash == it.hash)
                };
                let mut ledger = Ledger::default();
                let came = succeeded.get(&it.hash).copied();
                if came == Some(true)
                    && let Some(to) = it.to
                {
                    let coin = Thing::Token(Address::ZERO);
                    for ledger in [&mut ledger, &mut all] {
                        ledger.moves(it.from, to, coin, it.value, it.hash);
                    }
                }
                for heard in own() {
                    for ledger in [&mut ledger, &mut all] {
                        self.enter(ledger, &heard.log);
                    }
                }
                let events = own().map(|heard| self.decoded(&heard.log, &questions, &signatures));
                let events: Vec<_> = events.collect();
                transactions.push(TailTransaction {
                    hash: it.hash,
                    from: self.party(it.from),
                    to: it.to.map(|to| self.party(to)),
                    succeeded: came,
                    call: self.called_kind(it, &signatures),
                    events,
                    net: self.moved(&of(&ledger, targets)),
                });
            }
            let calls = its
                .iter()
                .filter(|it| it.to.is_some_and(|to| targets.contains(&to)));
            let mut calls_by: Vec<(Kind, usize)> = Vec::new();
            for it in calls {
                let kind = self.called_kind(it, &signatures).unwrap_or(Kind {
                    name: None,
                    origin: None,
                });
                match calls_by.iter_mut().find(|(known, _)| *known == kind) {
                    Some((_, count)) => *count += 1,
                    None => calls_by.push((kind, 1)),
                }
            }
            calls_by.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            let moves = watched.iter().enumerate().filter_map(|(view, it)| {
                let (_, old) = it.values.range(..=before).next_back()?;
                let new = it.values.get(&block.number)?;
                (old != new).then(|| ViewMove {
                    view,
                    before: old.clone(),
                    after: new.clone(),
                })
            });
            // What an account emits itself says more of it than who paid it.
            let own = logs.iter().filter(|it| targets.contains(&it.log.address));
            let own = self.kinds(own);
            let mut kinds = self.kinds(logs.iter());
            kinds.sort_by_key(|(kind, _)| !own.iter().any(|(it, _)| it == kind));
            each.push(TailBlock {
                number: block.number,
                hash: block.hash,
                time: block.timestamp,
                kinds,
                calls: calls_by,
                net: self.moved(&of(&all, targets)),
                moves: moves.collect(),
                transactions,
            });
            before = block.number;
        }
        let followed = watched.into_iter().filter_map(|it| {
            let (_, before) = it.values.first_key_value()?;
            let (_, after) = it.values.last_key_value()?;
            Some(Followed {
                before: before.clone(),
                after: after.clone(),
                view: it.view,
            })
        });
        Ok(ends.with(Tailed::Targets(each), followed.collect()))
    }

    /// The function that a transaction calls, by the ABI of what it calls.
    fn function(&self, it: &Transaction) -> Option<Kind> {
        let contract = self.contract(it.to?)?;
        let (abi, origin) = contract.abi()?;
        let selector = decode::selector(&it.input)?;
        let function = abi.functions().find(|it| it.selector() == selector)?;
        Some(Kind {
            name: Some(function.name.clone()),
            origin: Some(origin),
        })
    }

    /// The same, or by a database. None when it calls nothing.
    pub(crate) fn called_kind(
        &self,
        it: &Transaction,
        signatures: &BTreeMap<Selector, Vec<String>>,
    ) -> Option<Kind> {
        it.to?;
        let selector = decode::selector(&it.input)?;
        if let Some(known) = self.function(it) {
            return Some(known);
        }
        let known = signatures.get(&Selector::Function(selector));
        let name = known.and_then(|all| Some(all.first()?.split_once('(')?.0.to_owned()));
        Some(Kind {
            origin: name
                .is_some()
                .then_some(ethm_providers::NameOrigin::FourByte),
            name,
        })
    }

    // --- Views ---

    /// What the Views of the session on these accounts returned before the
    /// first block, in each block with something, and at the end.
    fn watched(
        &mut self,
        targets: &[Address],
        ends: &Ends,
        about: &[(&Block, Vec<&Transaction>)],
    ) -> Result<Vec<Watched>, QueryError> {
        let mut views = self.handles.views();
        views.retain(|it| targets.contains(&it.call.spec.target));
        views.truncate(MOST_VIEWS);
        if views.is_empty() || ends.first == 0 {
            return Ok(Vec::new());
        }
        let mut points = vec![Pinned {
            number: ends.first - 1,
            hash: ends.parent,
        }];
        points.extend(about.iter().map(|(block, _)| Pinned {
            number: block.number,
            hash: block.hash,
        }));
        if points
            .last()
            .is_some_and(|it| it.number != ends.last.number)
        {
            points.push(ends.last);
        }
        let mut watched = self.values_in(views, &points)?;
        // One that returned nothing anywhere is not followed. It is left out
        // here, since a move names its View by its place among these.
        watched.retain(|it| !it.values.is_empty());
        Ok(watched)
    }

    /// What Views returned at the end of some blocks.
    pub(crate) fn values_in(
        &mut self,
        views: Vec<NamedView>,
        points: &[Pinned],
    ) -> Result<Vec<Watched>, QueryError> {
        let mut questions = Questions::default();
        for view in &views {
            self.with_rule(&view.call.spec, |rule, place| {
                self.ask_rule(&mut questions, rule, place);
            });
        }
        let calls = views.iter().map(|it| {
            let spec = &it.call.spec;
            ContractCall::new(spec.target, spec.call.clone())
        });
        let calls: Vec<ContractCall> = calls.collect();
        let rpc = &self.rpc;
        let at = self.at;
        let (said, known) = thread::scope(|scope| {
            let known = (!questions.calls.is_empty()).then(|| {
                let query = StateQuery {
                    calls: questions.calls.clone(),
                    ..StateQuery::default()
                };
                scope.spawn(move || rpc.read(at, &query))
            });
            let said = in_parallel(points, |at| rpc.call_batch(&calls, *at));
            (said, known.map(|it| it.join()))
        });
        let mut named = Vec::new();
        match known {
            Some(Ok(answer)) => {
                questions.hear(answer?.calls);
                self.hear_tokens(&questions);
                for view in &views {
                    self.with_rule(&view.call.spec, |rule, place| {
                        named.extend(rule.named(place, &|call| questions.returned(call)));
                    });
                }
            }
            Some(Err(panic)) => std::panic::resume_unwind(panic),
            None => {}
        }
        // Each value is one of the end of its block.
        let mut tokens: BTreeSet<Address> = named.iter().map(|(_, token)| *token).collect();
        for view in &views {
            self.with_rule(&view.call.spec, |rule, place| {
                tokens.extend(rule.tokens(place));
            });
        }
        let moments: BTreeSet<Moment> = points.iter().copied().map(Moment::after).collect();
        let needed: Needed = tokens.iter().map(|it| (*it, moments.clone())).collect();
        self.learn_named(named, &needed)?;
        self.hold_units(&needed);
        let mut watched = Vec::new();
        for (which, view) in views.into_iter().enumerate() {
            let mut values = BTreeMap::new();
            let mut unsaid = BTreeSet::new();
            for (point, said) in points.iter().zip(&said) {
                match &said[which] {
                    Ok(Called::Returned(bytes)) => {
                        let outcome = Outcome::Returned(bytes.clone());
                        if let Some(outputs) = view.call.outputs(&outcome) {
                            let mut outputs = decode::shown(outputs);
                            self.dress(&view.call.spec, &mut outputs, &questions);
                            values.insert(point.number, outputs);
                        }
                    }
                    Ok(Called::Reverted(_)) => {}
                    Err(failure) => {
                        unsaid.insert(point.number);
                        self.note(&format!(
                            "the Views are not followed all the way: {failure}"
                        ));
                    }
                }
            }
            watched.push(Watched {
                view,
                values,
                unsaid,
            });
        }
        Ok(watched)
    }
}

/// The transactions to and from the accounts of which it is not known whether
/// they succeeded.
#[derive(Default)]
struct Unsaid {
    /// What the node said instead of a receipt.
    failures: Vec<RpcFailure>,
    /// Those with a receipt that is not of their place in their block.
    elsewhere: usize,
    /// Those with a receipt that does not say it.
    silent: usize,
    /// Those that were not asked about.
    beyond: usize,
}

impl Unsaid {
    /// What the answer goes without, and why.
    fn note(&self) -> Option<String> {
        let count = self.failures.len() + self.elsewhere + self.silent + self.beyond;
        let of = |count: usize, why: &str| (count > 0).then(|| format!("{count} {why}"));
        let why = [
            self.failures.first().map(RpcFailure::to_string),
            of(self.elsewhere, "with a receipt of another block"),
            of(self.silent, "with a receipt that does not say it"),
            of(
                self.beyond,
                &format!("older than the newest {MOST_ASKED}, which are asked about"),
            ),
        ];
        let why: Vec<String> = why.into_iter().flatten().collect();
        (count > 0).then(|| {
            format!(
                "whether a call succeeded is not known for {count} of them, and ETH that they sent is not counted: {}",
                why.join(", ")
            )
        })
    }
}

/// Whether the transactions to and from the accounts succeeded, the newest
/// ones. One that emitted something did, and is not asked.
fn succeeded(
    rpc: &Rpc,
    targets: &[Address],
    about: &[(&Block, Vec<&Transaction>)],
    heard: &BTreeMap<u64, Vec<Heard>>,
) -> (BTreeMap<B256, bool>, Unsaid) {
    let logs = heard.values().flatten();
    let loud: BTreeSet<B256> = logs.map(|it| it.log.transaction_hash).collect();
    let is_direct = |it: &&&Transaction| {
        targets.contains(&it.from) || it.to.is_some_and(|to| targets.contains(&to))
    };
    let mut quiet: Vec<(&Block, B256)> = Vec::new();
    for (block, its) in about.iter().rev() {
        let its = its.iter().rev().filter(is_direct).map(|it| it.hash);
        quiet.extend(its.filter(|it| !loud.contains(it)).map(|it| (*block, it)));
    }
    let asked = quiet.len().min(MOST_ASKED);
    let mut unsaid = Unsaid {
        beyond: quiet.len() - asked,
        ..Unsaid::default()
    };
    quiet.truncate(asked);
    let hashes: Vec<B256> = quiet.iter().map(|it| it.1).collect();
    let mut came: BTreeMap<B256, bool> = BTreeMap::new();
    for ((block, hash), receipt) in quiet.iter().zip(rpc.receipts(&hashes)) {
        match receipt.map(|it| (block.has(&it), it.succeeded())) {
            Err(failure) => unsaid.failures.push(failure),
            Ok((false, _)) => unsaid.elsewhere += 1,
            Ok((true, None)) => unsaid.silent += 1,
            Ok((true, Some(succeeded))) => _ = came.insert(*hash, succeeded),
        }
    }
    came.extend(loud.into_iter().map(|it| (it, true)));
    (came, unsaid)
}

/// What a ledger has of some accounts.
fn of(ledger: &Ledger, accounts: &[Address]) -> Vec<(Address, Vec<crate::events::Left>)> {
    let left = accounts.iter().map(|it| (*it, ledger.left(*it)));
    left.filter(|(_, left)| !left.is_empty()).collect()
}

/// What is around the blocks of a look.
struct Ends {
    first: u64,
    parent: B256,
    last: Pinned,
    seconds: Option<u64>,
    has_change_lists: bool,
}

/// What a look found.
struct Around {
    parent: B256,
    last: Pinned,
    seconds: Option<u64>,
    has_change_lists: bool,
    tailed: Tailed,
    followed: Vec<Followed>,
}

impl Ends {
    fn with(self, tailed: Tailed, followed: Vec<Followed>) -> Around {
        Around {
            parent: self.parent,
            last: self.last,
            seconds: self.seconds,
            has_change_lists: self.has_change_lists,
            tailed,
            followed,
        }
    }
}
