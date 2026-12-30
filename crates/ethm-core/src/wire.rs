//! Client wire shapes, normalised to canonical bytes.
//!
//! Execution clients answer `eth_getBlockAccessList` in different JSON shapes:
//! Geth uses its own field names with short hex, Nethermind and Besu use the
//! execution-apis names with 32-byte padded keys, and reth uses those names
//! with short hex. The header commits to none of them. It commits to the RLP
//! list with minimal integers, which is what this module produces.

use alloc::vec::Vec;

use alloy_consensus::{ReceiptEnvelope, TxEnvelope};
use alloy_eip7928::AccountChanges;
use alloy_eips::eip2718::Encodable2718;
use alloy_primitives::{Address, B256, Bytes, U64, U256};

use crate::verify::{AccountProof, StorageProof};

/// JSON that is not in any shape a client serves for what was asked.
#[derive(Debug, thiserror::Error)]
#[error("not what a client serves here: {0}")]
pub struct WireError(#[from] serde_json::Error);

/// Turns the block object of `eth_getBlockByNumber` or `eth_getBlockByHash`
/// into the header's RLP. The object's own `hash` is a claim, so it is
/// ignored: [`verify::header`](crate::verify::header) hashes these bytes.
pub fn header_rlp(json: &[u8]) -> Result<Vec<u8>, WireError> {
    let header: alloy_consensus::Header = serde_json::from_slice(json)?;
    Ok(alloy_rlp::encode(header))
}

/// Turns the `result` of `eth_getBlockAccessList`, in any client shape, into
/// the canonical RLP of EIP-7928.
///
/// Zero padding is dropped and nothing is reordered: the output holds the
/// accounts, slots and changes in the order the node gave them, so a list the
/// node got wrong still fails its hash check.
pub fn change_list_rlp(json: &[u8]) -> Result<Vec<u8>, WireError> {
    let accounts: Vec<AccountChanges> = serde_json::from_slice(json)?;
    let mut rlp = Vec::new();
    alloy_rlp::encode_list(&accounts, &mut rlp);
    Ok(rlp)
}

/// JSON that is not a list of transactions or receipts as `eth_getBlockByNumber`
/// and `eth_getBlockReceipts` return them.
fn encoded<T>(json: &[u8]) -> Result<Vec<Bytes>, WireError>
where
    T: serde::de::DeserializeOwned + Encodable2718,
{
    let items: Vec<T> = serde_json::from_slice(json)?;
    Ok(items
        .iter()
        .map(|item| Bytes::from(item.encoded_2718()))
        .collect())
}

/// Turns the `transactions` of a full block from `eth_getBlockByNumber` into
/// the EIP-2718 bytes the header's `transactionsRoot` commits to.
///
/// Fields a node adds for convenience, such as `from` and `blockHash`, are
/// dropped: nothing commits to them.
pub fn transactions_2718(json: &[u8]) -> Result<Vec<Bytes>, WireError> {
    encoded::<TxEnvelope>(json)
}

/// Turns the `result` of `eth_getBlockReceipts` into the EIP-2718 bytes the
/// header's `receiptsRoot` commits to.
pub fn receipts_2718(json: &[u8]) -> Result<Vec<Bytes>, WireError> {
    encoded::<ReceiptEnvelope>(json)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProofResult {
    address: Address,
    account_proof: Vec<Bytes>,
    balance: U256,
    code_hash: B256,
    nonce: U64,
    storage_hash: B256,
    #[serde(default)]
    storage_proof: Vec<SlotProof>,
}

#[derive(serde::Deserialize)]
struct SlotProof {
    key: U256,
    value: U256,
    proof: Vec<Bytes>,
}

/// Turns the `result` of `eth_getProof` into the account's claim and the
/// claim for each slot asked for, each with the trie nodes that back it.
///
/// Nothing here is checked: the claims go to
/// [`verify::account`](crate::verify::account) and
/// [`verify::storage`](crate::verify::storage).
pub fn proof(json: &[u8]) -> Result<(AccountProof, Vec<StorageProof>), WireError> {
    let result: ProofResult = serde_json::from_slice(json)?;
    let account = AccountProof {
        address: result.address,
        nonce: result.nonce.to::<u64>(),
        balance: result.balance,
        storage_root: result.storage_hash,
        code_hash: result.code_hash,
        proof: result.account_proof,
    };
    let slots = result
        .storage_proof
        .into_iter()
        .map(|slot| StorageProof {
            slot: slot.key,
            value: slot.value,
            proof: slot.proof,
        })
        .collect();
    Ok((account, slots))
}
