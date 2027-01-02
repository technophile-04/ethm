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
/// The most round trips that look for when the nonce went up, for each
/// [`TOGETHER`] transactions.
const TRIPS: usize = 6;
/// The most blocks to ask the nonce at in one of them. The last five
/// transactions are each in a stretch of its own soon, and then each stretch is
/// cut in 17.
const POINTS: usize = 80;
const TOGETHER: usize = 5;
/// The same for an archive, which takes few calls at a time. The time ends such
/// a search.
const SLOW_TRIPS: usize = 200;
/// The most nonces that others used up to look past. Somebody can send for a
/// wallet as often as they like.
const MOST_USED: usize = 64;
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
    /// ended. What is kept and does not fit what is said now was wrong, or that
    /// is, and nobody knows which. So it is dropped, and the search is done
    /// again without it.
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
        let mut found = self.search(&mut notes, range, most);
        if matches!(found, Err(NotFound::Contradicts(_))) && notes.drop_kept() {
            found = self.search(&mut notes, range, most);
        }
        match found {
            Ok(found) => {
                notes.name_who_said_it();
                Ok(found)
            }
            Err(none) => Err(none.why()),
        }
    }

    fn search(
        &self,
        notes: &mut Notes<'_>,
        range: BlockRange,
        most: usize,
    ) -> Result<(Vec<Mined>, Option<ProviderError>), NotFound> {
        let account = notes.account;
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
        let ((now, by_now), (before_it, by_before)) = (next(), next());
        let now = now?;
        let mut is_slow = notes.reach_back() && self.rpc.has_archives();
        // Older ones are looked for only where somebody has the state.
        let mut nobody_has = None;
        match long_ago.map(|block| (block, next())) {
            None => {}
            Some((block, (Ok(nonce), by))) => {
                is_slow = by != self.rpc.node();
                notes.add(0, 0, &by);
                notes.add(block, nonce, &by);
            }
            Some((_, (Err(gone), _))) => nobody_has = Some(ProviderError::Node(gone)),
        }
        if let Ok(nonce) = before_it {
            notes.add(before, nonce, &by_before);
        }
        notes.add(range.to, now, &by_now);
        let first = notes.known.first_key_value().map_or(now, |(_, it)| *it);
        // An archive takes a few calls at a time, so there are more trips with
        // fewer of them.
        let mut problem = None;
        let mut is_kept = false;
        // So many of the last nonces are looked at, and more when some of them
        // were used up by others.
        let mut look = most;
        let nonces = loop {
            let back = (0..look as u64).map_while(|back| now.checked_sub(1 + back));
            let nonces: Vec<u64> = back.take_while(|nonce| *nonce >= first).collect();
            let open = nonces.iter().copied();
            let open: Vec<u64> = open.filter(|it| !notes.is_settled(*it)).collect();
            // There are more before these, and nobody has the state.
            if nonces.len() < look && first > 0 && problem.is_none() {
                problem = nobody_has.take();
            }
            let pace = match is_slow {
                true => (SLOW_TRIPS, AT_ONCE),
                false => (TRIPS * open.len().div_ceil(TOGETHER), POINTS),
            };
            self.narrow(notes, &open, pace, &mut problem);
            // A nonce never goes down, so with one that does no block is the
            // first after a transaction.
            if !notes.is_sound() {
                let why = self.rpc.odd(NONCE, "it is lower in a later block");
                return Err(NotFound::Contradicts(why));
            }
            let found = open.iter().filter_map(|nonce| {
                let (below, block) = around(&notes.known, *nonce)?;
                (block - below == 1).then_some((*nonce, block))
            });
            let found: Vec<(u64, u64)> = found.collect();
            is_kept |= notes.keep();
            let mut is_over = found.len() < open.len();
            // Somebody has the old state, so that one of them had no time for the
            // last question is not that nobody keeps it.
            let is_gone = |it: &ProviderError| match it {
                ProviderError::Node(it) => it.failure == Failure::TooOld,
                _ => false,
            };
            let is_unsaid = match &problem {
                None => true,
                Some(it) => notes.reach_back() && is_gone(it),
            };
            if is_over && is_unsaid {
                problem = Some(self.late(is_kept));
            }
            for found in found.chunks(WHOLE_BLOCKS) {
                if self.is_late() {
                    problem = Some(self.late(is_kept));
                    is_over = true;
                    break;
                }
                self.locate(account, found, notes)?;
                is_kept |= notes.keep();
            }
            let used = nonces.iter().filter(|it| notes.used.contains_key(it));
            let used = used.count();
            if is_over || nonces.len() - used >= most || nonces.len() < look {
                break nonces;
            }
            if used >= MOST_USED {
                problem = Some(ProviderError::Odd {
                    provider: self.rpc.node(),
                    problem: format!(
                        "{used} of its last nonces were used up by transactions of others, and those before them were not looked at"
                    ),
                });
                break nonces;
            }
            // Twice as many as were used up: then a wallet that others send for
            // is looked through in a few steps.
            look = most + (2 * used).min(MOST_USED);
        };
        let located = nonces.iter().filter_map(|nonce| {
            let (it, _) = notes.sent.get(nonce)?;
            Some(Located {
                hash: it.hash,
                block: it.block,
                block_hash: it.block_hash,
                sent: Some((account, *nonce)),
            })
        });
        let located: Vec<_> = located.take(most).collect();
        // More nonces were looked at than were asked for, so what ended that
        // matters only when something is missing.
        if notes.has_last(most, now, &nonces) {
            problem = None;
        }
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
                Err(NotFound::Failed(failed)) if is_of_the_moment(&failed) => {
                    problem = Some(match self.is_late() {
                        true => self.late(is_kept),
                        false => ProviderError::Node(failed),
                    });
                }
                Err(why) => return Err(why),
            }
        }
        Ok((mined, problem))
    }

    /// Looks for the blocks where the nonce went up past these, until each is
    /// found or there is nobody to ask, or no time.
    fn narrow(
        &self,
        notes: &mut Notes<'_>,
        open: &[u64],
        (trips, points): (usize, usize),
        problem: &mut Option<ProviderError>,
    ) {
        for _ in 0..trips {
            let points = between(&notes.known, open, points);
            let is_over = self.search_until.is_some_and(|it| Instant::now() >= it);
            if points.is_empty() || is_over {
                break;
            }
            let mut is_further = false;
            let said = self.rpc.nonces(notes.account, &points);
            for (block, (nonce, by)) in points.iter().zip(said) {
                match nonce {
                    Ok(nonce) => {
                        is_further = true;
                        notes.add(*block, nonce, &by);
                    }
                    Err(failed) => *problem = Some(ProviderError::Node(failed)),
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
        let blocks: Result<Vec<_>, _> = self.rpc.blocks_by(&numbers).into_iter().collect();
        let blocks = blocks?;
        for (nonce, number) in found {
            let Some((block, by)) = blocks.iter().find(|(it, _)| it.number == *number) else {
                continue;
            };
            let is_it = |it: &&crate::Transaction| it.from == account && it.nonce == *nonce;
            match block.transactions.iter().find(is_it) {
                Some(it) => {
                    let at = FoundAt {
                        hash: it.hash,
                        block: block.number,
                        block_hash: block.hash,
                    };
                    notes.sent.insert(*nonce, (at, by.clone()));
                }
                // An account with a delegate can make contracts, and what it
                // signed for one is sent by others. Its nonce goes up with no
                // transaction of its own then.
                None => {
                    let is_by_one = notes.is_around_by(*number, by);
                    let by = is_by_one.then(|| by.clone());
                    notes.used.insert(*nonce, (*number, by));
                }
            }
        }
        Ok(())
    }

    /// Transactions with what came of them, each held to what is known of it
    /// from where it was found. One that is in another block by now is of a
    /// chain that was replaced. What was kept of it can be of that one too, so
    /// then it is asked for again.
    fn mined_at(&self, located: &[Located]) -> Vec<Result<Mined, NotFound>> {
        let hashes: Vec<B256> = located.iter().map(|it| it.hash).collect();
        let fits = |mined: &Mined| {
            let mut all = located.iter();
            let its = all.find(|it| it.hash == mined.transaction.hash);
            its.is_some_and(|it| it.against(mined).is_none())
        };
        let mined = self.rpc.mined_where(&hashes, fits).into_iter().zip(located);
        let one = |(mined, located): (Result<Option<Mined>, RpcFailure>, &Located)| {
            // It was in a block, so that there is none is no better than that it
            // is in another one.
            let none = || NotFound::Contradicts(self.rpc.has_no_such(BY_HASH));
            let mined = mined?.ok_or_else(none)?;
            match located.against(&mined) {
                Some((method, why)) => Err(NotFound::Contradicts(self.rpc.odd(method, why))),
                None => Ok(mined),
            }
        };
        mined.map(one).collect()
    }
}

/// Why a search has no answer.
enum NotFound {
    /// Somebody gave none.
    Failed(RpcFailure),
    /// What was said now does not fit together, or not with what was kept.
    Contradicts(RpcFailure),
}

impl NotFound {
    fn why(self) -> RpcFailure {
        match self {
            Self::Failed(why) | Self::Contradicts(why) => why,
        }
    }
}

impl From<RpcFailure> for NotFound {
    fn from(why: RpcFailure) -> Self {
        Self::Failed(why)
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
    /// What its nonce was at the end of each block.
    known: BTreeMap<u64, u64>,
    /// Who said so.
    by: BTreeMap<u64, String>,
    /// Those that were found, by their nonce, each with who has the block.
    sent: BTreeMap<u64, (FoundAt, String)>,
    /// The nonces that went by with no transaction of its own, each with the
    /// block and whose word that is. None when it took the word of two: see
    /// [`Notes::is_around_by`].
    used: BTreeMap<u64, (u64, Option<String>)>,
    /// Whether two said something else of the same block or the same nonce.
    is_odd: bool,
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
            used: BTreeMap::new(),
            is_odd: false,
            kept: BTreeMap::new(),
            to,
        };
        for (node, past) in rpc.pasts(chain_id, account) {
            for (block, nonce) in past.nonces.range(..=to) {
                notes.add(*block, *nonce, &node);
            }
            for (nonce, at) in past.sent.iter().filter(|(_, it)| it.block <= to) {
                let known = notes.sent.entry(*nonce);
                let (known, _) = known.or_insert_with(|| (*at, node.clone()));
                notes.is_odd |= known != at;
            }
            for (nonce, block) in past.used.iter().filter(|(_, block)| **block <= to) {
                let known = notes.used.entry(*nonce);
                let (known, _) = known.or_insert_with(|| (*block, Some(node.clone())));
                notes.is_odd |= known != block;
            }
            notes.kept.insert(node, past);
        }
        notes.is_odd |= notes.used.keys().any(|it| notes.sent.contains_key(it));
        if !notes.is_sound() {
            notes.drop_kept();
        }
        notes
    }

    /// Forgets all of it, here and where it was kept, so that the next search
    /// does not start from it either. It says whether there was anything.
    fn drop_kept(&mut self) -> bool {
        let none = Past::default();
        let mut had_some = false;
        for (node, past) in std::mem::take(&mut self.kept) {
            if past != none {
                had_some = true;
                self.rpc
                    .keep_past(&node, self.chain_id, self.account, &none);
            }
        }
        (self.known, self.by) = Default::default();
        (self.sent, self.used) = Default::default();
        self.is_odd = false;
        had_some
    }

    /// Names each archive that something in here is by the word of.
    fn name_who_said_it(&self) {
        let of_sent = self.sent.values().map(|(_, by)| by);
        let of_used = self.used.values().filter_map(|(_, by)| by.as_ref());
        let all: BTreeSet<&String> = self.by.values().chain(of_sent).chain(of_used).collect();
        all.into_iter().for_each(|node| self.rpc.is_by(node));
    }

    /// Whether no part of it contradicts another.
    fn is_sound(&self) -> bool {
        // The nonce went up past it in that block: not before, and not later.
        let fits = |(nonce, (block, _)): (&u64, &(u64, Option<String>))| {
            let before = self.known.range(..block).next_back();
            let after = self.known.range(block..).next();
            before.is_none_or(|(_, it)| it <= nonce) && after.is_none_or(|(_, it)| it > nonce)
        };
        !self.is_odd && self.known.values().is_sorted() && self.used.iter().all(fits)
    }

    /// Whether the one who gave this block also said what the nonce was before
    /// it and in it. That it has no transaction of the account means something
    /// only with both. So with the word of two it is kept as that of neither:
    /// one of them can be gone the next time.
    fn is_around_by(&self, block: u64, node: &str) -> bool {
        let around = [Some(block), block.checked_sub(1)];
        let mut by = around.iter().flatten().map(|it| self.by.get(it));
        by.all(|it| it.is_some_and(|it| it == node))
    }

    /// Whether an earlier search had the state of the oldest blocks.
    fn reach_back(&self) -> bool {
        self.known.contains_key(&0)
    }

    /// Whether it is known what a nonce was for.
    fn is_settled(&self, nonce: u64) -> bool {
        self.sent.contains_key(&nonce) || self.used.contains_key(&nonce)
    }

    /// Whether the last transactions before the nonce `now` are among those that
    /// were `looked` at, which go down from there: so many or all that there
    /// are, with none missing between them.
    fn has_last(&self, most: usize, now: u64, looked: &[u64]) -> bool {
        let mut left = most;
        for nonce in looked {
            if left == 0 {
                break;
            }
            match self.sent.contains_key(nonce) {
                true => left -= 1,
                false if self.used.contains_key(nonce) => {}
                false => return false,
            }
        }
        left == 0 || looked.len() as u64 == now
    }

    /// Notes what somebody said. It stays the word of who said it first.
    fn add(&mut self, block: u64, nonce: u64, by: &str) {
        self.is_odd |= *self.known.entry(block).or_insert(nonce) != nonce;
        self.by.entry(block).or_insert_with(|| by.into());
    }

    /// Keeps what is of final blocks, and says whether it is there for the next
    /// search. Of blocks in a row with one nonce only the first and the last
    /// say something.
    fn keep(&mut self) -> bool {
        if !self.rpc.keeps() || !self.is_sound() {
            return false;
        }
        let later = self.kept.iter().filter_map(|(node, past)| {
            let mut past = past.clone();
            past.nonces.retain(|block, _| *block > self.to);
            past.sent.retain(|_, it| it.block > self.to);
            past.used.retain(|_, block| *block > self.to);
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
                let past = kept.entry(self.by[block].clone()).or_default();
                past.nonces.insert(*block, *nonce);
            }
        }
        for (nonce, (it, by)) in &self.sent {
            if self.rpc.is_known_final(it.block) {
                let past = kept.entry(by.clone()).or_default();
                past.sent.insert(*nonce, *it);
            }
        }
        for (nonce, (block, by)) in &self.used {
            if let Some(by) = by
                && self.rpc.is_known_final(*block)
            {
                let past = kept.entry(by.clone()).or_default();
                past.used.insert(*nonce, *block);
            }
        }
        // What nobody says any more is not read back.
        let gone = self.kept.keys().filter(|it| !kept.contains_key(*it));
        let gone: Vec<String> = gone.cloned().collect();
        kept.extend(gone.into_iter().map(|node| (node, Past::default())));
        let mut is_kept = false;
        for (node, past) in kept {
            let is_there = self.kept.get(&node) == Some(&past)
                || self
                    .rpc
                    .keep_past(&node, self.chain_id, self.account, &past);
            // What could not be written is tried again the next time.
            if is_there {
                is_kept |= past != Past::default();
                self.kept.insert(node, past);
            }
        }
        is_kept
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

impl Located {
    /// What is said of it that does not fit where it was found: the question
    /// and the reason.
    fn against(&self, mined: &Mined) -> Option<(&'static str, &'static str)> {
        let (transaction, receipt) = (&mined.transaction, &mined.receipt);
        let block = (receipt.block_number.to::<u64>(), receipt.block_hash);
        if block != (self.block, self.block_hash) {
            return Some((
                RECEIPT,
                "it is not of the block that the transaction was in",
            ));
        }
        let sent = (transaction.from, transaction.nonce);
        let is_another = self.sent.is_some_and(|expected| expected != sent);
        is_another.then_some((BY_HASH, "it has another sender or nonce than in its block"))
    }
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
        let mined = mined.map_err(NotFound::why)?;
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
