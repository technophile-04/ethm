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
/// It asks the node that it is given and nobody else, so nobody learns of the
/// account who was not asked about it before (ADR 0017).
pub struct RecentLogs {
    rpc: Rpc,
    until: Option<Instant>,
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

impl RecentLogs {
    /// The history that `rpc` can tell. It starts no round trip after `until`.
    pub fn over(rpc: &Rpc, until: Option<Instant>) -> Self {
        Self {
            rpc: rpc.until(until),
            until,
        }
    }

    fn is_late(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() >= until)
    }

    /// What is missing when there was no time to look for it.
    fn late(&self) -> ProviderError {
        ProviderError::Odd {
            provider: self.rpc.node(),
            problem: "the older transactions were not found in time".into(),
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
    fn sent(
        &self,
        account: Address,
        range: BlockRange,
        most: usize,
    ) -> Result<(Vec<Mined>, Option<ProviderError>), RpcFailure> {
        if self.is_late() {
            return Ok((Vec::new(), Some(self.late())));
        }
        let before = range.from.saturating_sub(1);
        // One block that only a node with all state has.
        let long_ago = range.to / 2;
        let said = self.rpc.nonces(account, &[range.to, before, long_ago]);
        let [now, before_it, probe] =
            <[_; 3]>::try_from(said).expect("each question has an answer");
        let now = now?;
        let mut known = BTreeMap::from([(range.to, now)]);
        known.extend(before_it.iter().map(|nonce| (before, *nonce)));
        let wanted = now.min(most as u64);
        let is_in_range = before_it
            .as_ref()
            .is_ok_and(|it| now - (*it).min(now) >= wanted);
        // Older ones are looked for only where the node has the state.
        let older = match probe {
            Ok(nonce) => {
                known.extend([(long_ago, nonce), (0, 0)]);
                None
            }
            Err(_) if is_in_range => None,
            Err(gone) => Some(ProviderError::Node(gone)),
        };
        let first = known.first_key_value().map_or(now, |(_, nonce)| *nonce);
        let nonces: Vec<u64> = (0..wanted)
            .map(|back| now - 1 - back)
            .take_while(|nonce| *nonce >= first)
            .collect();
        let mut problem = older;
        for _ in 0..TRIPS {
            let points = between(&known, &nonces, POINTS);
            if points.is_empty() || self.is_late() {
                break;
            }
            for (block, nonce) in points.iter().zip(self.rpc.nonces(account, &points)) {
                match nonce {
                    Ok(nonce) => {
                        known.insert(*block, nonce);
                    }
                    Err(failed) => problem = Some(ProviderError::Node(failed)),
                }
            }
            if matches!(&problem, Some(ProviderError::Node(it)) if it.failure != Failure::TooOld) {
                break;
            }
        }
        // A nonce never goes down, so with one that does no block is the first
        // after a transaction.
        if !known.values().is_sorted() {
            return Err(self.rpc.odd(NONCE, "it is lower in a later block"));
        }
        let found = nonces
            .iter()
            .filter_map(|nonce| match around(&known, *nonce) {
                Some((below, block)) if block - below == 1 => Some((*nonce, block)),
                _ => None,
            });
        let found: Vec<(u64, u64)> = found.collect();
        if found.len() < nonces.len() && problem.is_none() {
            problem = Some(self.late());
        }
        if found.is_empty() {
            return Ok((Vec::new(), problem));
        }
        if self.is_late() {
            return Ok((Vec::new(), Some(self.late())));
        }
        let mut numbers: Vec<u64> = found.iter().map(|(_, block)| *block).collect();
        numbers.dedup();
        let blocks: Result<Vec<_>, _> = self.rpc.blocks(&numbers).into_iter().collect();
        let blocks = blocks?;
        // An account with a delegate can make contracts, and its nonce goes up
        // with no transaction of its own.
        let located = found.iter().filter_map(|(nonce, block)| {
            let block = blocks.iter().find(|it| it.number == *block)?;
            let is_it = |it: &&crate::Transaction| it.from == account && it.nonce == *nonce;
            Some(Located {
                hash: block.transactions.iter().find(is_it)?.hash,
                block: block.number,
                block_hash: block.hash,
                sent: Some((account, *nonce)),
            })
        });
        let located: Vec<_> = located.collect();
        if self.is_late() {
            return Ok((Vec::new(), Some(self.late())));
        }
        Ok((self.mined_at(&located)?, problem))
    }

    /// Transactions with what came of them, each held to what is known of it
    /// from where it was found. One that is in another block by now is of a
    /// chain that was replaced.
    fn mined_at(&self, located: &[Located]) -> Result<Vec<Mined>, RpcFailure> {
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
        _: u64,
        account: Address,
        range: BlockRange,
        most: usize,
    ) -> Result<Activity, ProviderError> {
        let (moved, sent) = thread::scope(|scope| {
            let sent = scope.spawn(|| self.sent(account, range, most));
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
        let mined = self.mined_at(asked)?;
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
