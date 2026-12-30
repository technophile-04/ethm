//! Client wire shapes, normalised to canonical bytes.
//!
//! Execution clients answer `eth_getBlockAccessList` in different JSON shapes:
//! Geth uses its own field names with short hex, Nethermind and Besu use the
//! execution-apis names with 32-byte padded keys, and reth uses those names
//! with short hex. The header commits to none of them. It commits to the RLP
//! list with minimal integers, which is what this module produces.

use alloc::vec::Vec;

use alloy_eip7928::AccountChanges;

/// JSON that is not a block access list in any known client shape.
#[derive(Debug, thiserror::Error)]
#[error("not a block access list: {0}")]
pub struct WireError(#[from] serde_json::Error);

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
