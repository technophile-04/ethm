//! Key Hints: paths someone else found, each checked by its own hash.

use alloc::vec::Vec;

use alloy_primitives::U256;
use ethm_eip8317::SlotPath;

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
    /// Checks that `path` has a hashing step and evaluates to `slot`.
    pub fn new(slot: U256, path: SlotPath) -> Result<Self, HintError> {
        if !path.has_hash_step() {
            return Err(HintError::NoHash);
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
