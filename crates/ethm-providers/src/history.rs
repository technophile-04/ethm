//! What an account did: the seam to those who keep an index of it, and what a
//! node alone can tell.

use std::{
    collections::{BTreeMap, BTreeSet},
    thread,
    time::Instant,
};

use alloy_primitives::{Address, B256, b256};

use crate::{
    Enough, LogFilter, ProviderError, Rpc, RpcFailure,
    answers::{BlockRange, Log, Mined},
    archive::AT_ONCE,
    cache::{FoundAt, Past},
    failure::Failure,
};

/// What an account did lately.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    /// The blocks in which everything was looked at, which can be fewer than
    /// were asked for.
    pub range: BlockRange,
    /// Transactions the account sent, the newest first. They can be older than
    /// the range.
    pub sent: Vec<Mined>,
    /// Transactions of others in the range that moved a token to the account
    /// or from it, the newest first.
    pub received: Vec<Mined>,
    /// Whether there were more in the range than were asked for.
    pub more: bool,
    /// Why older transactions of the account are not here. None when there are
    /// none, or as many as were asked for.
    pub older: Option<ProviderError>,
    /// Every token that moved to the account or from it in the range. How much
    /// of each it holds is always asked of the node.
    pub tokens: Vec<Address>,
}

/// An account's past, which a node cannot give cheaply. Nobody has to have
/// one.
pub trait HistoryProvider: Send + Sync {
    /// Who that is.
    fn name(&self) -> &str;

    /// What an account did: at most `most` transactions of its own, and as many
    /// of others in these blocks.
    fn activity(
        &self,
        chain_id: u64,
        account: Address,
        range: BlockRange,
        most: usize,
    ) -> Result<Activity, ProviderError>;

    /// Tokens the account may hold, by an index of all blocks. How much of each
    /// is always asked of the node. One without such an index knows of none.
    fn holdings(&self, chain_id: u64, account: Address) -> Result<Vec<Address>, ProviderError> {
        let _ = (chain_id, account);
        Ok(Vec::new())
    }
}

/// `Transfer(address,address,uint256)`.
const TRANSFER: B256 = b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");
const NONCE: &str = "eth_getTransactionCount";
const RECEIPT: &str = "eth_getTransactionReceipt";
const BY_HASH: &str = "eth_getTransactionByHash";
const LOGS: &str = "eth_getLogs";

// --- What a recording knows ---

/// The history in some recorded blocks.
pub struct RecordedHistory {
    chain_id: u64,
    range: BlockRange,
    /// The newest first.
    transactions: Vec<Mined>,
}

impl RecordedHistory {
    /// The history in `transactions`, which are all those of the blocks in
    /// `range`, in any order.
    pub fn new(chain_id: u64, range: BlockRange, mut transactions: Vec<Mined>) -> Self {
        transactions.sort_by_key(|it| std::cmp::Reverse(place(it)));
        Self {
            chain_id,
            range,
            transactions,
        }
    }

    /// The tokens that a transaction moved to an account or from it.
    fn moved(it: &Mined, account: Address) -> BTreeSet<Address> {
        let word = account.into_word();
        let moved = it.receipt.logs.iter().filter(|log| moves(log, word));
        moved.map(|log| log.address).collect()
    }
}

impl HistoryProvider for RecordedHistory {
    fn name(&self) -> &str {
        "a recording"
    }

    fn activity(
        &self,
        chain_id: u64,
        account: Address,
        range: BlockRange,
        most: usize,
    ) -> Result<Activity, ProviderError> {
        let range = BlockRange {
            from: range.from.max(self.range.from),
            to: range.to.min(self.range.to),
        };
        let inside = |it: &&Mined| {
            let number = it.receipt.block_number.to();
            chain_id == self.chain_id && (range.from..=range.to).contains(&number)
        };
        let moved = |it: &Mined| Self::moved(it, account);
        let all: Vec<&Mined> = self.transactions.iter().filter(inside).collect();
        let is_sent = |it: &&&Mined| it.transaction.from == account;
        let sent = all.iter().filter(is_sent);
        let is_received = |it: &&&Mined| !is_sent(it) && !moved(it).is_empty();
        let received = all.iter().filter(is_received);
        Ok(Activity {
            range,
            more: sent.clone().count() > most || received.clone().count() > most,
            sent: sent.take(most).copied().cloned().collect(),
            received: received.take(most).copied().cloned().collect(),
            older: None,
            tokens: all
                .iter()
                .flat_map(|it| moved(it))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        })
    }

    fn holdings(&self, chain_id: u64, account: Address) -> Result<Vec<Address>, ProviderError> {
        if chain_id != self.chain_id {
            return Ok(Vec::new());
        }
        let all = self.transactions.iter();
        let moved: BTreeSet<_> = all.flat_map(|it| Self::moved(it, account)).collect();
        Ok(moved.into_iter().collect())
    }
}

/// Where a transaction is in its chain.
fn place(it: &Mined) -> (u64, u64) {
    let Mined { receipt, .. } = it;
    (receipt.block_number.to(), receipt.transaction_index.to())
}

/// Whether a log says that a token went to an account or came from it.
fn moves(log: &Log, account: B256) -> bool {
    log.topics.first() == Some(&TRANSFER) && log.topics[1..].iter().take(2).any(|it| *it == account)
}

// --- What a node alone can tell ---

/// The history that a node can tell by itself: tokens that moved in recent
/// blocks, by their logs, and the transactions that an account sent, by when
/// its nonce went up.
///
/// It asks the node that it is given, with the archives that stand behind it
/// where nobody named a node, and nobody else (ADR 0017, ADR 0020).
pub struct RecentLogs {
    rpc: Rpc,
    until: Option<Instant>,
    /// When the search for blocks ends, so that there is time to read what it
    /// found.
    search_until: Option<Instant>,
}

/// The most parts to ask for the tokens that went to the account, and as many
/// for those that came from it. Public nodes that take one block at a time
/// stall for seconds when they are asked for 50 blocks twice in a row.
const PARTS: usize = 12;
/// The most round trips that look for when the nonce went up.
const TRIPS: usize = 6;
/// The most blocks to ask the nonce at in one of them. The last five
/// transactions are each in a stretch of its own soon, and then each stretch is
/// cut in 17.
const POINTS: usize = 80;
/// The same for an archive, which takes few calls at a time. The time ends such
/// a search.
const SLOW_TRIPS: usize = 200;
/// The most blocks to take whole in one round trip. One of mainnet has half a
/// megabyte of transactions.
const WHOLE_BLOCKS: usize = 5;

impl RecentLogs {
    /// The history that `rpc` can tell. It starts no round trip after `until`.
    pub fn over(rpc: &Rpc, until: Option<Instant>) -> Self {
        let for_reading = |until: Instant| {
            let left = until.saturating_duration_since(Instant::now());
            until.checked_sub(left / 4).unwrap_or(until)
        };
        Self {
            rpc: rpc.until(until),
            until,
            search_until: until.map(for_reading),
        }
    }

    fn is_late(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() >= until)
    }

    /// What is missing when there was no time to look for it. Asking again helps
    /// only when what was found so far is kept.
    fn late(&self, is_kept: bool) -> ProviderError {
        ProviderError::Odd {
            provider: self.rpc.node(),
            problem: match is_kept {
                true => "not all were found in time; ask again to go on from there",
                false => "they were not found in time",
            }
            .into(),
        }
    }

    /// The logs of tokens that moved to the account or from it, and the first
    /// block that they are all of.
    fn moved(&self, account: Address, range: BlockRange) -> Result<(Vec<Log>, u64), RpcFailure> {
        let word = vec![account.into_word()];
        let filters = [
            vec![vec![TRANSFER], word.clone()],
            vec![vec![TRANSFER], Vec::new(), word],
        ]
        .map(|topics| LogFilter {
            addresses: Vec::new(),
            topics,
        });
        let enough = Enough {
            logs: None,
            until: self.until,
            parts: Some(PARTS),
        };
        let ask = |filter: &LogFilter| self.rpc.newest_logs(filter, range, enough);
        let newest: Result<Vec<_>, _> = crate::in_parallel(&filters, ask).into_iter().collect();
        let newest = newest?;
        let from = newest.iter().map(|it| it.from).fold(range.from, u64::max);
        let logs = newest.into_iter().map(|it| it.logs);
        // A token that went to the account from itself is in both.
        let mut all = self.rpc.one_chain(LOGS, logs)?.into_places();
        Ok((all.split_off(&(from, 0)).into_values().collect(), from))
    }

    /// The last transactions that the account sent, the newest first, and why
    /// there are fewer than it sent.
    ///
    /// What is found on the way is kept as soon as its block is final. So a
    /// search that ran out of time is not lost: the next one starts where it
    /// ended.
    fn sent(
        &self,
        chain_id: u64,
        account: Address,
        range: BlockRange,
        most: usize,
    ) -> Result<(Vec<Mined>, Option<ProviderError>), RpcFailure> {
        if self.is_late() {
            return Ok((Vec::new(), Some(self.late(false))));
        }
        let mut notes = Notes::open(&self.rpc, chain_id, account, range.to);
        let before = range.from.saturating_sub(1);
        // One block that only a node with all state has. Where a search went
        // further before, nobody has to ask for it.
        let long_ago = (!notes.reach_back()).then_some(range.to / 2);
        let mut first = vec![range.to, before];
        first.extend(long_ago);
        let (said, _) = thread::scope(|scope| {
            // What is final can be kept, so it matters only then.
            let last_final = scope.spawn(|| self.rpc.keeps().then(|| self.rpc.finalized()));
            (self.rpc.nonces(account, &first), last_final.join())
        });
        let mut said = said.into_iter();
        let mut next = || said.next().expect("each question has an answer");
        let ((now, _), (before_it, by_before)) = (next(), next());
        let now = now?;
        let mut is_slow = notes.reach_back() && self.rpc.has_archives();
        let wanted = now.min(most as u64);
        let is_in_range = before_it
            .as_ref()
            .is_ok_and(|it| now - (*it).min(now) >= wanted);
        // Older ones are looked for only where somebody has the state.
        let mut problem = match long_ago.map(|block| (block, next())) {
            None => None,
            Some((block, (Ok(nonce), by))) => {
                is_slow = by != self.rpc.node();
                notes.add(0, 0, &by);
                notes.add(block, nonce, &by);
                None
            }
            Some(_) if is_in_range => None,
            Some((_, (Err(gone), _))) => Some(ProviderError::Node(gone)),
        };
        if let Ok(nonce) = before_it {
            notes.add(before, nonce, &by_before);
        }
        notes.add(range.to, now, &self.rpc.node());
        let first = notes.known.first_key_value().map_or(now, |(_, it)| *it);
        let nonces: Vec<u64> = (0..wanted)
            .map(|back| now - 1 - back)
            .take_while(|nonce| *nonce >= first)
            .collect();
        let open: Vec<u64> = nonces
            .iter()
            .copied()
            .filter(|it| !notes.has(*it))
            .collect();
        // An archive takes a few calls at a time, so there are more trips with
        // fewer of them.
        let (trips, points) = match is_slow {
            true => (SLOW_TRIPS, AT_ONCE),
            false => (TRIPS, POINTS),
        };
        for _ in 0..trips {
            let points = between(&notes.known, &open, points);
            let is_over = self.search_until.is_some_and(|it| Instant::now() >= it);
            if points.is_empty() || is_over {
                break;
            }
            let mut is_further = false;
            for (block, (nonce, by)) in points.iter().zip(self.rpc.nonces(account, &points)) {
                match nonce {
                    Ok(nonce) => {
                        is_further = true;
                        notes.add(*block, nonce, &by);
                    }
                    Err(failed) => problem = Some(ProviderError::Node(failed)),
                }
            }
            let is_over = |it: &ProviderError| match it {
                ProviderError::Node(it) => it.failure != Failure::TooOld,
                _ => false,
            };
            if !is_further || problem.as_ref().is_some_and(is_over) {
                break;
            }
        }
        // A nonce never goes down, so with one that does no block is the first
        // after a transaction.
        if !notes.known.values().is_sorted() {
            return Err(self.rpc.odd(NONCE, "it is lower in a later block"));
        }
        let found = open.iter().filter_map(|nonce| {
            let (below, block) = around(&notes.known, *nonce)?;
            (block - below == 1).then_some((*nonce, block))
        });
        let found: Vec<(u64, u64)> = found.collect();
        let is_kept = notes.keep();
        let count = |notes: &Notes<'_>| nonces.iter().filter(|it| notes.has(**it)).count();
        if count(&notes) + found.len() < nonces.len() {
            // Somebody has the old state, so that one of them had no time for
            // the last question is not that nobody keeps it.
            let is_gone = |it: &ProviderError| match it {
                ProviderError::Node(it) => it.failure == Failure::TooOld,
                _ => false,
            };
            let is_over = notes.reach_back() && problem.as_ref().is_none_or(is_gone);
            if is_over {
                problem = Some(self.late(is_kept));
            }
        }
        for found in found.chunks(WHOLE_BLOCKS) {
            if self.is_late() {
                problem = Some(self.late(is_kept));
                break;
            }
            self.locate(account, found, &mut notes)?;
            notes.keep();
        }
        let located = nonces.iter().filter_map(|nonce| {
            let it = notes.sent.get(nonce)?;
            Some(Located {
                hash: it.hash,
                block: it.block,
                block_hash: it.block_hash,
                sent: Some((account, *nonce)),
            })
        });
        let located: Vec<_> = located.collect();
        if located.is_empty() {
            return Ok((Vec::new(), problem));
        }
        if self.is_late() && !self.rpc.keeps() {
            return Ok((Vec::new(), Some(self.late(false))));
        }
        let mut mined = Vec::new();
        for it in self.mined_at(&located) {
            match it {
                Ok(it) => mined.push(it),
                // The rest is an answer without it.
                Err(failed) if is_of_the_moment(&failed) => {
                    problem = Some(match self.is_late() {
                        true => self.late(is_kept),
                        false => ProviderError::Node(failed),
                    });
                }
                Err(failed) => return Err(failed),
            }
        }
        Ok((mined, problem))
    }

    /// Finds the transactions with these nonces in the blocks where the nonce
    /// went up.
    fn locate(
        &self,
        account: Address,
        found: &[(u64, u64)],
        notes: &mut Notes<'_>,
    ) -> Result<(), RpcFailure> {
        let mut numbers: Vec<u64> = found.iter().map(|(_, block)| *block).collect();
        numbers.dedup();
        let blocks: Result<Vec<_>, _> = self.rpc.blocks(&numbers).into_iter().collect();
        let blocks = blocks?;
        // An account with a delegate can make contracts, and its nonce goes up
        // with no transaction of its own.
        for (nonce, number) in found {
            let Some(block) = blocks.iter().find(|it| it.number == *number) else {
                continue;
            };
            let is_it = |it: &&crate::Transaction| it.from == account && it.nonce == *nonce;
            if let Some(it) = block.transactions.iter().find(is_it) {
                let at = FoundAt {
                    hash: it.hash,
                    block: block.number,
                    block_hash: block.hash,
                };
                notes.sent.insert(*nonce, at);
            }
        }
        Ok(())
    }

    /// Transactions with what came of them, each held to what is known of it
    /// from where it was found. One that is in another block by now is of a
    /// chain that was replaced.
    fn mined_at(&self, located: &[Located]) -> Vec<Result<Mined, RpcFailure>> {
        let hashes: Vec<B256> = located.iter().map(|it| it.hash).collect();
        let mined = self.rpc.mined(&hashes).into_iter().zip(located);
        let one = |(mined, located): (Result<Mined, RpcFailure>, &Located)| {
            let mined = mined?;
            let (transaction, receipt) = (&mined.transaction, &mined.receipt);
            let block = (receipt.block_number.to::<u64>(), receipt.block_hash);
            if block != (located.block, located.block_hash) {
                return Err(self.rpc.odd(
                    RECEIPT,
                    "it is not of the block that the transaction was in",
                ));
            }
            let sent = (transaction.from, transaction.nonce);
            if located.sent.is_some_and(|expected| expected != sent) {
                return Err(self
                    .rpc
                    .odd(BY_HASH, "it has another sender or nonce than in its block"));
            }
            Ok(mined)
        };
        mined.map(one).collect()
    }
}

/// Whether a question may have an answer at another time or from another node,
/// and says nothing against what was found.
fn is_of_the_moment(failed: &RpcFailure) -> bool {
    matches!(
        failed.failure,
        Failure::TooOld | Failure::RateLimited | Failure::Unreachable(_)
    )
}

/// What is known of when an account sent its transactions: by what was asked
/// just now, and by what was kept of earlier searches. Each part of it is by
/// the word of one node, and is kept under the name of that one.
struct Notes<'a> {
    rpc: &'a Rpc,
    chain_id: u64,
    account: Address,
    /// How many it had sent by the end of each block.
    known: BTreeMap<u64, u64>,
    /// Who said so.
    by: BTreeMap<u64, String>,
    /// Those that were found, by their nonce.
    sent: BTreeMap<u64, FoundAt>,
    /// What was kept before, by who said it.
    kept: BTreeMap<String, Past>,
    /// The last block that the question is about. What is kept of later ones
    /// is left as it is.
    to: u64,
}

impl<'a> Notes<'a> {
    /// What was kept of blocks up to `to`. None of it is used when two parts of
    /// it contradict each other: then one of them was wrong, and nobody knows
    /// which.
    fn open(rpc: &'a Rpc, chain_id: u64, account: Address, to: u64) -> Self {
        let mut notes = Self {
            rpc,
            chain_id,
            account,
            known: BTreeMap::new(),
            by: BTreeMap::new(),
            sent: BTreeMap::new(),
            kept: BTreeMap::new(),
            to,
        };
        for (node, past) in rpc.pasts(chain_id, account) {
            for (block, nonce) in past.nonces.range(..=to) {
                notes.known.insert(*block, *nonce);
                notes.by.insert(*block, node.clone());
            }
            let sent = past.sent.iter().filter(|(_, it)| it.block <= to);
            notes.sent.extend(sent.map(|(nonce, it)| (*nonce, *it)));
            notes.kept.insert(node, past);
        }
        if !notes.known.values().is_sorted() {
            (notes.known, notes.by, notes.sent) = Default::default();
            notes.kept.values_mut().for_each(|it| *it = Past::default());
        }
        for node in notes.kept.keys() {
            rpc.is_by(node);
        }
        notes
    }

    /// Whether an earlier search had the state of the oldest blocks.
    fn reach_back(&self) -> bool {
        self.known.contains_key(&0)
    }

    fn has(&self, nonce: u64) -> bool {
        self.sent.contains_key(&nonce)
    }

    fn add(&mut self, block: u64, nonce: u64, by: &str) {
        self.known.insert(block, nonce);
        self.by.insert(block, by.into());
    }

    /// Keeps what is of final blocks, and says whether anything is kept. Of
    /// blocks in a row with one nonce only the first and the last say
    /// something.
    fn keep(&mut self) -> bool {
        if !self.rpc.keeps() || !self.known.values().is_sorted() {
            return false;
        }
        let own = self.rpc.node();
        let later = self.kept.iter().filter_map(|(node, past)| {
            let mut past = past.clone();
            past.nonces.retain(|block, _| *block > self.to);
            past.sent.retain(|_, it| it.block > self.to);
            (past != Past::default()).then(|| (node.clone(), past))
        });
        let mut kept: BTreeMap<String, Past> = later.collect();
        let all: Vec<(u64, u64)> = self.known.iter().map(|(at, it)| (*at, *it)).collect();
        for (at, (block, nonce)) in all.iter().enumerate() {
            let is_same = |other: Option<&(u64, u64)>| {
                other.is_some_and(|(block, it)| it == nonce && self.rpc.is_known_final(*block))
            };
            let is_inside =
                is_same(at.checked_sub(1).and_then(|it| all.get(it))) && is_same(all.get(at + 1));
            if self.rpc.is_known_final(*block) && !is_inside {
                let by = self.by.get(block).unwrap_or(&own).clone();
                kept.entry(by).or_default().nonces.insert(*block, *nonce);
            }
        }
        // Blocks are asked of the node itself.
        for (nonce, it) in &self.sent {
            if self.rpc.is_known_final(it.block) {
                let past = kept.entry(own.clone()).or_default();
                past.sent.insert(*nonce, *it);
            }
        }
        for (node, past) in &kept {
            if self.kept.get(node) != Some(past) {
                self.rpc.keep_past(node, self.chain_id, self.account, past);
            }
        }
        // What nobody says any more is not read back.
        let gone = self.kept.keys().filter(|it| !kept.contains_key(*it));
        for node in gone {
            let none = Past::default();
            self.rpc.keep_past(node, self.chain_id, self.account, &none);
        }
        self.kept = kept;
        !self.kept.is_empty()
    }
}

/// Where a transaction was found, and what is known of it from there.
struct Located {
    hash: B256,
    block: u64,
    block_hash: B256,
    /// Its sender and its nonce. None when only a log led to it.
    sent: Option<(Address, u64)>,
}

impl HistoryProvider for RecentLogs {
    fn name(&self) -> &str {
        "recent logs"
    }

    fn activity(
        &self,
        chain_id: u64,
        account: Address,
        range: BlockRange,
        most: usize,
    ) -> Result<Activity, ProviderError> {
        let (moved, sent) = thread::scope(|scope| {
            let sent = scope.spawn(|| self.sent(chain_id, account, range, most));
            let moved = self.moved(account, range);
            let sent = sent.join();
            (
                moved,
                sent.unwrap_or_else(|it| std::panic::resume_unwind(it)),
            )
        });
        let ((moved, from), (mut sent, older)) = (moved?, sent?);
        let own: BTreeSet<B256> = sent.iter().map(|it| it.transaction.hash).collect();
        let mut others: Vec<Located> = Vec::new();
        for log in moved.iter().rev() {
            let hash = log.transaction_hash;
            if !own.contains(&hash) && others.iter().all(|it| it.hash != hash) {
                others.push(Located {
                    hash,
                    block: log.block_number.to(),
                    block_hash: log.block_hash,
                    sent: None,
                });
            }
        }
        // Without the time for them, that there are some is still said.
        let most_of_others = if self.is_late() { 0 } else { most };
        let asked = &others[..others.len().min(most_of_others)];
        let mined: Result<Vec<Mined>, _> = self.mined_at(asked).into_iter().collect();
        let mined = mined?;
        // Some of its own can be among them still, when its nonce did not lead
        // to them.
        let is_own = |it: &Mined| it.transaction.from == account;
        let (missed, received): (Vec<Mined>, Vec<Mined>) = mined.into_iter().partition(is_own);
        sent.extend(missed);
        sent.sort_by_key(|it| std::cmp::Reverse(place(it)));
        sent.truncate(most);
        let tokens: BTreeSet<Address> = moved.iter().map(|log| log.address).collect();
        Ok(Activity {
            range: BlockRange { from, ..range },
            sent,
            received,
            more: others.len() > most_of_others,
            older,
            tokens: tokens.into_iter().collect(),
        })
    }
}

/// The last block before a transaction and the first one after it, of those
/// where the nonce is known.
fn around(known: &BTreeMap<u64, u64>, nonce: u64) -> Option<(u64, u64)> {
    let (block, _) = known.iter().find(|(_, it)| **it > nonce)?;
    let (below, _) = known.range(..*block).next_back()?;
    Some((*below, *block))
}

/// Blocks to ask the nonce at next, at most `most`: every stretch that a wanted
/// transaction is somewhere in is cut into parts of one size.
fn between(known: &BTreeMap<u64, u64>, nonces: &[u64], most: usize) -> Vec<u64> {
    let mut open: Vec<(u64, u64)> = nonces
        .iter()
        .filter_map(|nonce| around(known, *nonce))
        .filter(|(below, block)| block - below > 1)
        .collect();
    open.sort_unstable();
    open.dedup();
    // With more of them than there are points, the newest go first: then each
    // look ends with some that are found.
    let few = (most / 2).max(1);
    let open = open.split_off(open.len().saturating_sub(few));
    let each = most / open.len().max(1);
    let parts = open.into_iter().flat_map(|(below, block)| {
        let inside = block - below - 1;
        let points = inside.min(each as u64);
        // Wide enough for the product: no chain has 2^64 blocks.
        (1..=points).map(move |at| {
            let step = u128::from(at) * u128::from(inside + 1) / u128::from(points + 1);
            below + u64::try_from(step).unwrap_or(inside)
        })
    });
    parts.collect()
}
