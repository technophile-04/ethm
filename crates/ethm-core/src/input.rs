//! The one input a block is decoded from, and how it is built.
//!
//! [`RawBlock::check`] is the whole way from what a node served to a
//! [`BlockInput`]. The constructors are what makes the `chain` grade
//! unforgeable: [`BlockInput::new`] takes only values that came out of
//! [`verify`], and nothing else sets [`ValueGrade::Chain`] on an input.

use alloc::vec::Vec;

use alloy_primitives::{Address, B256, Bytes};

use crate::{
    change_list::{ChangeList, ValueGrade},
    verify::{self, Header, Log, Receipts, Transactions, VerifyError},
    wire::{self, WireError},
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

/// Why what a node served is not a block to decode.
#[derive(Debug, thiserror::Error)]
pub enum BlockError {
    /// A part is not in any shape a client serves.
    #[error(transparent)]
    Wire(#[from] WireError),
    /// A Change List no header commits to is not one.
    #[error("the change list is not RLP: {0}")]
    ChangeList(alloy_rlp::Error),
    /// A part does not match the header.
    #[error(transparent)]
    Verify(#[from] VerifyError),
    /// The parts match the header and do not make one block.
    #[error(transparent)]
    Input(#[from] InputError),
}

/// One block as a node served it. Nothing in it is trusted but the hash.
#[derive(Clone, Copy, Debug)]
pub struct RawBlock<'a> {
    /// The chain the caller asked.
    pub chain_id: u64,
    /// The block hash the caller already trusts.
    pub hash: B256,
    /// The header's RLP.
    pub header_rlp: &'a [u8],
    /// The `result` of `eth_getBlockAccessList`, in any client's shape.
    pub change_list: &'a [u8],
    /// The `transactions` of the full block.
    pub transactions: &'a [u8],
    /// The `result` of `eth_getBlockReceipts`.
    pub receipts: &'a [u8],
}

impl RawBlock<'_> {
    /// Checks the header against the hash and every part against the header,
    /// and gives the block to decode with its transactions.
    pub fn check(&self) -> Result<(BlockInput, Transactions), BlockError> {
        let header = verify::header(self.header_rlp, self.hash)?;
        let transactions =
            verify::transactions(&wire::transactions_2718(self.transactions)?, &header)?;
        let receipts = verify::receipts(&wire::receipts_2718(self.receipts)?, &header)?;
        let rlp = wire::change_list_rlp(self.change_list)?;
        let change_list = match header.change_list_hash() {
            Some(_) => verify::change_list(&rlp, &header)?,
            None => ChangeList::unverified(&rlp).map_err(BlockError::ChangeList)?,
        };
        let input = BlockInput::new(
            self.chain_id,
            &header,
            change_list,
            &transactions,
            &receipts,
        )?;
        Ok((input, transactions))
    }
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
    /// A block whose parts were checked against one header.
    ///
    /// The header decides the grade. When it commits to a Change List, only a
    /// list that passed [`verify::change_list`] against it is taken, and the
    /// values are graded [`ValueGrade::Chain`]. When it commits to none, as
    /// before the fork, the list is what a node says and the values are
    /// graded [`ValueGrade::Unverified`], whatever the list claims.
    ///
    /// The header commits to no chain id, so the caller names the chain, and
    /// a transaction signed for another one is refused.
    ///
    /// [`verify::change_list`]: crate::verify::change_list
    pub fn new(
        chain_id: u64,
        header: &Header,
        change_list: ChangeList,
        transactions: &Transactions,
        receipts: &Receipts,
    ) -> Result<Self, InputError> {
        let value = match header.change_list_hash() {
            None => ValueGrade::Unverified,
            Some(committed)
                if change_list.grade() == ValueGrade::Chain && change_list.hash() == committed =>
            {
                ValueGrade::Chain
            }
            Some(_) => return Err(InputError::ChangeListNotChecked),
        };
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

    /// The same block for a caller who does not trust its hash, such as one
    /// that has only a node's word for it. Every part still matches the
    /// header, and no value is graded [`ValueGrade::Chain`]. There is no way
    /// back.
    #[must_use]
    pub fn untrusted(self) -> Self {
        Self {
            value: ValueGrade::Unverified,
            ..self
        }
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
