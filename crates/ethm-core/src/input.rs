//! The one input `decode` takes, and the three ways to build it.
//!
//! The constructors are what makes the `chain` grade unforgeable:
//! [`BlockInput::checked`] takes only values that came out of
//! [`verify`](crate::verify), and nothing else sets
//! [`ValueGrade::Chain`] on an input.

use alloc::vec::Vec;

use alloy_primitives::{Address, B256, Bytes};

use crate::{
    change_list::{ChangeList, ValueGrade},
    verify::{Header, Log, Receipts, Transactions},
};

/// What one transaction shows to a key search: who it calls, with what
/// bytes, and what it logged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TxView {
    /// The account called, or `None` for a contract creation.
    pub to: Option<Address>,
    /// The calldata.
    pub input: Bytes,
    /// The events emitted, in order.
    pub logs: Vec<Log>,
}

/// Why checked parts do not make one block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
    /// The Change List was not checked against this header.
    #[error("the change list was not checked against this block's header")]
    ChangeListNotChecked,
    /// The transactions or receipts were checked against another header.
    #[error("the {0} were checked against another block")]
    OtherBlock(&'static str),
    /// The block has a different number of transactions and receipts.
    #[error("{transactions} transactions and {receipts} receipts")]
    Count {
        /// Transactions given.
        transactions: usize,
        /// Receipts given.
        receipts: usize,
    },
    /// A transaction is signed for another chain.
    #[error("a transaction is signed for chain {found}, the input says chain {expected}")]
    ChainId {
        /// The chain the caller named.
        expected: u64,
        /// The chain in the transaction.
        found: u64,
    },
}

/// One block's Change List with the transaction data a key search may use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockInput {
    chain_id: u64,
    number: u64,
    hash: B256,
    timestamp: u64,
    value: ValueGrade,
    change_list: ChangeList,
    txs: Vec<TxView>,
}

impl BlockInput {
    /// A block in which every part was checked against one header: the
    /// Change List against its commitment, the transactions and the receipts
    /// against their roots. Its values are graded [`ValueGrade::Chain`].
    ///
    /// The header commits to no chain id, so the caller names the chain, and
    /// a transaction signed for another one is refused.
    pub fn checked(
        chain_id: u64,
        header: &Header,
        change_list: ChangeList,
        transactions: &Transactions,
        receipts: &Receipts,
    ) -> Result<Self, InputError> {
        let committed = change_list.grade() == ValueGrade::Chain
            && header.change_list_hash() == Some(change_list.hash());
        if !committed {
            return Err(InputError::ChangeListNotChecked);
        }
        Self::build(
            chain_id,
            header,
            change_list,
            transactions,
            receipts,
            ValueGrade::Chain,
        )
    }

    /// A block whose Change List no header commits to, such as one a node
    /// recomputed for a block from before the fork. The transactions and
    /// receipts are still checked. Its values are graded
    /// [`ValueGrade::Unverified`], whatever list is passed.
    pub fn unverified(
        chain_id: u64,
        header: &Header,
        change_list: ChangeList,
        transactions: &Transactions,
        receipts: &Receipts,
    ) -> Result<Self, InputError> {
        Self::build(
            chain_id,
            header,
            change_list,
            transactions,
            receipts,
            ValueGrade::Unverified,
        )
    }

    /// A diff that is in no block, such as a wallet's own simulation of one
    /// transaction. Its coordinates are zero and its values are graded
    /// [`ValueGrade::Unverified`].
    pub fn simulated(chain_id: u64, change_list: ChangeList, txs: Vec<TxView>) -> Self {
        Self {
            chain_id,
            number: 0,
            hash: B256::ZERO,
            timestamp: 0,
            value: ValueGrade::Unverified,
            change_list,
            txs,
        }
    }

    fn build(
        chain_id: u64,
        header: &Header,
        change_list: ChangeList,
        transactions: &Transactions,
        receipts: &Receipts,
        value: ValueGrade,
    ) -> Result<Self, InputError> {
        if transactions.block() != header.hash() {
            return Err(InputError::OtherBlock("transactions"));
        }
        if receipts.block() != header.hash() {
            return Err(InputError::OtherBlock("receipts"));
        }
        let (txs, receipts) = (transactions.txs(), receipts.receipts());
        if txs.len() != receipts.len() {
            return Err(InputError::Count {
                transactions: txs.len(),
                receipts: receipts.len(),
            });
        }
        if let Some(found) = txs
            .iter()
            .filter_map(|tx| tx.chain_id)
            .find(|found| *found != chain_id)
        {
            return Err(InputError::ChainId {
                expected: chain_id,
                found,
            });
        }
        Ok(Self {
            chain_id,
            number: header.number(),
            hash: header.hash(),
            timestamp: header.timestamp(),
            value,
            change_list,
            txs: txs
                .iter()
                .zip(receipts)
                .map(|(tx, receipt)| TxView {
                    to: tx.to,
                    input: tx.input.clone(),
                    logs: receipt.logs.clone(),
                })
                .collect(),
        })
    }

    /// The chain.
    pub fn chain_id(&self) -> u64 {
        self.chain_id
    }

    /// The block number.
    pub fn number(&self) -> u64 {
        self.number
    }

    /// The block hash.
    pub fn hash(&self) -> B256 {
        self.hash
    }

    /// The block time in seconds since the Unix epoch.
    pub fn timestamp(&self) -> u64 {
        self.timestamp
    }

    /// What backs the values.
    pub fn value(&self) -> ValueGrade {
        self.value
    }

    /// The Change List.
    pub fn change_list(&self) -> &ChangeList {
        &self.change_list
    }

    /// What each transaction shows, in block order. The transaction at
    /// position `n` has block access index `n + 1`.
    pub fn txs(&self) -> &[TxView] {
        &self.txs
    }
}
