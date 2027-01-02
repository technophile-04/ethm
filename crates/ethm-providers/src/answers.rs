//! What a node says of blocks, receipts and logs, as types.
//!
//! A chain can have fields that no other chain has. They are skipped, and what
//! only some chains have is an [`Option`].

use alloy_primitives::{Address, B256, Bytes, U64, U256};
use serde::{Deserialize, Deserializer, Serialize};

use crate::rpc::{AccessEntry, Head};

/// Which block a question is about, before anyone looked it up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockRef {
    /// The newest one the node has.
    Latest,
    /// The newest one that is final.
    Finalized,
    /// The one with this number.
    Number(u64),
    /// The one with this hash.
    Hash(B256),
    /// One that was looked up.
    At(Pinned),
}

/// One block that everything a command asks is asked at. It always has a
/// hash, so no two questions can be about two blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Pinned {
    /// Its number.
    pub number: u64,
    /// Its hash.
    pub hash: B256,
}

/// Blocks from one to another, both included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockRange {
    /// The first.
    pub from: u64,
    /// The last.
    pub to: u64,
}

impl BlockRange {
    /// How many blocks there are in it.
    pub fn blocks(self) -> u64 {
        self.parts_of(1)
    }

    /// How many parts of at most `width` blocks there are in it. One less than
    /// all blocks there can be is the most that is counted.
    pub(crate) fn parts_of(self, width: u64) -> u64 {
        let after_first = self.to.checked_sub(self.from);
        after_first.map_or(0, |more| (more / width.max(1)).saturating_add(1))
    }

    /// Itself in parts of at most `width` blocks, in order.
    pub(crate) fn parts(self, width: u64) -> impl Iterator<Item = Self> {
        let width = width.max(1);
        (0..self.parts_of(width)).map(move |part| {
            let from = self.from + part * width;
            let to = from.saturating_add(width - 1).min(self.to);
            Self { from, to }
        })
    }
}

/// A block with its transactions.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    /// Its number.
    #[serde(deserialize_with = "quantity")]
    pub number: u64,
    /// Its hash.
    pub hash: B256,
    /// The hash of the one before.
    pub parent_hash: B256,
    /// Its time in seconds.
    #[serde(deserialize_with = "quantity")]
    pub timestamp: u64,
    /// The gas its transactions used.
    #[serde(deserialize_with = "quantity")]
    pub gas_used: u64,
    /// The gas there was room for.
    #[serde(deserialize_with = "quantity")]
    pub gas_limit: u64,
    /// The price of gas that is burned.
    #[serde(default)]
    pub base_fee_per_gas: Option<U256>,
    /// The hash of its Change List, on a chain that commits to one.
    #[serde(default)]
    pub block_access_list_hash: Option<B256>,
    /// Who gets the fees.
    #[serde(rename = "miner")]
    pub beneficiary: Address,
    /// Its random number.
    #[serde(default)]
    pub mix_hash: B256,
    /// What the price of a blob is reckoned from.
    #[serde(default)]
    pub excess_blob_gas: Option<U64>,
    /// Its transactions in order.
    pub transactions: Vec<Transaction>,
}

impl Block {
    /// Whether a receipt is of the transaction at its place in this block. One
    /// of another block says what came of it there.
    pub fn has(&self, receipt: &Receipt) -> bool {
        let place = usize::try_from(receipt.transaction_index).ok();
        let there = place.and_then(|it| self.transactions.get(it));
        receipt.block_hash == self.hash
            && receipt.block_number == self.number
            && there.is_some_and(|it| it.hash == receipt.transaction_hash)
    }

    /// Its head.
    pub fn head(&self) -> Head {
        Head {
            number: self.number,
            hash: self.hash,
            parent_hash: self.parent_hash,
            timestamp: self.timestamp,
            has_change_list: self.block_access_list_hash.is_some(),
            gas_limit: self.gas_limit,
            base_fee: self.base_fee_per_gas.map(|it| it.saturating_to()),
            beneficiary: self.beneficiary,
            mix_hash: self.mix_hash,
            excess_blob_gas: self.excess_blob_gas.map(|it| it.to()),
        }
    }
}

/// A transaction.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transaction {
    /// Its hash.
    pub hash: B256,
    /// Who sent it.
    pub from: Address,
    /// Whom it calls. None when it makes a contract.
    #[serde(default)]
    pub to: Option<Address>,
    /// What it sends, in wei.
    pub value: U256,
    /// What it calls with.
    pub input: Bytes,
    /// The gas it may use.
    #[serde(deserialize_with = "quantity")]
    pub gas: u64,
    /// Which one of its sender it is.
    #[serde(deserialize_with = "quantity")]
    pub nonce: u64,
    /// Its type of EIP-2718, when the node says one.
    #[serde(rename = "type", default)]
    pub kind: Option<U64>,
    /// What it paid for each unit of gas in its block, in wei.
    #[serde(default)]
    pub gas_price: Option<U256>,
    /// What it said that it would read.
    #[serde(default)]
    pub access_list: Option<Vec<AccessEntry>>,
    /// The accounts that take the code of another one with it (EIP-7702).
    #[serde(default)]
    pub authorization_list: Option<Vec<Authorization>>,
    /// The number of its block. None while it is in none.
    #[serde(default)]
    pub block_number: Option<U64>,
    /// The hash of its block.
    #[serde(default)]
    pub block_hash: Option<B256>,
    /// Its place in that block.
    #[serde(default)]
    pub transaction_index: Option<U64>,
}

impl Transaction {
    /// Whether it names its block by number and hash and its place there, or
    /// none of them. One that leaves out a part is in no block that anybody
    /// could look at, and that is not being in none.
    pub(crate) fn is_placed_or_not(&self) -> bool {
        let has = [
            self.block_number.is_some(),
            self.block_hash.is_some(),
            self.transaction_index.is_some(),
        ];
        has == [has[0]; 3]
    }

    /// The number and the hash of its block, and its place there. None while it
    /// is in none.
    pub(crate) fn place(&self) -> Option<((U64, B256), U64)> {
        let block = (self.block_number?, self.block_hash?);
        Some((block, self.transaction_index?))
    }
}

/// What an account signed to run the code of another one (EIP-7702). Who
/// signed is in the signature alone.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Authorization {
    /// The chain it holds on. Zero is every chain.
    pub chain_id: U256,
    /// Whose code to run. The zero address takes it away again.
    pub address: Address,
    /// The nonce that the account has to have.
    #[serde(deserialize_with = "quantity")]
    pub nonce: u64,
    /// The parity of the signature. Some nodes call it `v`.
    #[serde(alias = "v")]
    pub y_parity: U256,
    /// The first half of the signature.
    pub r: U256,
    /// The second half.
    pub s: U256,
}

/// What came of a transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    /// The transaction's hash.
    pub transaction_hash: B256,
    /// Its place in the block.
    pub transaction_index: U64,
    /// The block's number.
    pub block_number: U64,
    /// The block's hash.
    pub block_hash: B256,
    /// Who sent it.
    pub from: Address,
    /// Whom it called.
    #[serde(default)]
    pub to: Option<Address>,
    /// The contract it made.
    #[serde(default)]
    pub contract_address: Option<Address>,
    /// One when it succeeded and zero when it reverted. Blocks from before
    /// 2017 do not say.
    #[serde(default)]
    pub status: Option<U64>,
    /// The gas it used.
    pub gas_used: U256,
    /// What it paid for each.
    #[serde(default)]
    pub effective_gas_price: Option<U256>,
    /// What it emitted.
    pub logs: Vec<Log>,
}

impl Receipt {
    /// Whether the transaction succeeded. None when the receipt does not say
    /// one or the other.
    pub fn succeeded(&self) -> Option<bool> {
        match self.status?.to::<u64>() {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    /// Whether it is that of this transaction: of its hash and its sender, and
    /// of the very place that it says to be in.
    pub(crate) fn is_of(&self, sent: &Transaction) -> bool {
        let place = ((self.block_number, self.block_hash), self.transaction_index);
        self.transaction_hash == sent.hash
            && self.from == sent.from
            && sent.place().is_none_or(|it| it == place)
            && self.has_its_own_logs()
    }

    /// Whether its logs can be its own: each names its transaction and its
    /// block, and one that reverted has none.
    pub(crate) fn has_its_own_logs(&self) -> bool {
        let is_its = |log: &Log| {
            log.transaction_hash == self.transaction_hash
                && log.block_hash == self.block_hash
                && log.block_number == self.block_number
                && !log.removed
        };
        self.logs.iter().all(is_its) && (self.logs.is_empty() || self.succeeded() != Some(false))
    }
}

/// A transaction that is in a block, with what came of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mined {
    /// The transaction.
    pub transaction: Transaction,
    /// What came of it.
    pub receipt: Receipt,
}

/// One log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Log {
    /// The contract that emitted it.
    pub address: Address,
    /// Its topics. The first one names the event, unless it is anonymous.
    pub topics: Vec<B256>,
    /// The rest of it.
    pub data: Bytes,
    /// The block's number.
    pub block_number: U64,
    /// The block's hash.
    pub block_hash: B256,
    /// The transaction's hash.
    pub transaction_hash: B256,
    /// The transaction's place in the block.
    pub transaction_index: U64,
    /// Its own place in the block.
    pub log_index: U64,
    /// Whether its block is no longer on the chain. A node says so of one that
    /// it gave before, and it is no part of any answer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub removed: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde gives a reference
fn is_false(it: &bool) -> bool {
    !it
}

pub(crate) fn quantity<'de, D: Deserializer<'de>>(from: D) -> Result<u64, D::Error> {
    U64::deserialize(from).map(|quantity| quantity.to())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_blocks_there_can_be_are_counted_too() {
        const LAST: u64 = u64::MAX;
        for (from, to, blocks) in [
            (LAST, LAST, 1),
            (LAST - 1, LAST, 2),
            (5, 4, 0),
            (0, LAST, LAST),
        ] {
            assert_eq!(BlockRange { from, to }.blocks(), blocks);
        }
        let whole = BlockRange { from: 0, to: LAST };
        for width in [LAST, 1 << 63] {
            let parts: Vec<_> = whole.parts(width).collect();
            assert_eq!(parts.len(), 2);
            assert_eq!((parts[0].from, parts[1].to), (0, LAST));
            assert_eq!(parts[0].to + 1, parts[1].from);
        }
        assert_eq!(BlockRange { from: 5, to: 4 }.parts(1).count(), 0);
    }
}
