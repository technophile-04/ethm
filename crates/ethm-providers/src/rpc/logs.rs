//! Logs over a range of blocks, in parts that a node accepts.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, U64};
use serde_json::{Value, json};

use super::{Answer, Rpc, held, state::block_head};
use crate::{
    answers::{BlockRange, BlockRef, Log, Receipt},
    chain_rpc::RpcCall,
    endpoint::is_over_in,
    failure::{Failure, RpcFailure, most_blocks, wants_a_contract},
    ordered::OrderedLogs,
};

const METHOD: &str = "eth_getLogs";

/// The most parts to ask for in one round trip.
const TOGETHER: usize = 96;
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
}

/// How many blocks the last question took at once: one number for questions
/// that name a contract and one for those that do not, since nodes have
/// another limit for each. Zero is no limit.
///
/// It is where to start and no more. A node also counts the logs it finds, and
/// another contract can have fewer.
#[derive(Default)]
pub(super) struct Widths([AtomicU64; 2]);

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
        let known = &self.widths.0[usize::from(filter.addresses.is_empty())];
        let mut width = match known.load(Ordering::Relaxed) {
            0 => u64::MAX,
            width if range.parts_of(width) > PARTS => u64::MAX,
            width => width,
        };
        let mut found: BTreeMap<u64, Vec<Log>> = BTreeMap::new();
        // What is still to ask, the oldest first and none next to another. The
        // last one is asked first, so all above it is there.
        let mut open = vec![range];
        while let Some(newest_open) = open.last().map(|it| it.to) {
            // What is above the newest part that is open is there to the end.
            let after = found.range(newest_open.saturating_add(1)..);
            let has = after.clone().map(|(_, logs)| logs.len()).sum::<usize>();
            if after.clone().next().is_some()
                && (enough.is_late()
                    || enough.logs.is_some_and(|most| has > most)
                    || enough.parts.is_some_and(|most| found.len() >= most))
            {
                // That it takes more at once was not seen.
                if width != u64::MAX {
                    known.store(width, Ordering::Relaxed);
                }
                let from = newest_open + 1;
                let logs = found.split_off(&from).into_values().flatten().collect();
                return Ok(NewestLogs { logs, from });
            }
            let parts = open
                .iter()
                .fold(0_u64, |parts, it| parts.saturating_add(it.parts_of(width)));
            if parts > PARTS {
                return Err(self.too_wide());
            }
            open = open.iter().flat_map(|it| it.parts(width)).collect();
            let left = enough.parts.map(|most| most.saturating_sub(found.len()));
            let together = left.map_or(TOGETHER, |left| left.clamp(1, TOGETHER));
            let asked = open.split_off(open.len().saturating_sub(together));
            // The newest part goes first, and beside it the head of its last
            // block where that is the newest one: a node that does not have it
            // yet gives the logs of those before it, and says nothing.
            let head = asked.last().and_then(|part| self.head_of(part.to));
            let calls = asked.iter().rev().map(|part| RpcCall {
                method: METHOD,
                params: json!([filter.request(*part)]),
            });
            let has_head = head.is_some();
            let mut said = self
                .send(head.into_iter().chain(calls).collect())
                .into_iter();
            if has_head {
                let head = said.next().expect("each call has an answer");
                let head = head.map_err(|error| self.failed(METHOD, &error))?;
                self.heard_head("eth_getBlockByNumber", BlockRef::Latest, &head)?;
            }
            let mut refused = Vec::new();
            for (part, said) in asked.into_iter().rev().zip(said) {
                let error = match said {
                    Ok(said) => {
                        let logs = self.read_as(METHOD, &said, "those logs")?;
                        found.insert(part.from, self.logs_of_part(logs, part)?);
                        continue;
                    }
                    Err(error) => error,
                };
                let failed = self.failed(METHOD, &error);
                if failed.failure != Failure::RangeTooWide || part.blocks() < 2 {
                    return Err(failed);
                }
                // A node that wants the name of a contract takes one block at
                // most, so there is nothing to try in between.
                // One that says how many it takes is believed: some of them
                // stall over a range that is only a little too wide.
                let said = most_blocks(&error).filter(|it| (1..part.blocks()).contains(it));
                let fewer = match wants_a_contract(&error) {
                    true => 1,
                    false => said.unwrap_or(part.blocks().div_ceil(2)),
                };
                width = width.min(fewer);
                refused.push(part);
            }
            // They were asked for from the newest down.
            open.extend(refused.into_iter().rev());
        }
        // No limit was seen when the whole range was taken at once.
        let took = if width == u64::MAX { 0 } else { width };
        known.store(took, Ordering::Relaxed);
        Ok(NewestLogs {
            logs: found.into_values().flatten().collect(),
            from: range.from,
        })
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
        for (number, said) in (range.from..).zip(self.send(calls.collect())) {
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

impl Enough {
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
