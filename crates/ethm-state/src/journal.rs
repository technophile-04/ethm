//! The slot journal: what recent blocks wrote, and where.
//!
//! A Change List has new values only. The journal keeps them in order, so it
//! can say what a slot held before a block, or at a point inside one, with no
//! request. It answers only for blocks it holds, by hash, and gives `None`
//! for anything it does not know.

use std::collections::{BTreeMap, VecDeque, btree_map};

use alloy_primitives::{Address, B256, U256, keccak256};
use ethm_core::ChangeList;

/// How many blocks the journal keeps. Finality is about 64 blocks behind the
/// head, so every block that can still be undone is here with a margin.
const MAX_BLOCKS: usize = 256;

/// How many values the journal keeps. A busy mainnet block writes several
/// thousand, and each takes about a hundred bytes.
const MAX_VALUES: usize = 1_000_000;

/// The block access index after everything in a block.
const END: u32 = u32::MAX;

/// What of an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    /// A storage slot.
    Slot(U256),
    /// The balance.
    Balance,
    /// The nonce.
    Nonce,
    /// `keccak256` of the code.
    CodeHash,
}

/// What [`Journal::advance`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Advance {
    /// The block was here already.
    Known,
    /// The block was joined to one end of what was here.
    Extended,
    /// The block is on another branch. The blocks after the common ancestor
    /// were undone, newest first, and then the block was added.
    Reorged {
        /// The number of the last block both branches have.
        ancestor: u64,
        /// The blocks that were undone.
        dropped: Vec<B256>,
    },
    /// The block joins nothing here, so the journal starts again at it.
    Restarted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Link {
    number: u64,
    hash: B256,
    parent: B256,
}

/// A value at a point in the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    value: U256,
    /// Whether the block changed it to this. The alternative is a value that
    /// was proven to be there.
    written: bool,
}

/// The writes of one unbroken run of blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    /// Oldest first, each the parent of the next.
    blocks: VecDeque<Link>,
    /// By place, then by block number and block access index.
    entries: BTreeMap<(Address, Field), BTreeMap<(u64, u32), Entry>>,
    /// How many entries there are.
    held: usize,
    /// How many there may be.
    most: usize,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            blocks: VecDeque::new(),
            entries: BTreeMap::new(),
            held: 0,
            most: MAX_VALUES,
        }
    }
}

impl Journal {
    /// An empty journal.
    pub fn new() -> Self {
        Self::default()
    }

    /// The blocks held, oldest first.
    pub fn blocks(&self) -> impl Iterator<Item = B256> {
        self.blocks.iter().map(|link| link.hash)
    }

    /// Adds a block, undoing blocks of another branch first when it is on
    /// one. The Change List must be the one the block's header commits to.
    pub fn advance(
        &mut self,
        number: u64,
        hash: B256,
        parent: B256,
        change_list: &ChangeList,
    ) -> Advance {
        let link = Link {
            number,
            hash,
            parent,
        };
        if self.link(hash).is_some() {
            return Advance::Known;
        }
        if let Some(before) = self.blocks.iter().position(|link| link.hash == parent) {
            let dropped: Vec<B256> = self
                .blocks
                .drain(before + 1..)
                .rev()
                .map(|link| link.hash)
                .collect();
            let ancestor = self.blocks[before].number;
            if !dropped.is_empty() {
                self.entries.retain(|_, entries| {
                    entries.split_off(&(ancestor + 1, 0));
                    !entries.is_empty()
                });
                self.count();
            }
            self.blocks.push_back(link);
            self.write(number, change_list);
            self.trim();
            return if dropped.is_empty() {
                Advance::Extended
            } else {
                Advance::Reorged { ancestor, dropped }
            };
        }
        // A reader that walks back adds older blocks at the other end.
        let joins_front = self
            .blocks
            .front()
            .is_some_and(|first| first.parent == hash);
        if joins_front && self.blocks.len() < MAX_BLOCKS {
            self.blocks.push_front(link);
            self.write(number, change_list);
            self.trim();
            return Advance::Extended;
        }
        let restarted = !self.blocks.is_empty();
        *self = Self {
            most: self.most,
            ..Self::default()
        };
        self.blocks.push_back(link);
        self.write(number, change_list);
        if restarted {
            Advance::Restarted
        } else {
            Advance::Extended
        }
    }

    /// Adds a value that was proven at the end of a block. Nothing happens
    /// when the block is neither here nor the parent of the oldest one here.
    pub fn observe(&mut self, account: Address, field: Field, at: B256, value: U256) {
        let Some(number) = self.number(at, END) else {
            return;
        };
        let known = self.entries.entry((account, field)).or_default();
        if let btree_map::Entry::Vacant(free) = known.entry((number, END)) {
            free.insert(Entry {
                value,
                written: false,
            });
            self.held += 1;
            self.trim();
        }
    }

    /// The value after everything up to block access index `after` of a
    /// block, or `None` when no write and no proof here says.
    pub fn value(&self, account: Address, field: Field, block: B256, after: u32) -> Option<U256> {
        let number = self.number(block, after)?;
        let entries = self.entries.get(&(account, field))?;
        if let Some((_, entry)) = entries.range(..=(number, after)).next_back() {
            return Some(entry.value);
        }
        // Nothing before is known. A value proven later was already there
        // when nothing in between wrote it.
        entries
            .range((number, after)..)
            .find(|(at, _)| **at > (number, after))
            .filter(|(_, entry)| !entry.written)
            .map(|(_, entry)| entry.value)
    }

    /// The number of a block that is here. The one right before them all
    /// counts too, but only for its end: nothing here writes between that
    /// and the oldest, and what the block itself wrote is not here.
    fn number(&self, hash: B256, after: u32) -> Option<u64> {
        let first = self.blocks.front()?;
        if first.parent == hash {
            return first.number.checked_sub(1).filter(|_| after == END);
        }
        self.link(hash).map(|link| link.number)
    }

    fn link(&self, hash: B256) -> Option<&Link> {
        self.blocks.iter().find(|link| link.hash == hash)
    }

    fn write(&mut self, number: u64, change_list: &ChangeList) {
        for account in change_list.accounts() {
            let mut put = |field: Field, idx: u64, value: U256| {
                // A list with an index that does not fit is refused when it
                // is read.
                let idx = u32::try_from(idx).unwrap_or(END - 1);
                let entry = Entry {
                    value,
                    written: true,
                };
                let place = self.entries.entry((account.address, field)).or_default();
                self.held += usize::from(place.insert((number, idx), entry).is_none());
            };
            for slot in &account.storage_changes {
                for change in &slot.changes {
                    put(
                        Field::Slot(slot.slot),
                        change.block_access_index.0,
                        change.new_value,
                    );
                }
            }
            for change in &account.balance_changes {
                put(
                    Field::Balance,
                    change.block_access_index.0,
                    change.post_balance,
                );
            }
            for change in &account.nonce_changes {
                put(
                    Field::Nonce,
                    change.block_access_index.0,
                    U256::from(change.new_nonce),
                );
            }
            for change in &account.code_changes {
                put(
                    Field::CodeHash,
                    change.block_access_index.0,
                    U256::from_be_bytes(keccak256(change.new_code()).0),
                );
            }
        }
    }

    fn count(&mut self) {
        self.held = self.entries.values().map(BTreeMap::len).sum();
    }

    /// Keeps the journal under both limits. What it forgets is only asked
    /// for again.
    fn trim(&mut self) {
        while self.blocks.len() > MAX_BLOCKS {
            self.drop_oldest();
        }
        while self.held > self.most {
            // First what was proven or carried over, then a block.
            self.entries.retain(|_, entries| {
                entries.retain(|_, entry| entry.written);
                !entries.is_empty()
            });
            self.count();
            if self.held > self.most {
                if self.blocks.len() == 1 {
                    return;
                }
                self.drop_oldest();
            }
        }
    }

    /// Drops the oldest block. The last value of each place in it stays, as
    /// a value known to be there at its end.
    fn drop_oldest(&mut self) {
        self.blocks.pop_front();
        let Some(first) = self.blocks.front().map(|link| link.number) else {
            return;
        };
        for entries in self.entries.values_mut() {
            let kept = entries.split_off(&(first, 0));
            let last = entries.pop_last();
            *entries = kept;
            if let Some((_, entry)) = last {
                entries.insert(
                    (first - 1, END),
                    Entry {
                        written: false,
                        ..entry
                    },
                );
            }
        }
        self.count();
    }
}

#[cfg(test)]
mod tests {
    use ethm_core::wire;
    use serde_json::json;

    use super::*;

    /// A block that writes `count` slots nobody wrote before.
    fn list(number: u64, count: u64) -> ChangeList {
        let slots: Vec<_> = (0..count)
            .map(|slot| {
                json!({
                    "slot": format!("{:#x}", number * count + slot),
                    "slotChanges": [{ "blockAccessIndex": "0x1", "postValue": format!("{number:#x}") }],
                })
            })
            .collect();
        let list = json!([{
            "address": Address::ZERO, "storageChanges": slots, "storageReads": [],
            "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
        }]);
        let rlp = wire::change_list_rlp(&serde_json::to_vec(&list).unwrap()).unwrap();
        ChangeList::unverified(&rlp).unwrap()
    }

    /// A journal that runs for weeks sees new places in every block.
    #[test]
    fn values_have_a_limit_and_the_newest_blocks_stay() {
        let mut journal = Journal {
            most: 100,
            ..Journal::default()
        };
        let hash = |number: u64| B256::from(U256::from(number));
        let slot = |number: u64| Field::Slot(U256::from(number * 10));
        for number in 1..=MAX_BLOCKS as u64 * 2 {
            journal.advance(number, hash(number), hash(number - 1), &list(number, 10));
            journal.observe(Address::ZERO, Field::Nonce, hash(number), U256::from(1));
            let held: usize = journal.entries.values().map(BTreeMap::len).sum();
            assert_eq!(held, journal.held);
            assert!(held <= 100, "block {number}: {held} values");
        }
        let last = MAX_BLOCKS as u64 * 2;
        let value = |of, at| journal.value(Address::ZERO, slot(of), hash(at), END);
        assert_eq!(value(last, last), Some(U256::from(last)));
        assert_eq!(value(last - 5, last), Some(U256::from(last - 5)));
        // It says that it does not know, and never what was there before.
        assert_eq!(value(1, last), None);
    }
}
