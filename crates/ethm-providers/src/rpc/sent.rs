//! Transactions that are looked for by their sender or their hash.

use std::{collections::BTreeMap, sync::atomic::Ordering};

use alloy_primitives::{Address, B256, U64};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{json, value::RawValue};

use super::{Answer, By, Head, Rpc, RpcCall, RpcError, Said, Served, held};
use crate::{
    answers::{Block, BlockRange, BlockRef, Mined, Receipt, Transaction},
    cache::Past,
    failure::{Failure, RpcFailure},
};

pub(super) const BY_HASH: &str = "eth_getTransactionByHash";
pub(super) const RECEIPT: &str = "eth_getTransactionReceipt";

/// How many blocks back one is that no node lags behind.
const RECENT: u64 = 64;
/// How many blocks to look at in one round trip of a search.
const STEPS: u64 = 20;

impl Rpc {
    /// How many transactions an account had sent by the end of each of these
    /// blocks, in one round trip, with the name of who said so.
    ///
    /// These name their block by its number, because only the number is known
    /// of a block that nobody looked at yet. So they only say where to look:
    /// what is found there names its sender and its nonce itself.
    pub(crate) fn nonces(&self, account: Address, blocks: &[u64]) -> Vec<(Answer<u64>, String)> {
        const METHOD: &str = "eth_getTransactionCount";
        let call = |number: &u64| RpcCall {
            method: METHOD,
            params: json!([account, U64::from(*number)]),
        };
        // In this command the node said that it has no state from so long ago,
        // so it would only say that again.
        let (old, new): (Vec<u64>, Vec<u64>) =
            blocks.iter().partition(|it| self.archives.has_gone(**it));
        let of_old = self.ask_archives(&old.iter().map(call).collect::<Vec<_>>(), |_, _| true);
        let of_new = match new.is_empty() {
            true => Vec::new(),
            false => self.serve(&new.iter().map(call).collect::<Vec<_>>()),
        };
        let mut all = BTreeMap::new();
        let of_old = of_old.into_iter().map(|it| {
            let (said, by) = it?;
            Some(said.map(|json| Served { json, by }))
        });
        let said = of_old.chain(of_new.into_iter().map(Some));
        for (number, said) in old.iter().chain(&new).zip(said) {
            let by = match &said {
                Some(Ok(served)) => served.by,
                _ => By::Node,
            };
            if by != By::Node {
                self.archives.is_gone(*number);
            }
            let said = match said {
                // None of the archives had it, and the node does not either.
                None => Err(self.too_old(METHOD)),
                Some(said) => self
                    .heard::<U64>(METHOD, said.map(|it| it.json))
                    .map(|nonce| nonce.to()),
            };
            all.insert(*number, (said, self.who(by).node()));
        }
        let one = |number: &u64| all[number].clone();
        blocks.iter().map(one).collect()
    }

    /// Blocks with their transactions, in one round trip.
    pub fn blocks(&self, numbers: &[u64]) -> Vec<Answer<Block>> {
        let blocks = self.blocks_by(numbers).into_iter();
        blocks.map(|it| it.map(|(block, _)| block)).collect()
    }

    /// The same, each with the name of who said it.
    pub(crate) fn blocks_by(&self, numbers: &[u64]) -> Vec<Answer<(Block, String)>> {
        const METHOD: &str = "eth_getBlockByNumber";
        let calls = numbers.iter().map(|number| RpcCall {
            method: METHOD,
            params: json!([U64::from(*number), true]),
        });
        let said = self.serve(&calls.collect::<Vec<_>>()).into_iter();
        let one = |said: Result<Served, RpcError>| {
            let said = said.map_err(|error| self.failed(METHOD, &error))?;
            let block = self.read_as(METHOD, &said.json, "it")?;
            Ok((block, self.who(said.by).node()))
        };
        said.map(one).collect()
    }

    /// The first block that is no older than `time`, up to `head`. Each round
    /// trip looks at blocks in all of what is left, so it takes a few.
    pub fn first_block_since(&self, time: u64, head: Head) -> Answer<u64> {
        // The one before it, and itself.
        let (mut before, mut found) = (None, head.number);
        if head.timestamp < time {
            return Ok(head.number);
        }
        // How far back it is nobody knows, so the first look is at blocks each
        // twice as far as the last.
        let mut points: Vec<u64> = (0..u64::BITS)
            .map_while(|power| head.number.checked_sub(1 << power))
            .collect();
        while !points.is_empty() {
            let is_first = before.is_none();
            let mut failed = None;
            for (number, timestamp) in points.iter().zip(self.times(&points)) {
                match timestamp {
                    Ok(it) if it >= time => found = found.min(*number),
                    Ok(_) => before = before.max(Some(*number)),
                    Err(failure) => failed = Some(failure),
                }
            }
            // A node need not have the oldest blocks, when it has one that is
            // old enough.
            if let Some(failure) = failed.filter(|_| !is_first || before.is_none()) {
                return Err(failure);
            }
            let first = before.map_or(0, |it| it + 1);
            points = BlockRange {
                from: first,
                to: found,
            }
            .parts(found.saturating_sub(first).div_ceil(STEPS))
            .map(|part| part.from)
            .filter(|it| *it < found)
            .collect();
        }
        Ok(found)
    }

    /// When each of these blocks was, in one round trip.
    fn times(&self, numbers: &[u64]) -> Vec<Answer<u64>> {
        #[derive(Deserialize)]
        struct Said {
            timestamp: U64,
        }
        const METHOD: &str = "eth_getBlockByNumber";
        let calls = numbers.iter().map(|number| RpcCall {
            method: METHOD,
            params: json!([U64::from(*number), false]),
        });
        let said = self.send(&calls.collect::<Vec<_>>()).into_iter();
        said.map(|said| self.heard::<Said>(METHOD, said).map(|it| it.timestamp.to()))
            .collect()
    }

    /// What came of transactions that are in one of the last blocks, in one
    /// round trip. Who answers may not have that block yet. Some say then that
    /// it is too old, for they know of no newer one. So no archive is asked.
    pub fn receipts(&self, hashes: &[B256]) -> Vec<Answer<Receipt>> {
        const METHOD: &str = "eth_getTransactionReceipt";
        if hashes.is_empty() {
            return Vec::new();
        }
        let calls = hashes.iter().map(|hash| RpcCall {
            method: METHOD,
            params: json!([hash]),
        });
        let behind = |_: &RpcCall, said: &Said| match said {
            Ok(said) => said.get() == "null",
            Err(error) => Failure::of(METHOD, error) == Failure::TooOld,
        };
        let said = self.send_own(&calls.collect::<Vec<_>>(), behind);
        let one = |(hash, said): (&B256, _)| {
            let receipt: Receipt = self.heard(METHOD, said)?;
            match receipt.transaction_hash == *hash && receipt.has_its_own_logs() {
                true => Ok(receipt),
                false => Err(self.odd(METHOD, "it is not of that transaction")),
            }
        };
        hashes.iter().zip(said).map(one).collect()
    }

    /// Transactions that are in a block, each with what came of it, in one
    /// round trip. What is final is kept, so it is asked for once.
    pub fn mined(&self, hashes: &[B256]) -> Vec<Answer<Mined>> {
        let all = self.mined_where(hashes, |_| true).into_iter();
        all.map(|it| it?.ok_or_else(|| self.has_no_such(BY_HASH)))
            .collect()
    }

    /// That the node was asked for a transaction, and says that there is none.
    pub(crate) fn has_no_such(&self, method: &'static str) -> RpcFailure {
        self.odd(method, "it does not have that transaction")
    }

    /// The same for one who knows something of them already. What was kept and
    /// does not fit that is asked for again, and what is said now is kept in
    /// its place. None is for one that the node says there is none of.
    pub(crate) fn mined_where(
        &self,
        hashes: &[B256],
        fits: impl Fn(&Mined) -> bool,
    ) -> Vec<Answer<Option<Mined>>> {
        let mut all: BTreeMap<B256, Answer<Option<Mined>>> = BTreeMap::new();
        for hash in hashes {
            if let Some(mined) = self.kept_mined(*hash, &fits) {
                all.insert(*hash, Ok(Some(mined)));
            }
        }
        let mut open = hashes.to_vec();
        open.retain(|it| !all.contains_key(it));
        all.extend(open.iter().copied().zip(self.ask_mined(&open)));
        hashes.iter().map(|it| all[it].clone()).collect()
    }

    fn ask_mined(&self, hashes: &[B256]) -> Vec<Answer<Option<Mined>>> {
        if hashes.is_empty() {
            return Vec::new();
        }
        let of = |hash| {
            [BY_HASH, RECEIPT].map(|method| RpcCall {
                method,
                params: json!([hash]),
            })
        };
        let calls: Vec<RpcCall> = hashes.iter().flat_map(of).collect();
        let mut said = self.serve(&calls).into_iter();
        let mut next = || said.next().expect("each call has an answer");
        let one = |hash: &B256| {
            let (transaction, receipt) = (next(), next());
            if matches!(&transaction, Ok(it) if it.json.get() == "null") {
                return Ok(None);
            }
            let sent = self.heard_sent(*hash, transaction, receipt)?;
            // Nothing can change what is final.
            let of_receipt = sent.receipt.as_ref().map(|(it, _)| it.block_number);
            let of_sent = sent.transaction.0.place().map(|((block, _), _)| block);
            if let Some(block) = of_receipt.or(of_sent)
                && self.is_known_final(block.to())
            {
                self.keep_of(*hash, "transaction", &sent.transaction.1);
                if let Some((_, said)) = &sent.receipt {
                    self.keep_of(*hash, "receipt", said);
                }
            }
            Ok(Some(sent))
        };
        let sent: Vec<Answer<Option<HeardSent>>> = hashes.iter().map(one).collect();
        let without = sent.iter().filter_map(|it| match it {
            Ok(Some(it)) if it.receipt.is_none() => Some(&it.transaction.0),
            _ => None,
        });
        let without: Vec<&Transaction> = without.collect();
        let mut old: BTreeMap<B256, Receipt> = BTreeMap::new();
        let found = self.old_receipts(&without).into_iter().flatten();
        old.extend(found.map(|it| (it.transaction_hash, it)));
        let whole = |it: Answer<Option<HeardSent>>| {
            let Some(it) = it? else {
                return Ok(None);
            };
            let (transaction, receipt) = (it.transaction.0, it.receipt.map(|it| it.0));
            let receipt = receipt.or_else(|| old.remove(&transaction.hash));
            match receipt {
                Some(receipt) => Ok(Some(Mined {
                    transaction,
                    receipt,
                })),
                // It is in an old block, and what came of it is there no more.
                None if it.is_gone || self.is_old(&transaction) => Err(self.too_old(RECEIPT)),
                None => Err(self.odd(RECEIPT, "it does not have it")),
            }
        };
        sent.into_iter().map(whole).collect()
    }

    /// Reads what was said of a transaction and of its receipt, each held to the
    /// other. That the receipt is gone is no more and no less than that there
    /// is none: the transaction stays where the node said that it is.
    pub(super) fn heard_sent(
        &self,
        hash: B256,
        transaction: Result<Served, RpcError>,
        receipt: Result<Served, RpcError>,
    ) -> Answer<HeardSent> {
        let of_another =
            |other: B256| format!("asked of transaction {hash}, it answered of {other}");
        let said = transaction.map_err(|error| self.failed(BY_HASH, &error))?;
        let transaction: Transaction = self.read_as(BY_HASH, &said.json, "that transaction")?;
        if transaction.hash != hash {
            return Err(self.odd(BY_HASH, &of_another(transaction.hash)));
        }
        if !transaction.is_placed_or_not() {
            return Err(self.odd(BY_HASH, "it says a part of where that transaction is"));
        }
        let transaction = (transaction, said);
        let none = |is_gone| HeardSent {
            transaction: transaction.clone(),
            receipt: None,
            is_gone,
        };
        let said = match receipt.map_err(|error| self.failed(RECEIPT, &error)) {
            Err(failed) if failed.failure == Failure::TooOld => return Ok(none(true)),
            Ok(said) if said.json.get() == "null" => return Ok(none(false)),
            said => said?,
        };
        let receipt: Receipt = self.read_as(RECEIPT, &said.json, "that receipt")?;
        if receipt.transaction_hash != hash {
            return Err(self.odd(RECEIPT, &of_another(receipt.transaction_hash)));
        }
        if !receipt.is_of(&transaction.0) {
            return Err(self.odd(RECEIPT, "it is not of the block and the sender that it has"));
        }
        Ok(HeardSent {
            transaction,
            receipt: Some((receipt, said)),
            is_gone: false,
        })
    }

    /// What the archives have of transactions whose receipt the node does not
    /// have any more. Only one that is in a block has a receipt, and only the
    /// receipt of that very block is of it. The node was asked before: this and
    /// [`Rpc::kept_receipt`] are the only ways in for a receipt of an archive.
    pub(super) fn old_receipts(&self, of: &[&Transaction]) -> Vec<Option<Receipt>> {
        let kept = of.iter().filter_map(|it| {
            let (receipt, node) = self.kept_receipt(it)?;
            self.is_by(&node);
            Some(receipt)
        });
        let mut found: BTreeMap<B256, Receipt> = kept.map(|it| (it.transaction_hash, it)).collect();
        let is_open = |it: &&&Transaction| it.place().is_some() && !found.contains_key(&it.hash);
        let open: Vec<&Transaction> = of.iter().filter(is_open).copied().collect();
        if !open.is_empty() && self.has_archives() {
            let calls = open.iter().map(|sent| RpcCall {
                method: RECEIPT,
                params: json!([sent.hash]),
            });
            let calls: Vec<RpcCall> = calls.collect();
            let is_it = |call: &RpcCall, said: &RawValue| {
                let receipt = serde_json::from_str::<Receipt>(said.get());
                let sent = open.iter().find(|it| call.params[0] == json!(it.hash));
                let both = receipt.ok().zip(sent);
                both.is_some_and(|(receipt, sent)| receipt.is_of(sent))
            };
            let said = self.ask_archives(&calls, is_it);
            for (sent, said) in open.iter().zip(said) {
                let Some((Ok(json), by)) = said else {
                    continue;
                };
                let said = Served { json, by };
                let Ok(receipt) = serde_json::from_str::<Receipt>(said.json.get()) else {
                    continue;
                };
                if self.is_known_final(receipt.block_number.to()) {
                    self.keep_of(sent.hash, "receipt", &said);
                }
                found.insert(sent.hash, receipt);
            }
        }
        of.iter().map(|it| found.remove(&it.hash)).collect()
    }

    /// The newest block that the node says is final. It is asked once in a
    /// command, for a daemon that lives for hours would keep nothing newer. What
    /// it said before stands when it does not say: that stays final.
    pub(crate) fn finalized(&self) -> Option<u64> {
        if !self.asked_final.swap(true, Ordering::Relaxed) {
            // It is remembered with the head.
            let _ = self.head(BlockRef::Finalized);
        }
        *held(&self.last_final)
    }

    /// Whether what is said of a block is kept from one command to the next.
    pub(crate) fn keeps(&self) -> bool {
        self.cache().is_some()
    }

    pub(crate) fn is_known_final(&self, block: u64) -> bool {
        held(&self.last_final).is_some_and(|last| block <= last)
    }

    /// A transaction with its receipt, when both are kept and fit. It asks
    /// nobody: with one of them missing the node is asked first, as for any
    /// other.
    fn kept_mined(&self, hash: B256, fits: impl Fn(&Mined) -> bool) -> Option<Mined> {
        let (transaction, said_it) = self.kept_with_who(|it| it.own_of(hash, "transaction"))?;
        let (receipt, said_receipt) = self.kept_receipt(&transaction)?;
        let mined = Mined {
            transaction,
            receipt,
        };
        if !fits(&mined) {
            return None;
        }
        [said_it, said_receipt].iter().for_each(|it| self.is_by(it));
        Some(mined)
    }

    /// The receipt that is kept of a transaction in a block, by the word of the
    /// node or of an archive, and whose word it is.
    fn kept_receipt(&self, of: &Transaction) -> Option<(Receipt, String)> {
        of.place()?;
        self.kept_with_who(|it| {
            let receipt: Option<Receipt> = it.own_of(of.hash, "receipt");
            receipt.filter(|it| it.is_of(of))
        })
    }

    /// What is kept of a transaction by the word of this node, and of nobody
    /// behind it.
    fn own_of<T: DeserializeOwned>(&self, transaction: B256, part: &str) -> Option<T> {
        let said = self
            .cache()?
            .of_transaction(&self.node(), self.chain?, transaction, part)?;
        serde_json::from_str(said.get()).ok()
    }

    fn keep_of(&self, transaction: B256, part: &str, said: &Served) {
        let who = self.who(said.by);
        if let (Some(cache), Some(chain)) = (who.cache(), who.chain) {
            cache.keep_of_transaction(&who.node(), chain, transaction, part, &said.json);
        }
    }

    /// Whether a transaction is in a block that everybody who answers for the
    /// node has by now.
    fn is_old(&self, transaction: &Transaction) -> bool {
        let head = held(&self.head).map(|it| it.number);
        transaction.place().is_some_and(|((block, _), _)| {
            head.is_none_or(|head| block.to::<u64>() + RECENT < head)
        })
    }

    fn too_old(&self, method: &'static str) -> RpcFailure {
        RpcFailure {
            node: self.node(),
            method,
            failure: Failure::TooOld,
        }
    }

    /// What was found of an account's own transactions before, by who said it:
    /// the node, and each of its archives.
    pub(crate) fn pasts(&self, chain_id: u64, account: Address) -> Vec<(String, Past)> {
        let archives = self.archives.nodes().iter();
        let all = std::iter::once(self).chain(archives);
        let kept = all.filter_map(|it| {
            let past = it.cache()?.of_account(&it.node(), chain_id, account)?;
            Some((it.node(), past))
        });
        kept.collect()
    }

    /// Keeps what one of them said, which is all of a block that is final. It
    /// says whether that is there for the next one who asks.
    pub(crate) fn keep_past(
        &self,
        node: &str,
        chain_id: u64,
        account: Address,
        past: &Past,
    ) -> bool {
        self.cache()
            .is_some_and(|it| it.keep_of_account(node, chain_id, account, past))
    }

    /// Notes that something in the answer is by the word of one of the archives.
    pub(crate) fn is_by(&self, node: &str) {
        if self.archives.nodes().iter().any(|it| it.node() == node) {
            self.archives.note(node.into(), true);
        }
    }
}

/// Something with how it was served.
type As<T> = (T, Served);

/// A transaction and its receipt, which is of it.
pub(super) struct HeardSent {
    pub(super) transaction: As<Transaction>,
    /// None where the node has none.
    pub(super) receipt: Option<As<Receipt>>,
    /// Whether the node says that the receipt is gone.
    is_gone: bool,
}
