//! The Change List value and the grade of its values.

use alloc::{sync::Arc, vec::Vec};

use alloy_eip7928::{AccountChanges, BlockAccessIndex};
use alloy_primitives::{B256, U256, keccak256};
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
/// [`ValueGrade::Chain`] only comes out of [`verify::change_list`]. A clone
/// shares the changes.
///
/// [`verify::change_list`]: crate::verify::change_list
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeList {
    accounts: Arc<[AccountChanges]>,
    hash: B256,
    grade: ValueGrade,
}

impl ChangeList {
    /// Decodes a Change List that no header commits to, such as one a node
    /// recomputed for a block from before the fork. Its grade is
    /// [`ValueGrade::Unverified`].
    ///
    /// A list that changes one slot, balance, nonce or code twice at one
    /// block access index is refused, as it is for a checked list.
    pub fn unverified(rlp: &[u8]) -> Result<Self, alloy_rlp::Error> {
        Self::decode(rlp, ValueGrade::Unverified)
    }

    pub(crate) fn decode(rlp: &[u8], grade: ValueGrade) -> Result<Self, alloy_rlp::Error> {
        let mut rest = rlp;
        let accounts = Vec::<AccountChanges>::decode(&mut rest)?;
        if !rest.is_empty() {
            return Err(alloy_rlp::Error::UnexpectedLength);
        }
        one_change_per_place(&accounts)?;
        Ok(Self {
            accounts: accounts.into(),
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

/// Refuses a list that changes one thing twice at one block access index.
///
/// EIP-7928 lists each account once, each slot once per account and each
/// index once per slot, and a block that breaks this is invalid. A list no
/// header commits to has no such guarantee, and `decode` makes one Fact per
/// entry, so a repeated entry would become two Facts in one place: a stream
/// its own reader refuses.
fn one_change_per_place(accounts: &[AccountChanges]) -> Result<(), alloy_rlp::Error> {
    const REPEATED: alloy_rlp::Error =
        alloy_rlp::Error::Custom("a change list entry is given twice");
    // A Fact's coordinate holds the index in 32 bits.
    const INDEX: alloy_rlp::Error =
        alloy_rlp::Error::Custom("a block access index does not fit 32 bits");
    // Every key is widened to one type and sorted, so the browser module
    // carries one sort and not a set per key type.
    fn distinct(keys: &mut Vec<U256>) -> Result<(), alloy_rlp::Error> {
        keys.sort_unstable();
        let repeated = keys.windows(2).any(|pair| pair[0] == pair[1]);
        keys.clear();
        if repeated { Err(REPEATED) } else { Ok(()) }
    }
    fn index(index: BlockAccessIndex) -> Result<U256, alloy_rlp::Error> {
        match u32::try_from(index.0) {
            Ok(index) => Ok(U256::from(index)),
            Err(_) => Err(INDEX),
        }
    }

    let mut keys = Vec::new();
    keys.extend(
        accounts
            .iter()
            .map(|account| U256::from_be_slice(account.address.as_slice())),
    );
    distinct(&mut keys)?;
    for account in accounts {
        keys.extend(account.storage_changes.iter().map(|slot| slot.slot));
        distinct(&mut keys)?;
        for slot in &account.storage_changes {
            for change in &slot.changes {
                keys.push(index(change.block_access_index)?);
            }
            distinct(&mut keys)?;
        }
        for change in &account.balance_changes {
            keys.push(index(change.block_access_index)?);
        }
        distinct(&mut keys)?;
        for change in &account.nonce_changes {
            keys.push(index(change.block_access_index)?);
        }
        distinct(&mut keys)?;
        for change in &account.code_changes {
            keys.push(index(change.block_access_index)?);
        }
        distinct(&mut keys)?;
    }
    Ok(())
}
