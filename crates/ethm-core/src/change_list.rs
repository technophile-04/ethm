//! The Change List value and the grade of its values.

use alloc::vec::Vec;

use alloy_eip7928::AccountChanges;
use alloy_primitives::{B256, keccak256};
use alloy_rlp::Decodable;

/// What backs the values of a Change List.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueGrade {
    /// The list hashes to the commitment in a checked header.
    Chain,
    /// A node supplied the list and no header commits to it.
    Unverified,
}

/// One block's Change List: every touched account and written slot, in the
/// order the block committed to.
///
/// The fields are private so that the grade cannot be forged: a list graded
/// [`ValueGrade::Chain`] only comes out of [`verify::change_list`].
///
/// [`verify::change_list`]: crate::verify::change_list
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeList {
    accounts: Vec<AccountChanges>,
    hash: B256,
    grade: ValueGrade,
}

impl ChangeList {
    /// Decodes a Change List that no header commits to, such as one a node
    /// recomputed for a block from before the fork. Its grade is
    /// [`ValueGrade::Unverified`].
    pub fn unverified(rlp: &[u8]) -> Result<Self, alloy_rlp::Error> {
        Self::decode(rlp, ValueGrade::Unverified)
    }

    pub(crate) fn decode(rlp: &[u8], grade: ValueGrade) -> Result<Self, alloy_rlp::Error> {
        let mut rest = rlp;
        let accounts = Vec::<AccountChanges>::decode(&mut rest)?;
        if !rest.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        Ok(Self {
            accounts,
            hash: keccak256(rlp),
            grade,
        })
    }

    /// The changes, one entry per touched account.
    pub fn accounts(&self) -> &[AccountChanges] {
        &self.accounts
    }

    /// `keccak256` of the list's canonical RLP. On a checked block this equals
    /// the header's commitment.
    pub fn hash(&self) -> B256 {
        self.hash
    }

    /// What backs the values in this list.
    pub fn grade(&self) -> ValueGrade {
        self.grade
    }
}
