//! What a block touched, as the search needs it: which hashes are worth a
//! second look, and which writes still want a place.

use alloc::{collections::BTreeMap, vec, vec::Vec};
use core::ops::Range;

use alloy_primitives::{Address, U256};

use crate::{
    grid::{Lanes, lanes, top, word},
    input::BlockInput,
    profile::{FIXED_BELOW, SPAN},
};

/// Whether a slot is a hash, and so can be a target of the search.
pub(crate) fn is_hashed(slot: U256) -> bool {
    slot >= U256::from(FIXED_BELOW)
}

/// A sorted set of slots that answers one question fast: does any of them
/// sit within [`SPAN`] after this hash? Nearly always none does, and eight
/// bytes of the hash are enough to say so.
pub(crate) struct Index {
    slots: Vec<U256>,
    /// One bit per value of the top 17 bits.
    coarse: Vec<u64>,
    /// The top 64 bits a hash in reach of a slot can have, in an
    /// open-addressed table. The lowest of them is always set, so zero is an
    /// empty place and never a hash.
    fine: Vec<u64>,
}

const COARSE_BITS: u32 = 17;

impl Index {
    /// An index of `slots`, which are sorted.
    pub(crate) fn new(slots: Vec<U256>) -> Self {
        let mut index = Self {
            coarse: vec![0; 1 << (COARSE_BITS - 6)],
            fine: vec![0; (slots.len() * 8).next_power_of_two().max(16)],
            slots: Vec::new(),
        };
        for slot in &slots {
            // A hash in reach is at most `SPAN - 1` before the slot, so its
            // top bits are those of one end or the other.
            index.insert(top(&lanes(*slot)));
            index.insert(top(&lanes(slot.wrapping_sub(U256::from(SPAN - 1)))));
        }
        index.slots = slots;
        index
    }

    fn insert(&mut self, top: u64) {
        let bit = (top >> (64 - COARSE_BITS)) as usize;
        self.coarse[bit / 64] |= 1 << (bit % 64);
        let top = top | 1;
        let mut at = self.start(top);
        while self.fine[at] != 0 && self.fine[at] != top {
            at = (at + 1) % self.fine.len();
        }
        self.fine[at] = top;
    }

    #[inline(always)]
    fn start(&self, top: u64) -> usize {
        (top.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) as usize & (self.fine.len() - 1)
    }

    /// Whether a slot may be in reach of a hash. Wrong only by saying yes.
    #[inline(always)]
    pub(crate) fn may_reach(&self, hash: &Lanes) -> bool {
        let top = top(hash);
        let bit = (top >> (64 - COARSE_BITS)) as usize;
        if self.coarse[bit / 64] >> (bit % 64) & 1 == 0 {
            return false;
        }
        let top = top | 1;
        let mut at = self.start(top);
        loop {
            match self.fine[at] {
                0 => return false,
                found if found == top => return true,
                _ => at = (at + 1) & (self.fine.len() - 1),
            }
        }
    }

    /// The positions of the slots in `hash..hash + SPAN`.
    pub(crate) fn reach(&self, hash: U256) -> Range<usize> {
        let from = self.slots.partition_point(|slot| *slot < hash);
        let count = self.slots[from..]
            .iter()
            .take_while(|slot| **slot - hash < U256::from(SPAN))
            .count();
        from..from + count
    }

    /// The hash as a word, when a slot really is in reach of it.
    pub(crate) fn confirm(&self, hash: &Lanes) -> Option<U256> {
        if !self.may_reach(hash) {
            return None;
        }
        let hash = word(hash);
        (!self.reach(hash).is_empty()).then_some(hash)
    }

    pub(crate) fn slot(&self, position: usize) -> U256 {
        self.slots[position]
    }
}

/// One slot one account wrote: what the search places.
pub(crate) struct Target {
    pub(crate) slot: U256,
    /// The account's position in the Change List.
    pub(crate) account: u32,
    /// The transactions that wrote it, in order. Empty when only a system
    /// call did.
    pub(crate) txs: Vec<u32>,
}

/// Every hashed slot of a block.
pub(crate) struct Touched {
    pub(crate) index: Index,
    /// By position in the index: the accounts that read or wrote the slot.
    accounts: Vec<Vec<u32>>,
    /// By slot, then by account.
    pub(crate) targets: Vec<Target>,
    /// By position in the index: the slot's targets.
    target_range: Vec<Range<u32>>,
    of: BTreeMap<(Address, U256), u32>,
}

impl Touched {
    pub(crate) fn new(input: &BlockInput) -> Self {
        let accounts = input.change_list().accounts();
        // (slot, account, what it wrote): a read has no position of a write.
        let mut all: Vec<(U256, u32, Option<u32>)> = Vec::new();
        for (account, changes) in (0u32..).zip(accounts) {
            all.extend(
                (0u32..)
                    .zip(&changes.storage_changes)
                    .map(|(position, change)| (change.slot, account, Some(position))),
            );
            all.extend(
                changes
                    .storage_reads
                    .iter()
                    .map(|slot| (*slot, account, None)),
            );
        }
        all.retain(|(slot, _, _)| is_hashed(*slot));
        all.sort_unstable();

        let transactions = input.txs().len() as u64;
        let mut slots: Vec<U256> = Vec::new();
        let mut touched: Vec<Vec<u32>> = Vec::new();
        let mut targets: Vec<Target> = Vec::new();
        let mut target_range = Vec::new();
        let mut of = BTreeMap::new();
        for same in all.chunk_by(|a, b| a.0 == b.0) {
            let slot = same[0].0;
            let first = targets.len() as u32;
            let mut by: Vec<u32> = same.iter().map(|(_, account, _)| *account).collect();
            by.dedup();
            for (_, account, position) in same {
                let Some(position) = position else { continue };
                let changes = &accounts[*account as usize];
                let mut txs: Vec<u32> = changes.storage_changes[*position as usize]
                    .changes
                    .iter()
                    .map(|change| change.block_access_index.0)
                    .filter(|index| (1..=transactions).contains(index))
                    .map(|index| index as u32 - 1)
                    .collect();
                txs.sort_unstable();
                of.insert((changes.address, slot), targets.len() as u32);
                targets.push(Target {
                    slot,
                    account: *account,
                    txs,
                });
            }
            slots.push(slot);
            touched.push(by);
            target_range.push(first..targets.len() as u32);
        }
        Self {
            index: Index::new(slots),
            accounts: touched,
            targets,
            target_range,
            of,
        }
    }

    /// The position in `targets` of a slot an account wrote.
    pub(crate) fn target(&self, account: Address, slot: U256) -> Option<usize> {
        self.of.get(&(account, slot)).map(|at| *at as usize)
    }

    /// The targets in reach of a hash.
    pub(crate) fn targets_after(&self, hash: U256) -> Range<usize> {
        let reach = self.index.reach(hash);
        if reach.is_empty() {
            return 0..0;
        }
        self.target_range[reach.start].start as usize..self.target_range[reach.end - 1].end as usize
    }

    /// The accounts that touched a slot in reach of a hash, sorted.
    pub(crate) fn accounts_after(&self, hash: U256) -> Vec<u32> {
        let mut accounts: Vec<u32> = self
            .index
            .reach(hash)
            .flat_map(|position| self.accounts[position].iter().copied())
            .collect();
        accounts.sort_unstable();
        accounts.dedup();
        accounts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A target can be as low as `FIXED_BELOW`, where the top 64 bits of a
    /// slot and of the hash before it are zero.
    #[test]
    fn a_hash_with_no_top_bits_reaches_its_slot() {
        for bits in [40u32, 191, 192, 255] {
            let slot = U256::from(1) << bits as usize;
            let index = Index::new(vec![slot]);
            for before in [0, 5, SPAN - 1] {
                let hash = slot - U256::from(before);
                assert_eq!(
                    index.confirm(&lanes(hash)),
                    Some(hash),
                    "2^{bits} - {before}"
                );
            }
            for miss in [slot - U256::from(SPAN), slot + U256::from(1)] {
                assert_eq!(index.confirm(&lanes(miss)), None);
            }
        }
    }
}
