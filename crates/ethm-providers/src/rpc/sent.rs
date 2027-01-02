//! Transactions that are looked for by their sender or their hash.

use std::collections::BTreeMap;

use alloy_primitives::{Address, B256, U64};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{json, value::RawValue};

use super::{Answer, Head, Rpc, RpcCall, Said, held, is_behind};
use crate::{
    answers::{Block, BlockRange, BlockRef, Mined, Receipt, Transaction},
    cache::Past,
    failure::{Failure, RpcFailure},
};

const BY_HASH: &str = "eth_getTransactionByHash";
const RECEIPT: &str = "eth_getTransactionReceipt";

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
        // The node was seen to have no state from so long ago, so it would only
        // say that again.
        let (old, new): (Vec<u64>, Vec<u64>) =
            blocks.iter().partition(|it| self.archives.has_gone(**it));
        let head = *held(&self.head);
        let behind =
            |call: &RpcCall, said: &Said| head.is_some_and(|head| is_behind(call, said, head));
        let mut said = self.ask_archives(&old.iter().map(call).collect::<Vec<_>>(), |_, _| true);
        said.extend(match new.is_empty() {
            true => Vec::new(),
            false => self.send_by(&new.iter().map(call).collect::<Vec<_>>(), behind),
        });
        let mut all = BTreeMap::new();
        for (at, (number, (said, by))) in old.iter().chain(&new).zip(said).enumerate() {
            if by.is_some() {
                self.archives.is_gone(*number);
            }
            // None of the archives had it, and the node does not either.
            let said = match at < old.len() && by.is_none() {
                true => Err(self.too_old(METHOD)),
                false => self.heard::<U64>(METHOD, said).map(|nonce| nonce.to()),
            };
            all.insert(*number, (said, self.who(by).node()));
        }
        let one = |number: &u64| all[number].clone();
        blocks.iter().map(one).collect()
    }

    /// Blocks with their transactions, in one round trip.
    pub fn blocks(&self, numbers: &[u64]) -> Vec<Answer<Block>> {
        const METHOD: &str = "eth_getBlockByNumber";
        let calls = numbers.iter().map(|number| RpcCall {
            method: METHOD,
            params: json!([U64::from(*number), true]),
        });
        let said = self.send(calls.collect()).into_iter();
        said.map(|said| self.heard(METHOD, said)).collect()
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
        let said = self.send(calls.collect()).into_iter();
        said.map(|said| self.heard::<Said>(METHOD, said).map(|it| it.timestamp.to()))
            .collect()
    }

    /// What came of transactions that are in one of the last blocks, in one
    /// round trip. Who answers may not have that block yet. Some say then that
    /// it is too old, for they know of no newer one.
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
        let said = self.send_while(calls.collect(), behind).into_iter();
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
        let mut all: BTreeMap<B256, Answer<Mined>> = BTreeMap::new();
        for hash in hashes {
            if let Some(mined) = self.kept_mined(*hash) {
                all.insert(*hash, Ok(mined));
            }
        }
        let mut open = hashes.to_vec();
        open.retain(|it| !all.contains_key(it));
        all.extend(open.iter().copied().zip(self.ask_mined(&open)));
        hashes.iter().map(|it| all[it].clone()).collect()
    }

    fn ask_mined(&self, hashes: &[B256]) -> Vec<Answer<Mined>> {
        if hashes.is_empty() {
            return Vec::new();
        }
        let of = |hash| {
            [BY_HASH, RECEIPT].map(|method| RpcCall {
                method,
                params: json!([hash]),
            })
        };
        let mut said = self.send(hashes.iter().flat_map(of).collect()).into_iter();
        let mut next = || said.next().expect("each call has an answer");
        let one = |hash: &B256| -> Answer<(Transaction, Option<Receipt>)> {
            let (transaction, receipt) = (next(), next());
            let sent = self.heard_sent(*hash, transaction, receipt)?;
            if let (sent, None) = &sent
                && let Some(((block, _), _)) = sent.0.place()
                && self.is_known_final(block.to())
            {
                self.keep_of(*hash, "transaction", &sent.1);
            }
            if let (sent, Some((receipt, said))) = &sent {
                let is_its = receipt.transaction_hash == *hash
                    && receipt.from == sent.0.from
                    && receipt.has_its_own_logs();
                if !is_its {
                    return Err(self.odd(RECEIPT, "it is not of that transaction"));
                }
                self.keep_final(receipt.block_number.to(), *hash, &sent.1, said);
            }
            let ((transaction, _), receipt) = sent;
            Ok((transaction, receipt.map(|it| it.0)))
        };
        let sent: Vec<Answer<(Transaction, Option<Receipt>)>> = hashes.iter().map(one).collect();
        let without = sent.iter().filter_map(|it| match it {
            Ok((transaction, None)) => Some(transaction),
            _ => None,
        });
        let without: Vec<&Transaction> = without.collect();
        let mut old: BTreeMap<B256, Receipt> = BTreeMap::new();
        let found = self.old_receipts(&without).into_iter().flatten();
        old.extend(found.map(|it| (it.transaction_hash, it)));
        let whole = |it: Answer<(Transaction, Option<Receipt>)>| {
            let (transaction, receipt) = it?;
            let receipt = receipt.or_else(|| old.remove(&transaction.hash));
            match receipt {
                Some(receipt) => Ok(Mined {
                    transaction,
                    receipt,
                }),
                // It is in an old block, and what came of it is there no more.
                None if self.is_old(&transaction) => Err(self.too_old(RECEIPT)),
                None => Err(self.odd(RECEIPT, "it does not have it")),
            }
        };
        sent.into_iter().map(whole).collect()
    }

    /// A transaction and its receipt as they were served, and read. There is no
    /// receipt where the node has none.
    fn heard_sent(
        &self,
        hash: B256,
        transaction: Said,
        receipt: Said,
    ) -> Answer<(As<Transaction>, Option<As<Receipt>>)> {
        let said = transaction.map_err(|error| self.failed(BY_HASH, &error))?;
        let transaction: Transaction = self.read_as(BY_HASH, &said, "it")?;
        if transaction.hash != hash {
            return Err(self.odd(RECEIPT, "it is not of that transaction"));
        }
        let of_receipt = receipt.map_err(|error| self.failed(RECEIPT, &error))?;
        let receipt = match of_receipt.get() {
            "null" => None,
            _ => Some((self.read_as(RECEIPT, &of_receipt, "it")?, of_receipt)),
        };
        Ok(((transaction, said), receipt))
    }

    /// What the archives have of transactions whose receipt the node does not
    /// have any more. Only one that is in a block has a receipt, and only the
    /// receipt of that very block is of it.
    pub(super) fn old_receipts(&self, of: &[&Transaction]) -> Vec<Option<Receipt>> {
        let is_its = |sent: &Transaction, receipt: &Receipt| {
            let place = (
                (receipt.block_number, receipt.block_hash),
                receipt.transaction_index,
            );
            receipt.transaction_hash == sent.hash
                && receipt.from == sent.from
                && sent.place() == Some(place)
                && receipt.has_its_own_logs()
        };
        let mut found: BTreeMap<B256, Receipt> = BTreeMap::new();
        for sent in of {
            for archive in self.archives.nodes() {
                let kept: Option<Receipt> = archive.kept_of(sent.hash, "receipt");
                if let Some(receipt) = kept.filter(|it| is_its(sent, it)) {
                    self.archives.note(archive.node(), true);
                    found.insert(sent.hash, receipt);
                    break;
                }
            }
        }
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
                both.is_some_and(|(receipt, sent)| is_its(sent, &receipt))
            };
            let said = self.ask_archives(&calls, is_it);
            for (sent, (said, by)) in open.iter().zip(said) {
                let (Some(_), Ok(said)) = (by, said) else {
                    continue;
                };
                let Ok(receipt) = serde_json::from_str::<Receipt>(said.get()) else {
                    continue;
                };
                if self.is_known_final(receipt.block_number.to()) {
                    self.who(by).keep_of(sent.hash, "receipt", &said);
                }
                found.insert(sent.hash, receipt);
            }
        }
        of.iter().map(|it| found.remove(&it.hash)).collect()
    }

    /// The newest block that the node says is final. It is asked once.
    pub(crate) fn finalized(&self) -> Option<u64> {
        let known = *held(&self.last_final);
        known.or_else(|| Some(self.head(BlockRef::Finalized).ok()?.number))
    }

    /// Whether what is said of a block is kept from one command to the next.
    pub(crate) fn keeps(&self) -> bool {
        self.cache().is_some()
    }

    pub(crate) fn is_known_final(&self, block: u64) -> bool {
        held(&self.last_final).is_some_and(|last| block <= last)
    }

    /// Keeps a transaction and its receipt when nothing can change them.
    fn keep_final(&self, block: u64, hash: B256, transaction: &RawValue, receipt: &RawValue) {
        if self.is_known_final(block) {
            self.keep_of(hash, "transaction", transaction);
            self.keep_of(hash, "receipt", receipt);
        }
    }

    fn kept_mined(&self, hash: B256) -> Option<Mined> {
        let transaction: Transaction = self.kept_of(hash, "transaction")?;
        let own: Option<Receipt> = self.kept_of(hash, "receipt");
        let receipt = own.or_else(|| self.old_receipts(&[&transaction]).pop()?)?;
        Some(Mined {
            transaction,
            receipt,
        })
    }

    fn kept_of<T: DeserializeOwned>(&self, transaction: B256, part: &str) -> Option<T> {
        let said = self
            .cache()?
            .of_transaction(&self.node(), transaction, part)?;
        serde_json::from_str(said.get()).ok()
    }

    fn keep_of(&self, transaction: B256, part: &str, said: &RawValue) {
        if let Some(cache) = self.cache() {
            cache.keep_of_transaction(&self.node(), transaction, part, said);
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

    /// Keeps what one of them said, which is all of a block that is final.
    pub(crate) fn keep_past(&self, node: &str, chain_id: u64, account: Address, past: &Past) {
        if let Some(cache) = self.cache() {
            cache.keep_of_account(node, chain_id, account, past);
        }
    }

    /// Notes that something in the answer is by the word of one of the archives.
    pub(crate) fn is_by(&self, node: &str) {
        if self.archives.nodes().iter().any(|it| it.node() == node) {
            self.archives.note(node.into(), true);
        }
    }
}

/// Something with how it was served.
type As<T> = (T, Box<RawValue>);
