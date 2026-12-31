//! Key Hints: paths someone else found, each checked by its own hash.

use alloc::{collections::BTreeMap, vec::Vec};

use alloy_primitives::{Bytes, U256, keccak256};
use ethm_eip8317::{BytesKeyEnc, HashOrder, SlotPath, Step};

use crate::{
    input::BlockInput,
    profile::{FIXED_BELOW, SPAN},
};

/// Why a hint was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HintError {
    /// The path does not evaluate to the slot.
    #[error("the path evaluates to {found}, the hint is for slot {slot}")]
    Hash {
        /// The slot the hint is for.
        slot: U256,
        /// What the path evaluates to.
        found: U256,
    },
    /// The path is a fixed slot number, so no hash backs it.
    #[error("the path has no hashing step, so nothing checks it")]
    NoHash,
    /// A step adds more than any struct or array takes. With a free number at
    /// the end every path would reach every slot.
    #[error("the path adds {0}, and no hash checks a step that far")]
    TooFar(U256),
}

/// A path that hashes to a slot.
///
/// A hint has no account in it: the same key at the same position gives the
/// same slot in every contract. Who sent it is never part of the check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyHint {
    slot: U256,
    path: SlotPath,
}

impl KeyHint {
    /// Checks that `path` has a hashing step, adds less than
    /// [`FIXED_BELOW`] at a time, forward or back, and evaluates to `slot`.
    pub fn new(slot: U256, path: SlotPath) -> Result<Self, HintError> {
        if !path.has_hash_step() {
            return Err(HintError::NoHash);
        }
        let far = path.steps().iter().find_map(|step| match step {
            Step::Add(n) if *n.min(&n.wrapping_neg()) >= U256::from(FIXED_BELOW) => Some(*n),
            _ => None,
        });
        if let Some(far) = far {
            return Err(HintError::TooFar(far));
        }
        let found = path.eval();
        if found != slot {
            return Err(HintError::Hash { slot, found });
        }
        Ok(Self { slot, path })
    }

    /// The slot.
    pub fn slot(&self) -> U256 {
        self.slot
    }

    /// The path that hashes to it.
    pub fn path(&self) -> &SlotPath {
        &self.path
    }
}

/// Supplied hints, sorted by slot with one hint per slot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HintSet {
    hints: Vec<KeyHint>,
}

impl HintSet {
    /// Sorts the hints by slot. Of two hints for one slot the first is kept.
    pub fn new(mut hints: Vec<KeyHint>) -> Self {
        hints.sort_by_key(|hint| hint.slot);
        hints.dedup_by_key(|hint| hint.slot);
        Self { hints }
    }

    /// Hints for the slots `input` writes, from what an EVM hashed while it
    /// ran the transactions, such as a wallet's own simulation. `preimages`
    /// are the inputs of its `KECCAK256` operations, in any order. One that
    /// leads to no written slot does nothing.
    ///
    /// Each preimage is hashed here, so a wrong one places nothing. 32 bytes
    /// are the slot of an array or a long string. Anything longer is a mapping
    /// key and its slot. Two words can be read in both orders: they are read
    /// as Solidity writes them, the slot last, unless the last word is too
    /// large for a position and too small for a hash.
    pub fn from_preimages(input: &BlockInput, preimages: &[Bytes]) -> Self {
        let hashed = Hashed(
            preimages
                .iter()
                .filter(|preimage| preimage.len() >= 32)
                .map(|preimage| (U256::from_be_bytes(keccak256(preimage).0), preimage))
                .collect(),
        );
        let accounts = input.change_list().accounts();
        let written = accounts.iter().flat_map(|account| &account.storage_changes);
        Self::new(
            written
                .filter_map(|change| {
                    let path = hashed.place(change.slot, LEVELS)?;
                    KeyHint::new(change.slot, path).ok()
                })
                .collect(),
        )
    }

    /// The hints of both. Of two for one slot the one of `self` is kept.
    #[must_use]
    pub fn with(&self, more: Self) -> Self {
        let mut hints = self.hints.clone();
        hints.extend(more.hints);
        Self::new(hints)
    }

    /// The hints in slot order.
    pub fn hints(&self) -> &[KeyHint] {
        &self.hints
    }

    /// The path supplied for `slot`.
    pub fn path(&self, slot: U256) -> Option<&SlotPath> {
        self.hints
            .binary_search_by_key(&slot, |hint| hint.slot)
            .ok()
            .map(|position| &self.hints[position].path)
    }
}

/// The most hashes one path is followed back through. Past it a place is
/// written from the slot that was reached.
const LEVELS: usize = 16;

/// Preimages by what they hash to.
struct Hashed<'a>(BTreeMap<U256, &'a Bytes>);

impl Hashed<'_> {
    /// The path to `slot` through the nearest hash at or before it. `None`
    /// when no hash is in reach.
    fn place(&self, slot: U256, levels: usize) -> Option<SlotPath> {
        let (hash, preimage) = self.0.range(..=slot).next_back()?;
        let after = slot - *hash;
        if after >= U256::from(SPAN) || levels == 0 {
            return None;
        }
        let inner = |slot| self.place(slot, levels - 1);
        let or_fixed = |path: Option<SlotPath>, slot| path.unwrap_or_else(|| SlotPath::slot(slot));

        let (key, last) = preimage.split_at(preimage.len() - 32);
        let last = U256::from_be_slice(last);
        let from_last = inner(last);
        let path = match key.len() {
            0 => or_fixed(from_last, last).deref(),
            32 => {
                let first = U256::from_be_slice(key);
                // An address, most often: no compiler puts a variable there.
                let no_slot = from_last.is_none()
                    && last >= U256::from(FIXED_BELOW)
                    && last >> 160 == U256::ZERO;
                if no_slot {
                    or_fixed(inner(first), first).word_key(last, HashOrder::SlotKey)
                } else {
                    or_fixed(from_last, last).word_key(first, HashOrder::KeySlot)
                }
            }
            _ => or_fixed(from_last, last).bytes_key(key, BytesKeyEnc::Raw, HashOrder::KeySlot),
        };
        Some(path.plus(after))
    }
}
