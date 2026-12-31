//! The only code that can mint a checked input.
//!
//! Every check hangs off a block hash the caller already trusts. [`header`]
//! binds a full header to that hash. [`change_list`], [`transactions`] and
//! [`receipts`] bind their bytes to the header, and [`account`] and
//! [`storage`] bind one account or one slot to a state root. Each function
//! hashes the bytes it was given before it decodes them, so bytes nothing
//! commits to are never parsed.

use alloc::vec::Vec;

use alloy_consensus::{ReceiptEnvelope, Transaction, TxEnvelope};
use alloy_eips::eip2718::{Decodable2718, Eip2718Error};
use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_rlp::Decodable;
use alloy_trie::{EMPTY_ROOT_HASH, KECCAK_EMPTY, Nibbles, TrieAccount, proof::verify_proof};

use crate::change_list::{ChangeList, ValueGrade};

/// A block header whose hash was checked against a trusted block hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    fields: alloy_consensus::Header,
    hash: B256,
}

impl Header {
    /// The block hash this header was checked against.
    pub fn hash(&self) -> B256 {
        self.hash
    }

    /// The block number.
    pub fn number(&self) -> u64 {
        self.fields.number
    }

    /// The hash of the block before this one. A checked header vouches for
    /// it, so a reader can walk back from one trusted block.
    pub fn parent_hash(&self) -> B256 {
        self.fields.parent_hash
    }

    /// The block time in seconds since the Unix epoch.
    pub fn timestamp(&self) -> u64 {
        self.fields.timestamp
    }

    /// The Change List commitment, or `None` when the block predates EIP-7928
    /// on its network.
    pub fn change_list_hash(&self) -> Option<B256> {
        self.fields.block_access_list_hash
    }

    /// The root of the state after the block, which [`account`] checks
    /// against.
    pub fn state_root(&self) -> B256 {
        self.fields.state_root
    }

    /// Every field of the header, all of them checked by the one hash. Code
    /// that runs in the block reads its time, fees and beneficiary from here.
    pub fn fields(&self) -> &alloy_consensus::Header {
        &self.fields
    }
}

/// What one transaction shows: who it calls and with what bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tx {
    /// `keccak256` of the transaction's EIP-2718 bytes.
    pub hash: B256,
    /// The account called, or `None` for a contract creation.
    pub to: Option<Address>,
    /// The calldata.
    pub input: Bytes,
    /// The chain the signature is bound to, when the transaction names one.
    pub chain_id: Option<u64>,
}

/// One event a transaction emitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Log {
    /// The account that emitted it.
    pub address: Address,
    /// The topics, the event signature first.
    pub topics: Vec<B256>,
    /// The unindexed data.
    pub data: Bytes,
}

/// What one transaction left behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    /// Whether the transaction succeeded.
    pub success: bool,
    /// The events it emitted, in order.
    pub logs: Vec<Log>,
}

/// A block's transactions, checked against the `transactionsRoot` of a
/// checked header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transactions {
    txs: Vec<Tx>,
    block: B256,
}

impl Transactions {
    /// The transactions in block order.
    pub fn txs(&self) -> &[Tx] {
        &self.txs
    }

    /// The hash of the block whose header commits to them.
    pub fn block(&self) -> B256 {
        self.block
    }
}

/// A block's receipts, checked against the `receiptsRoot` of a checked
/// header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipts {
    receipts: Vec<Receipt>,
    block: B256,
}

impl Receipts {
    /// The receipts in block order.
    pub fn receipts(&self) -> &[Receipt] {
        &self.receipts
    }

    /// The hash of the block whose header commits to them.
    pub fn block(&self) -> B256 {
        self.block
    }
}

/// What a node claims about one account, with the trie nodes that prove it.
/// The shape of `eth_getProof` without its storage part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountProof {
    /// The account.
    pub address: Address,
    /// The claimed nonce.
    pub nonce: u64,
    /// The claimed balance.
    pub balance: U256,
    /// The claimed root of the account's storage.
    pub storage_root: B256,
    /// The claimed `keccak256` of the account's code.
    pub code_hash: B256,
    /// The trie nodes from the state root down.
    pub proof: Vec<Bytes>,
}

/// What a node claims one storage slot holds, with the trie nodes that prove
/// it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageProof {
    /// The slot.
    pub slot: U256,
    /// The claimed value.
    pub value: U256,
    /// The trie nodes from the storage root down.
    pub proof: Vec<Bytes>,
}

/// An account as a state root commits to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountState {
    address: Address,
    nonce: u64,
    balance: U256,
    storage_root: B256,
    code_hash: B256,
    exists: bool,
}

impl AccountState {
    /// The account.
    pub fn address(&self) -> Address {
        self.address
    }

    /// The nonce.
    pub fn nonce(&self) -> u64 {
        self.nonce
    }

    /// The balance.
    pub fn balance(&self) -> U256 {
        self.balance
    }

    /// The root of the account's storage, which [`storage`] checks against.
    pub fn storage_root(&self) -> B256 {
        self.storage_root
    }

    /// `keccak256` of the account's code.
    pub fn code_hash(&self) -> B256 {
        self.code_hash
    }

    /// `false` when the proof shows the state holds no such account.
    pub fn exists(&self) -> bool {
        self.exists
    }
}

/// Why bytes were refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    /// The header bytes do not hash to the trusted block hash.
    #[error("header hashes to {computed}, the trusted block hash is {expected}")]
    HeaderHash {
        /// The block hash the caller trusts.
        expected: B256,
        /// `keccak256` of the bytes that were given.
        computed: B256,
    },
    /// The header matches its hash and still does not decode as a header.
    #[error("header does not decode: {0}")]
    MalformedHeader(alloy_rlp::Error),
    /// The header carries no Change List commitment, so no list can be checked
    /// against it. Use [`ChangeList::unverified`] for a pre-fork block.
    #[error("header has no change list commitment")]
    NotCommitted,
    /// The Change List bytes do not hash to the header's commitment.
    #[error("change list hashes to {computed}, the header commits to {expected}")]
    ChangeListHash {
        /// The commitment in the header.
        expected: B256,
        /// `keccak256` of the bytes that were given.
        computed: B256,
    },
    /// The Change List matches its commitment and still does not decode.
    #[error("change list does not decode: {0}")]
    MalformedChangeList(alloy_rlp::Error),
    /// The transactions do not build the header's `transactionsRoot`.
    #[error("transactions build the root {computed}, the header commits to {expected}")]
    TransactionsRoot {
        /// The root in the header.
        expected: B256,
        /// The root of the bytes that were given.
        computed: B256,
    },
    /// A transaction matches the root and still does not decode: its type is
    /// one this build does not know, or its bytes are not a transaction of
    /// that type.
    #[error("transaction {index} does not decode: {source}")]
    MalformedTransaction {
        /// The transaction's position in the block.
        index: usize,
        /// Why.
        source: alloy_rlp::Error,
    },
    /// The receipts do not build the header's `receiptsRoot`.
    #[error("receipts build the root {computed}, the header commits to {expected}")]
    ReceiptsRoot {
        /// The root in the header.
        expected: B256,
        /// The root of the bytes that were given.
        computed: B256,
    },
    /// A receipt matches the root and still does not decode.
    #[error("receipt {index} does not decode: {source}")]
    MalformedReceipt {
        /// The receipt's position in the block.
        index: usize,
        /// Why.
        source: alloy_rlp::Error,
    },
    /// The trie nodes do not prove the claim under the root.
    #[error("the proof does not show the claimed {0} under the root")]
    Proof(&'static str),
}

/// Checks a header's RLP against a block hash the caller trusts.
pub fn header(rlp: &[u8], trusted_hash: B256) -> Result<Header, VerifyError> {
    let computed = keccak256(rlp);
    if computed != trusted_hash {
        return Err(VerifyError::HeaderHash {
            expected: trusted_hash,
            computed,
        });
    }
    let mut rest = rlp;
    let fields =
        alloy_consensus::Header::decode(&mut rest).map_err(VerifyError::MalformedHeader)?;
    // A block hash is the hash of one header and nothing else.
    if !rest.is_empty() {
        return Err(VerifyError::MalformedHeader(
            alloy_rlp::Error::UnexpectedLength,
        ));
    }
    Ok(Header {
        fields,
        hash: computed,
    })
}

/// Checks a Change List's canonical RLP against the commitment in a checked
/// header. The result is graded [`ValueGrade::Chain`].
///
/// JSON from `eth_getBlockAccessList` becomes canonical RLP through
/// [`wire::change_list_rlp`](crate::wire::change_list_rlp).
pub fn change_list(rlp: &[u8], header: &Header) -> Result<ChangeList, VerifyError> {
    let expected = header.change_list_hash().ok_or(VerifyError::NotCommitted)?;
    let computed = keccak256(rlp);
    if computed != expected {
        return Err(VerifyError::ChangeListHash { expected, computed });
    }
    ChangeList::decode(rlp, ValueGrade::Chain).map_err(VerifyError::MalformedChangeList)
}

/// The root of the trie that maps each item's index to its bytes, which is
/// how a header commits to its transactions and receipts.
fn ordered_root(items: &[Bytes]) -> B256 {
    alloy_trie::root::ordered_trie_root_with_encoder(items, |item, out| out.extend_from_slice(item))
}

/// Why EIP-2718 bytes do not decode, as one kind of error. Bytes of a type
/// this build does not know are refused like any other bytes it cannot read.
fn undecodable(error: Eip2718Error) -> alloy_rlp::Error {
    match error {
        Eip2718Error::RlpError(source) => source,
        _ => alloy_rlp::Error::Custom("a type this build does not know"),
    }
}

/// Checks a block's transactions, as EIP-2718 bytes in block order, against
/// the `transactionsRoot` of a checked header.
///
/// A transaction this build cannot read is refused, as a receipt is: the
/// root covers its bytes, and a transaction read as one with no recipient
/// and no calldata would hide the keys it shows.
pub fn transactions(encoded: &[Bytes], header: &Header) -> Result<Transactions, VerifyError> {
    let computed = ordered_root(encoded);
    let expected = header.fields.transactions_root;
    if computed != expected {
        return Err(VerifyError::TransactionsRoot { expected, computed });
    }
    let txs = encoded
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let tx = TxEnvelope::decode_2718_exact(bytes).map_err(|error| {
                VerifyError::MalformedTransaction {
                    index,
                    source: undecodable(error),
                }
            })?;
            Ok(Tx {
                hash: keccak256(bytes),
                to: tx.to(),
                input: tx.input().clone(),
                chain_id: tx.chain_id(),
            })
        })
        .collect::<Result<_, VerifyError>>()?;
    Ok(Transactions {
        txs,
        block: header.hash,
    })
}

/// Checks a block's receipts, as EIP-2718 bytes in block order, against the
/// `receiptsRoot` of a checked header.
pub fn receipts(encoded: &[Bytes], header: &Header) -> Result<Receipts, VerifyError> {
    let computed = ordered_root(encoded);
    let expected = header.fields.receipts_root;
    if computed != expected {
        return Err(VerifyError::ReceiptsRoot { expected, computed });
    }
    let receipts = encoded
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let receipt = ReceiptEnvelope::decode_2718_exact(bytes).map_err(|error| {
                VerifyError::MalformedReceipt {
                    index,
                    source: undecodable(error),
                }
            })?;
            Ok(Receipt {
                success: receipt.status(),
                logs: receipt
                    .logs()
                    .iter()
                    .map(|log| Log {
                        address: log.address,
                        topics: log.topics().to_vec(),
                        data: log.data.data.clone(),
                    })
                    .collect(),
            })
        })
        .collect::<Result<_, VerifyError>>()?;
    Ok(Receipts {
        receipts,
        block: header.hash,
    })
}

/// Checks what a node claims about an account against a state root, such as
/// [`Header::state_root`].
///
/// A claim of an empty account passes with a proof that the state holds no
/// such account, and the result then says [`AccountState::exists`] is false.
pub fn account(proof: &AccountProof, state_root: B256) -> Result<AccountState, VerifyError> {
    let key = Nibbles::unpack(keccak256(proof.address));
    let claim = TrieAccount {
        nonce: proof.nonce,
        balance: proof.balance,
        storage_root: proof.storage_root,
        code_hash: proof.code_hash,
    };
    let state = |exists| AccountState {
        address: proof.address,
        nonce: proof.nonce,
        balance: proof.balance,
        storage_root: proof.storage_root,
        code_hash: proof.code_hash,
        exists,
    };
    if verify_proof(
        state_root,
        key,
        Some(alloy_rlp::encode(claim)),
        &proof.proof[..],
    )
    .is_ok()
    {
        return Ok(state(true));
    }
    // Nodes answer for a missing account with zeros or with the empty hashes.
    let empty_storage = proof.storage_root == EMPTY_ROOT_HASH || proof.storage_root.is_zero();
    let empty_code = proof.code_hash == KECCAK_EMPTY || proof.code_hash.is_zero();
    let empty = proof.nonce == 0 && proof.balance.is_zero() && empty_storage && empty_code;
    if empty && verify_proof(state_root, key, None, &proof.proof[..]).is_ok() {
        return Ok(AccountState {
            storage_root: EMPTY_ROOT_HASH,
            code_hash: KECCAK_EMPTY,
            ..state(false)
        });
    }
    Err(VerifyError::Proof("account"))
}

/// Checks what a node claims a storage slot holds against a storage root,
/// such as [`AccountState::storage_root`]. A value of zero is proved by
/// showing the slot is absent.
pub fn storage(proof: &StorageProof, storage_root: B256) -> Result<U256, VerifyError> {
    let key = Nibbles::unpack(keccak256(proof.slot.to_be_bytes::<32>()));
    let expected = (!proof.value.is_zero()).then(|| alloy_rlp::encode(proof.value));
    // A node shorter than a hash stands inside its parent, which shows it
    // already. Reth lists it once more, and `verify_proof` takes no such copy.
    // The root is never that short, for its keys are hashes.
    let is_inside = |node: &Bytes| node.len() < B256::len_bytes();
    let linked = proof.proof.iter().position(is_inside);
    let nodes = &proof.proof[..linked.unwrap_or(proof.proof.len())];
    verify_proof(storage_root, key, expected, nodes)
        .map(|()| proof.value)
        .map_err(|_| VerifyError::Proof("storage value"))
}
