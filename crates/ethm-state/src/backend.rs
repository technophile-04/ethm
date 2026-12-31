//! The backend seam: raw bytes in, nothing trusted.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use alloy_primitives::{Address, B256, Bytes, U256};
use ethm_core::{BlockError, BlockInput, RawBlock, verify::Transactions};
use ethm_providers::EndpointError;

/// Which block to ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockId {
    /// The newest block the backend has.
    Latest,
    /// The newest block the backend says is final.
    Finalized,
    /// The block of this number on the backend's own chain.
    Number(u64),
    /// This block.
    Hash(B256),
}

/// One thing to ask for, among others in
/// [`fetch_batch`](StateBackend::fetch_batch).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    /// What [`header`](StateBackend::header) gives.
    Header(BlockId),
    /// What [`change_list`](StateBackend::change_list) gives.
    ChangeList(B256),
    /// What [`proof`](StateBackend::proof) gives.
    Proof {
        /// The account.
        account: Address,
        /// Slots of it.
        slots: Vec<U256>,
        /// The block whose end it is about.
        at: B256,
    },
    /// The code an account has at the end of a block, for a reader who will
    /// learn its hash from a proof in the same batch.
    Code {
        /// The account.
        holder: Address,
        /// The block.
        at: B256,
    },
}

/// A run of code at the end of a block, for a backend to say what it expects
/// that to read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expected {
    /// Who calls.
    pub from: Address,
    /// Whom. None makes a contract.
    pub to: Option<Address>,
    /// The ETH that is sent, in wei.
    pub value: U256,
    /// The calldata.
    pub data: Bytes,
}

/// Accounts, each with slots of it.
pub type Places = BTreeMap<Address, BTreeSet<U256>>;

/// What a backend can do, for `ethm daemon status` and for the caller that
/// decides what to keep.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// What it is, with no secret in it: the scheme and host of a URL.
    pub name: String,
    /// Whether its data comes over a network and is worth keeping on disk.
    pub live: bool,
}

/// One block as a backend served it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServedBlock {
    /// The header's RLP.
    pub header_rlp: Bytes,
    /// The `result` of `eth_getBlockAccessList`.
    pub change_list: Vec<u8>,
    /// The `transactions` of the full block.
    pub transactions: Vec<u8>,
    /// The `result` of `eth_getBlockReceipts`.
    pub receipts: Vec<u8>,
}

/// What the transactions of a block are and what they left behind, as a backend
/// served it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServedReceipts {
    /// The `transactions` of the full block.
    pub transactions: Vec<u8>,
    /// The `result` of `eth_getBlockReceipts`.
    pub receipts: Vec<u8>,
}

impl ServedBlock {
    /// Checks every part against the header, and the header against `hash`.
    pub fn check(
        &self,
        chain_id: u64,
        hash: B256,
    ) -> Result<(BlockInput, Transactions), BlockError> {
        RawBlock {
            chain_id,
            hash,
            header_rlp: &self.header_rlp,
            change_list: &self.change_list,
            transactions: &self.transactions,
            receipts: &self.receipts,
        }
        .check()
    }
}

/// Why a backend gave no answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    /// The backend answered that it does not have it.
    #[error("{0}")]
    NotFound(String),
    /// The backend keeps no state from so long ago, or takes longer to work
    /// it out than a reader waits. A node that keeps all state has it.
    #[error("{0}")]
    TooOld(String),
    /// The backend could not be reached, will not answer now, or gave an
    /// answer that is not one. Nothing follows from it about the chain.
    #[error("{endpoint}: {problem}")]
    Unreachable {
        /// The scheme and host asked. A URL's path and query can hold a key,
        /// so they are never here.
        endpoint: String,
        /// What went wrong.
        problem: String,
    },
    /// The backend gave a block that is not the one it says it is. Somebody
    /// changed a part of it, so nothing else of that answer can be used.
    #[error("{endpoint} contradicts itself: {problem}")]
    Contradiction {
        /// The scheme and host asked.
        endpoint: String,
        /// What does not agree.
        problem: String,
    },
}

impl BackendError {
    /// Whether the answer is only missing. A backend that contradicts itself
    /// did answer, and a check of that answer failed.
    pub fn is_missing(&self) -> bool {
        !matches!(self, Self::Contradiction { .. })
    }
}

impl From<EndpointError> for BackendError {
    fn from(error: EndpointError) -> Self {
        match error {
            EndpointError::NotFound(why) => Self::NotFound(why),
            EndpointError::TooOld(why) => Self::TooOld(why),
            EndpointError::Unreachable { endpoint, problem } => {
                Self::Unreachable { endpoint, problem }
            }
        }
    }
}

/// A source of chain data.
///
/// Every answer is the bytes as served. [`State`](crate::State) checks them,
/// and it asks by block hash wherever that is possible, so an answer is for
/// the block it is about to be checked against even while the chain moves.
pub trait StateBackend: Send + Sync {
    /// What this backend is.
    fn capabilities(&self) -> Capabilities;

    /// The hash of the newest block.
    fn head(&self) -> Result<B256, BackendError>;

    /// The RLP of a header.
    fn header(&self, id: BlockId) -> Result<Bytes, BackendError>;

    /// A block with its Change List, transactions and receipts.
    fn block(&self, hash: B256) -> Result<ServedBlock, BackendError>;

    /// The transactions and receipts of a block alone. Every header commits to
    /// those, and not every one to a Change List.
    fn receipts(&self, hash: B256) -> Result<ServedReceipts, BackendError> {
        let block = self.block(hash)?;
        Ok(ServedReceipts {
            transactions: block.transactions,
            receipts: block.receipts,
        })
    }

    /// The `result` of `eth_getBlockAccessList` alone. A block that changed
    /// nothing a reader asked about is not worth its transactions.
    fn change_list(&self, hash: B256) -> Result<Vec<u8>, BackendError> {
        Ok(self.block(hash)?.change_list)
    }

    /// The `result` of `eth_getProof` at the end of a block.
    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Result<Vec<u8>, BackendError>;

    /// The code with this hash, which `holder` has at the end of block `at`.
    fn code(&self, code_hash: B256, holder: Address, at: B256) -> Result<Bytes, BackendError>;

    /// The `result` of `eth_call` at the end of a block. Nothing can check
    /// it.
    fn call(&self, to: Address, data: &[u8], at: B256) -> Result<Bytes, BackendError>;

    /// The hash of the block a transaction is in. `None` says that the
    /// backend knows the transaction and has it in no block, which is more
    /// than not having it.
    fn block_of(&self, transaction: B256) -> Result<Option<B256>, BackendError>;

    /// Waits until the head is another block than `after`, for at most
    /// `wait`, and gives the head then.
    fn subscribe(&self, after: B256, wait: Duration) -> Result<B256, BackendError>;

    /// What each of these runs is expected to read when it starts at the end of
    /// a block, or `None` where nobody says.
    ///
    /// It says what to ask for first, and nothing else (ADR 0018). Nothing
    /// checks it, so no value and no Read Set is taken from it, and a run that
    /// reads more asks for that itself.
    fn access_hint(&self, runs: &[Expected], _at: B256) -> Vec<Option<Places>> {
        vec![None; runs.len()]
    }

    /// How long to wait for one request for old state, which some nodes can
    /// only answer by undoing every block since. `None` is as long as it
    /// takes.
    fn patience(&self) -> Option<Duration> {
        None
    }

    /// The answer to each of `wants`, in their order: the bytes the method
    /// for one of its kind gives, or why there are none.
    ///
    /// A backend that waits for each request answers them all in one. It is
    /// only faster, so a reader can ask for the same thing by itself after.
    /// With `patience`, nobody waits longer than that for a request, from when
    /// it is sent. State that did not come in time is
    /// [`TooOld`](BackendError::TooOld).
    fn fetch_batch(
        &self,
        wants: &[Want],
        patience: Option<Duration>,
    ) -> Vec<Result<Bytes, BackendError>> {
        // A backend with no patience to tell answers at once.
        let _ = patience;
        let one = |want: &Want| match want {
            Want::Header(id) => self.header(*id),
            Want::ChangeList(hash) => self.change_list(*hash).map(Bytes::from),
            Want::Proof { account, slots, at } => self.proof(*account, slots, *at).map(Bytes::from),
            // This backend may find code by its hash alone.
            Want::Code { holder, .. } => Err(BackendError::NotFound(format!(
                "the code of {holder} is only asked for by its hash"
            ))),
        };
        wants.iter().map(one).collect()
    }
}
