//! Logs over a range of blocks, in parts that a node accepts.

use std::{
    collections::BTreeMap,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, U64};
use serde_json::{Value, json};

use super::{Answer, By, Rpc, Said, held, state::block_head};
use crate::{
    answers::{BlockRange, BlockRef, Log, Receipt},
    chain_rpc::{RpcCall, RpcError},
    endpoint::{OUT_OF_TIME, is_over_in},
    failure::{Failure, RpcFailure, most_blocks, wants_a_contract},
    ordered::OrderedLogs,
};

const METHOD: &str = "eth_getLogs";

/// The most parts to ask for in one round trip.
const TOGETHER: usize = 96;
/// The same for a node that was asked too often, or that takes one block at a
/// time. It fits in one request. `publicnode` takes two of those in a second for
/// as long as anybody asks, and soon none when four go out together.
const AT_ONCE: usize = 24;
/// How often the same parts are asked for again when a node was asked too often,
/// and how much longer to wait each time.
const PATIENCE: u32 = 3;
const PAUSE: Duration = Duration::from_millis(500);
/// A range of so many blocks is not refused for its width. Some nodes say that
/// one is too old when it is only too wide, and take a narrow one.
const NARROW: u64 = 5_000;
/// The most parts of one question. A range that needs more is refused.
const PARTS: u64 = 2_000;
/// The most blocks to take whole when a node gives no logs without the name of
/// a contract. A block of mainnet has megabytes of receipts.
const WHOLE: u64 = 50;

/// Which logs to look for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogFilter {
    /// Emitted by one of these contracts, or by any when there is none.
    pub addresses: Vec<Address>,
    /// For each place, one of these topics, or any when there is none.
    pub topics: Vec<Vec<B256>>,
}

/// How much of a range is wanted when it may hold more than anybody reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Enough {
    /// The most logs. Older blocks are left out until there are no more.
    pub logs: Option<usize>,
    /// No round trip starts after this. What came by then is the answer, and
    /// when nothing did there is none.
    pub until: Option<Instant>,
    /// The most parts to ask for. Older blocks are left out after them. A node
    /// that takes one block at a time counts each, and soon takes no more.
    pub parts: Option<usize>,
}

/// The logs at the end of a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewestLogs {
    /// The logs, in order.
    pub logs: Vec<Log>,
    /// The first block that they are all of. It is a later one than the first
    /// of the range when the older ones were left out.
    pub from: u64,
    /// Why the older ones were left out, when the node did not give them or
    /// there was no time for them. None when these were enough, or all.
    pub stopped: Option<RpcFailure>,
}

/// How many blocks the last question took at once: one number for questions
/// that name a contract and one for those that do not, since nodes have
/// another limit for each. Zero is no limit.
///
/// It is where to start and no more. A node also counts the logs it finds, and
/// another contract can have fewer.
#[derive(Default)]
pub(super) struct Widths {
    each: [AtomicU64; 2],
    /// Whether the node has to be asked one request at a time.
    is_slow: AtomicBool,
    /// Whose turn it is then. Two filters are asked for at once.
    turn: Mutex<()>,
}

impl Rpc {
    /// The logs of a range of blocks, in order. A range that the node refuses
    /// is cut to the width that the node names, or else halved until it is not
    /// refused, and the width it took is where the next question starts.
    ///
    /// Some nodes give no logs at all unless they are told of which contract.
    /// Then a few blocks are read whole, and the logs are looked for in their
    /// receipts.
    pub fn logs(&self, filter: &LogFilter, range: BlockRange) -> Answer<Vec<Log>> {
        self.newest_logs(filter, range, Enough::default())
            .map(|newest| newest.logs)
    }

    /// The same, from the newest block down, for as long as there is not
    /// enough. A block is there with all its logs or with none.
    pub fn newest_logs(
        &self,
        filter: &LogFilter,
        range: BlockRange,
        enough: Enough,
    ) -> Answer<NewestLogs> {
        let within = self.until(enough.until);
        let newest = match within.logs_in_parts(filter, range, enough) {
            Err(refused) if filter.addresses.is_empty() && refused.needs_whole_blocks() => {
                if range.blocks() > WHOLE {
                    return Err(refused);
                }
                within
                    .logs_of_whole_blocks(filter, range)
                    .map(|logs| NewestLogs {
                        logs,
                        from: range.from,
                        stopped: None,
                    })
            }
            answer => answer,
        };
        newest.map(|newest| newest.cut(enough.logs))
    }

    fn logs_in_parts(
        &self,
        filter: &LogFilter,
        range: BlockRange,
        enough: Enough,
    ) -> Answer<NewestLogs> {
        let known = &self.widths.each[usize::from(filter.addresses.is_empty())];
        let mut width = match known.load(Ordering::Relaxed) {
            0 => u64::MAX,
            width if range.parts_of(width) > PARTS && !enough.takes_less() => u64::MAX,
            width => width,
        };
        let mut found: BTreeMap<u64, Vec<Log>> = BTreeMap::new();
        // What is still to ask, the oldest first and none next to another. The
        // last one is asked first, so all above it is there.
        let mut open = vec![range];
        let mut refusals = 0;
        // Why no more is asked for, when that is not for its being enough.
        let mut stopped: Option<RpcFailure> = None;
        while let Some(newest_open) = open.last().map(|it| it.to) {
            // What is above the newest part that is open is there to the end.
            let after = found.range(newest_open.saturating_add(1)..);
            let has = after.clone().map(|(_, logs)| logs.len()).sum::<usize>();
            let has_some = after.clone().next().is_some();
            let has_enough = enough.logs.is_some_and(|most| has > most)
                || enough.parts.is_some_and(|most| found.len() >= most);
            if stopped.is_none() && !has_enough && enough.is_late() {
                let late = RpcError::Silent(OUT_OF_TIME.into());
                stopped = Some(self.failed(METHOD, &late));
            }
            if has_some && (stopped.is_some() || has_enough) {
                // That it takes more at once was not seen.
                if width != u64::MAX {
                    known.store(width, Ordering::Relaxed);
                }
                let from = newest_open + 1;
                let logs = found.split_off(&from).into_values().flatten().collect();
                return Ok(NewestLogs {
                    logs,
                    from,
                    stopped,
                });
            }
            if let Some(stopped) = stopped {
                return Err(stopped);
            }
            let parts = open
                .iter()
                .fold(0_u64, |parts, it| parts.saturating_add(it.parts_of(width)));
            if parts > PARTS && !enough.takes_less() {
                return Err(self.too_wide());
            }
            // A node that was asked too often, or that takes a block at a time,
            // is sent one request at a time from here on, whoever asks.
            let is_slow = self.widths.is_slow.load(Ordering::Relaxed);
            let left = enough.parts.map(|most| most.saturating_sub(found.len()));
            let most = if is_slow { AT_ONCE } else { TOGETHER };
            let together = left.map_or(most, |left| left.clamp(1, most));
            let asked = newest_parts(&mut open, width, together);
            // The newest part goes first, and beside it the head of its last
            // block where that is the newest one: a node that does not have it
            // yet gives the logs of those before it, and says nothing.
            let head = asked.first().and_then(|part| self.head_of(part.to));
            let calls = asked.iter().map(|part| RpcCall {
                method: METHOD,
                params: json!([filter.request(*part)]),
            });
            let has_head = head.is_some();
            let turn = is_slow.then(|| held(&self.widths.turn));
            let calls: Vec<RpcCall> = head.into_iter().chain(calls).collect();
            let said = self.send(&calls);
            drop(turn);
            let mut said = said.into_iter();
            if has_head {
                let head = said.next().expect("each call has an answer");
                let head = head.map_err(|error| self.failed(METHOD, &error))?;
                self.heard_head("eth_getBlockByNumber", BlockRef::Latest, &head)?;
            }
            let mut refused = Vec::new();
            let mut is_too_often = false;
            let said = self.or_old(filter, &asked, said);
            for (part, (said, by)) in asked.iter().copied().zip(said) {
                // What is wrong with an answer is said of who gave it.
                let who = self.who(by);
                let error = match said {
                    Ok(said) => {
                        let logs = who.read_as(METHOD, &said, "those logs")?;
                        found.insert(part.from, who.logs_of_part(logs, part)?);
                        continue;
                    }
                    Err(error) => error,
                };
                refused.push(part);
                let failed = who.failed(METHOD, &error);
                let is_too_wide = match failed.failure {
                    Failure::RangeTooWide => part.blocks() > 1,
                    // Some say that of a range that is only too wide.
                    Failure::TooOld => part.blocks() > NARROW,
                    _ => false,
                };
                if !is_too_wide {
                    is_too_often |= failed.failure == Failure::RateLimited;
                    // Nothing that was had is lost for what the node keeps no
                    // more, or does not say now.
                    let is_the_end = !is_too_often || refusals >= PATIENCE;
                    if is_the_end && !(enough.takes_less() && is_for_now(&failed)) {
                        return Err(failed);
                    }
                    if is_the_end {
                        stopped = Some(failed);
                    }
                    continue;
                }
                // A node that wants the name of a contract takes one block at
                // most, so there is nothing to try in between.
                // One that says how many it takes is believed: some of them
                // stall over a range that is only a little too wide.
                let said = most_blocks(&error).filter(|it| (1..part.blocks()).contains(it));
                let fewer = match wants_a_contract(&error) {
                    true => {
                        self.widths.is_slow.store(true, Ordering::Relaxed);
                        1
                    }
                    false => said.unwrap_or(part.blocks().div_ceil(2)),
                };
                width = width.min(fewer);
            }
            // They were asked for from the newest down.
            open.extend(refused.into_iter().rev());
            if !is_too_often {
                refusals = 0;
            } else if stopped.is_none() {
                refusals += 1;
                self.widths.is_slow.store(true, Ordering::Relaxed);
                let pause = PAUSE * refusals;
                if !is_over_in(pause, self.last_start) {
                    thread::sleep(pause);
                }
            }
        }
        // No limit was seen when the whole range was taken at once.
        let took = if width == u64::MAX { 0 } else { width };
        known.store(took, Ordering::Relaxed);
        Ok(NewestLogs {
            logs: found.into_values().flatten().collect(),
            from: range.from,
            stopped: None,
        })
    }

    /// The same answers, with those of an archive for a part that is too old for
    /// the node, each with who gave it. One that is only too wide is for the node
    /// to answer in parts.
    fn or_old(
        &self,
        filter: &LogFilter,
        asked: &[BlockRange],
        said: impl Iterator<Item = Said>,
    ) -> Vec<(Said, By)> {
        let mut said: Vec<(Said, By)> = said.map(|it| (it, By::Node)).collect();
        if !self.has_archives() {
            return said;
        }
        let is_gone = |(part, (said, _)): (&BlockRange, &(Said, By))| {
            let error = said.as_ref().err();
            let failure = error.map(|it| Failure::of(METHOD, it));
            failure == Some(Failure::TooOld) && part.blocks() <= NARROW
        };
        let gone = asked.iter().zip(&said).enumerate();
        let gone: Vec<usize> = gone
            .filter_map(|(at, it)| is_gone(it).then_some(at))
            .collect();
        let calls = gone.iter().map(|at| RpcCall {
            method: METHOD,
            params: json!([filter.request(asked[*at])]),
        });
        let calls: Vec<RpcCall> = calls.collect();
        for (at, came) in gone.into_iter().zip(self.ask_archives(&calls, |_, _| true)) {
            if let Some(came) = came {
                said[at] = came;
            }
        }
        said
    }

    /// The logs of a part in their order, each once.
    fn logs_of_part(&self, logs: Vec<Log>, part: BlockRange) -> Answer<Vec<Log>> {
        let is_its = |log: &Log| (part.from..=part.to).contains(&log.block_number.to());
        if !logs.iter().all(is_its) {
            return Err(self.odd(METHOD, "one is of a block that was not asked for"));
        }
        Ok(self.one_chain(METHOD, [logs])?.into_logs())
    }

    /// The logs of several answers together, when they are of one chain.
    pub(crate) fn one_chain(
        &self,
        method: &'static str,
        answers: impl IntoIterator<Item = Vec<Log>>,
    ) -> Answer<OrderedLogs> {
        let mut all = OrderedLogs::default();
        for logs in answers {
            let added = all.add(logs);
            added.map_err(|why| self.odd(method, &why.to_string()))?;
        }
        Ok(all)
    }

    /// The question for the head of a block, when it is the newest one that the
    /// node told of.
    fn head_of(&self, number: u64) -> Option<RpcCall> {
        let head = (*held(&self.head))?;
        (head.number == number).then(|| block_head(BlockRef::Number(number)))
    }

    fn logs_of_whole_blocks(&self, filter: &LogFilter, range: BlockRange) -> Answer<Vec<Log>> {
        const RECEIPTS: &str = "eth_getBlockReceipts";
        let calls = (range.from..=range.to).map(|number| RpcCall {
            method: RECEIPTS,
            params: json!([U64::from(number)]),
        });
        let mut found: Vec<Vec<Log>> = Vec::new();
        let calls: Vec<RpcCall> = calls.collect();
        for (number, said) in (range.from..).zip(self.send(&calls)) {
            let said = said.map_err(|error| self.failed(RECEIPTS, &error))?;
            let receipts: Vec<Receipt> = self.read_as(RECEIPTS, &said, "that block's receipts")?;
            let is_its = |it: &Receipt| {
                it.block_number.to::<u64>() == number
                    && it.block_hash == receipts[0].block_hash
                    && it.has_its_own_logs()
            };
            if !receipts.iter().all(is_its) {
                return Err(self.odd(RECEIPTS, "they are not those of that block"));
            }
            // Two that differ in one place are no answer, whether the filter
            // takes both or not.
            let logs = receipts.into_iter().flat_map(|it| it.logs).collect();
            let mut logs = self.one_chain(RECEIPTS, [logs])?.into_logs();
            logs.retain(|log| filter.takes(log));
            found.push(logs);
        }
        Ok(found.concat())
    }

    fn too_wide(&self) -> RpcFailure {
        RpcFailure {
            node: self.node(),
            method: METHOD,
            failure: Failure::RangeTooWide,
        }
    }
}

/// Takes the newest `most` parts of at most `width` blocks out of ranges that are
/// in order, the newest first. Each range is cut from its start, so the parts are
/// the same whether all of it is asked for at once or not.
fn newest_parts(open: &mut Vec<BlockRange>, width: u64, most: usize) -> Vec<BlockRange> {
    let mut parts = Vec::new();
    while parts.len() < most
        && let Some(range) = open.pop()
    {
        let last = range.parts_of(width).saturating_sub(1);
        let from = range.from + last * width.max(1);
        parts.push(BlockRange { from, ..range });
        if from > range.from {
            open.push(BlockRange {
                to: from - 1,
                ..range
            });
        }
    }
    parts
}

/// Whether a part is missing and nothing is wrong with the others.
fn is_for_now(failed: &RpcFailure) -> bool {
    matches!(
        failed.failure,
        Failure::TooOld | Failure::RateLimited | Failure::Unreachable(_)
    )
}

impl Enough {
    /// Whether a part of the range is an answer too.
    fn takes_less(&self) -> bool {
        self.logs.is_some() || self.until.is_some() || self.parts.is_some()
    }

    fn is_late(&self) -> bool {
        is_over_in(Duration::ZERO, self.until)
    }
}

impl NewestLogs {
    /// Leaves out the oldest blocks until there are at most `most` logs. The
    /// newest block that has any stays.
    fn cut(mut self, most: Option<usize>) -> Self {
        let Some(over) = most.and_then(|most| self.logs.len().checked_sub(most)) else {
            return self;
        };
        if over == 0 {
            return self;
        }
        let last_out = self.logs[over - 1].block_number;
        let newest = self.logs.last().map(|it| it.block_number);
        let is_out = |log: &Log| log.block_number <= last_out && Some(log.block_number) != newest;
        let out = self.logs.iter().take_while(|it| is_out(it)).count();
        if let Some(log) = out.checked_sub(1).and_then(|at| self.logs.get(at)) {
            self.from = log.block_number.to::<u64>() + 1;
            // These were given. That there are enough is why they are left out,
            // whatever became of those before them.
            self.stopped = None;
        }
        self.logs.drain(..out);
        self
    }
}

impl RpcFailure {
    /// Whether the node may still have the blocks whole. One that was not
    /// reached, or that keeps nothing so old, does not.
    fn needs_whole_blocks(&self) -> bool {
        matches!(
            self.failure,
            Failure::RangeTooWide | Failure::Unsupported | Failure::Refused(_)
        )
    }
}

impl LogFilter {
    /// Whether a log is one of those it looks for.
    pub fn takes(&self, log: &Log) -> bool {
        let is_one = |(at, any): (usize, &Vec<B256>)| match log.topics.get(at) {
            Some(topic) => any.is_empty() || any.contains(topic),
            None => false,
        };
        (self.addresses.is_empty() || self.addresses.contains(&log.address))
            && self.topics.iter().enumerate().all(is_one)
    }

    fn request(&self, range: BlockRange) -> Value {
        let mut request = json!({
            "fromBlock": U64::from(range.from),
            "toBlock": U64::from(range.to),
        });
        if !self.addresses.is_empty() {
            request["address"] = json!(self.addresses);
        }
        if !self.topics.is_empty() {
            let any_of = |topics: &Vec<B256>| match topics.is_empty() {
                true => Value::Null,
                false => json!(topics),
            };
            request["topics"] = self.topics.iter().map(any_of).collect();
        }
        request
    }
}
