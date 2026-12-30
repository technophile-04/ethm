//! The only code that can mint a checked input.
//!
//! Every check hangs off a block hash the caller already trusts. [`header`]
//! binds a full header to that hash, and [`change_list`] binds a Change List
//! to the header. Each function hashes the bytes it was given before it
//! decodes them, so bytes nothing commits to are never parsed.

use alloy_primitives::{B256, keccak256};
use alloy_rlp::Decodable;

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

    /// The block time in seconds since the Unix epoch.
    pub fn timestamp(&self) -> u64 {
        self.fields.timestamp
    }

    /// The Change List commitment, or `None` when the block predates EIP-7928
    /// on its network.
    pub fn change_list_hash(&self) -> Option<B256> {
        self.fields.block_access_list_hash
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
