//! Transactions that are looked for by their sender or their hash.

use alloy_primitives::{Address, B256, U64};
use serde::Deserialize;
use serde_json::json;

use super::{Answer, Head, Rpc, RpcCall, Said};
use crate::{
    answers::{Block, BlockRange, Mined, Receipt, Transaction},
    failure::Failure,
};

/// How many blocks to look at in one round trip of a search.
const STEPS: u64 = 20;

impl Rpc {
    /// How many transactions an account had sent by the end of each of these
    /// blocks, in one round trip.
    ///
    /// These name their block by its number, because only the number is known
    /// of a block that nobody looked at yet. So they only say where to look:
    /// what is found there names its sender and its nonce itself.
    pub(crate) fn nonces(&self, account: Address, blocks: &[u64]) -> Vec<Answer<u64>> {
        const METHOD: &str = "eth_getTransactionCount";
        let calls = blocks.iter().map(|number| RpcCall {
            method: METHOD,
            params: json!([account, U64::from(*number)]),
        });
        let said = self.send(calls.collect()).into_iter();
        said.map(|said| self.heard::<U64>(METHOD, said).map(|nonce| nonce.to()))
            .collect()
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
    /// round trip.
    pub fn mined(&self, hashes: &[B256]) -> Vec<Answer<Mined>> {
        const BY_HASH: &str = "eth_getTransactionByHash";
        const RECEIPT: &str = "eth_getTransactionReceipt";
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
        let one = |hash: &B256| {
            let (transaction, receipt) = (next(), next());
            let transaction: Transaction = self.heard(BY_HASH, transaction)?;
            let receipt: Receipt = self.heard(RECEIPT, receipt)?;
            if transaction.hash != *hash
                || receipt.transaction_hash != *hash
                || receipt.from != transaction.from
                || !receipt.has_its_own_logs()
            {
                return Err(self.odd(RECEIPT, "it is not of that transaction"));
            }
            Ok(Mined {
                transaction,
                receipt,
            })
        };
        hashes.iter().map(one).collect()
    }
}
