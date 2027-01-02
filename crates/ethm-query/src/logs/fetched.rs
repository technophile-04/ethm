//! Where the logs of a range come from: a node that finds them, or the receipts
//! of every block, each held against its header.

use std::{
    cmp::Ordering,
    collections::BTreeMap,
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Bloom, BloomInput, U64};
use ethm_providers::{
    BlockRange, BlockRef, Enough, Head, Log, LogFilter, OrderedLogs, Rpc, RpcFailure, in_parallel,
};
use ethm_state::{Emitted, Header, State, StateError};

use super::MOST_EVENTS;
use crate::engine::QueryError;

/// What is left of a deadline for names once the logs are there.
const FOR_NAMES: Duration = Duration::from_millis(2_500);

/// The logs of a range that any of some filters finds, each once and in order.
pub(super) struct Fetched {
    pub(super) logs: Vec<Log>,
    /// The first block that all of them are there of.
    pub(super) from: u64,
    /// How many of that block are left out, when it alone has too many.
    pub(super) left_out: usize,
    /// What the node said when it was asked for the blocks before that one.
    /// None when nobody asked for them.
    pub(super) stopped: Option<RpcFailure>,
    /// How long the range is.
    pub(super) seconds: Option<u64>,
    /// Whether trusted headers vouch for all of them, and for there being no
    /// other.
    pub(super) is_proven: bool,
}

/// What a node says, by the logs that it finds. `last` is the last block of the
/// range.
pub(super) fn told(
    rpc: &Rpc,
    filters: &[LogFilter],
    range: BlockRange,
    last: Head,
    until: Option<Instant>,
) -> Result<Fetched, QueryError> {
    // Names are worth less than the logs, so with little time left the logs
    // have all of it.
    let for_names = until.and_then(|it| it.checked_sub(FOR_NAMES));
    let enough = Enough {
        logs: Some(MOST_EVENTS),
        until: for_names.filter(|it| *it > Instant::now()).or(until),
        ..Enough::default()
    };
    let (answers, first) = thread::scope(|scope| {
        let first = scope.spawn(|| match range.from == last.number {
            true => Ok(last),
            false => rpc.head(BlockRef::Number(range.from)),
        });
        let answers = in_parallel(filters, |it| rpc.newest_logs(it, range, enough));
        (answers, first.join())
    });
    // Without it the logs are still there.
    let first = first.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    let first = first.ok();
    let mut from = range.from;
    let mut stopped = None;
    let mut all = OrderedLogs::default();
    for answer in answers {
        let newest = answer?;
        // The filter that got the least far says where the answer starts. Of two
        // that got as far, one that was stopped says why.
        stopped = match newest.from.cmp(&from) {
            Ordering::Greater => newest.stopped,
            Ordering::Equal => stopped.or(newest.stopped),
            Ordering::Less => stopped,
        };
        from = from.max(newest.from);
        // Each filter was asked on its own, and a block can be replaced between.
        let added = all.add(newest.logs);
        added.map_err(|_| QueryError::replaced(rpc))?;
    }
    let said = from;
    let (logs, from, left_out) = cut(all.into_places(), from, MOST_EVENTS);
    // The logs are asked for by the number of their block, and another
    // block can have that number by now.
    let is_other =
        |it: &Log| it.block_number.to::<u64>() == last.number && it.block_hash != last.hash;
    if logs.iter().any(is_other) {
        return Err(QueryError::replaced(rpc));
    }
    let seconds = first.and_then(|first| last.timestamp.checked_sub(first.timestamp));
    Ok(Fetched {
        logs,
        from,
        left_out,
        seconds: seconds.filter(|_| from == range.from),
        // There are more than an answer has, whoever would have said them.
        stopped: stopped.filter(|_| from == said),
        is_proven: false,
    })
}

/// What the blocks of these headers committed to, the oldest first. Nothing is
/// left out by the word of a node: a header says which contracts and topics its
/// block can have, and the receipts of each block that can have some are
/// checked as a whole.
pub(super) fn proven(
    state: &State,
    filters: &[LogFilter],
    headers: &[Header],
) -> Result<Fetched, StateError> {
    let ends = headers.first().zip(headers.last());
    let seconds = ends.and_then(|(first, last)| last.timestamp().checked_sub(first.timestamp()));
    let mut is_proven = true;
    // The newest first: a trusted header vouches for its parent.
    for header in headers.iter().rev() {
        is_proven &= state.is_trusted(header)?;
    }
    let first = ends.map_or(0, |(first, _)| first.number());
    let mut headers = headers.to_vec();
    headers.retain(|it| {
        let bloom = &it.fields().logs_bloom;
        filters.iter().any(|filter| may_have(bloom, filter))
    });
    let mut all = BTreeMap::new();
    for block in state.emitted(&headers)? {
        let logs = logs_of(&block).filter(|log| filters.iter().any(|it| it.takes(log)));
        all.extend(logs.map(|it| ((it.block_number.to(), it.log_index.to()), it)));
    }
    let (logs, from, left_out) = cut(all, first, MOST_EVENTS);
    Ok(Fetched {
        logs,
        from,
        left_out,
        stopped: None,
        seconds: seconds.filter(|_| from == first),
        is_proven,
    })
}

/// The logs of a block that was checked, in their order.
pub(crate) fn logs_of(block: &Emitted) -> impl Iterator<Item = Log> {
    let (number, hash) = (block.header.number(), block.header.hash());
    let each = block.each().enumerate();
    let logs = each.flat_map(|(at, (transaction, receipt))| {
        receipt.logs.iter().map(move |log| (at, transaction, log))
    });
    logs.enumerate()
        .map(move |(index, (at, transaction, log))| Log {
            address: log.address,
            topics: log.topics.clone(),
            data: log.data.clone(),
            block_number: U64::from(number),
            block_hash: hash,
            transaction_hash: transaction,
            transaction_index: U64::from(at),
            log_index: U64::from(index),
            removed: false,
        })
}

/// Whether a block with this bloom can have a log that the filter takes. A
/// bloom is wrong only by saying yes.
fn may_have(bloom: &Bloom, filter: &LogFilter) -> bool {
    let has = |bytes: &[u8]| bloom.contains_input(BloomInput::Raw(bytes));
    let addresses = &filter.addresses;
    let of_one = addresses.is_empty() || addresses.iter().any(|it| has(it.as_slice()));
    let topics = &filter.topics;
    let mut each = topics.iter().filter(|any| !any.is_empty());
    of_one && each.all(|any| any.iter().any(|it| has(it.as_slice())))
}

/// Leaves out the oldest blocks when there are more than `most` logs, and says
/// which block is the first then. The newest block that has any is never left
/// out: when it alone has too many, its first ones are, and how many comes
/// last.
fn cut(mut all: BTreeMap<(u64, u64), Log>, first: u64, most: usize) -> (Vec<Log>, u64, usize) {
    let mut from = first;
    let newest = all.last_key_value().map_or(first, |((block, _), _)| *block);
    // One that a node found and is before the first block all are there of.
    all = all.split_off(&(from, 0));
    while all.len() > most
        && let Some((&(block, _), _)) = all.first_key_value()
        && block < newest
    {
        from = block + 1;
        all = all.split_off(&(from, 0));
    }
    let left_out = all.len().saturating_sub(most);
    if left_out > 0 {
        from = newest;
    }
    (all.into_values().skip(left_out).collect(), from, left_out)
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{Address, B256, Bytes};

    use super::*;

    /// So many logs of each block, from block 1 on.
    fn logs(of_each: &[u64]) -> BTreeMap<(u64, u64), Log> {
        let one = |block: u64, index: u64| {
            let log = Log {
                address: Address::ZERO,
                topics: Vec::new(),
                data: Bytes::new(),
                block_number: U64::from(block),
                block_hash: B256::ZERO,
                transaction_hash: B256::ZERO,
                transaction_index: U64::ZERO,
                log_index: U64::from(index),
                removed: false,
            };
            ((block, index), log)
        };
        let blocks = (1..).zip(of_each);
        let all = blocks.flat_map(|(block, count)| (0..*count).map(move |it| one(block, it)));
        all.collect()
    }

    /// How many are left, of which block on, and how many are left out of it.
    fn left(of_each: &[u64], most: usize) -> (usize, u64, usize) {
        let (logs, from, left_out) = cut(logs(of_each), 1, most);
        assert!(logs.iter().all(|it| it.block_number.to::<u64>() >= from));
        (logs.len(), from, left_out)
    }

    #[test]
    fn whole_blocks_are_left_out_and_never_the_newest_that_has_some() {
        assert_eq!(left(&[2, 2, 2], 6), (6, 1, 0));
        assert_eq!(left(&[2, 2, 2], 5), (4, 2, 0));
        assert_eq!(left(&[9, 0, 2], 5), (2, 2, 0));
        // One that has too many by itself is cut, and the range still has it.
        assert_eq!(left(&[9], 5), (5, 1, 4));
        assert_eq!(left(&[2, 9], 5), (5, 2, 4));
        assert_eq!(left(&[2, 9, 0], 5), (5, 2, 4));
    }
}
