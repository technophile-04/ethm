//! The slot journal: what recent blocks wrote, and where.
//!
//! A Change List has new values only. The journal keeps them in order, so it
//! can say what a slot held before a block, or at a point inside one, with no
//! request. It answers only for blocks it holds, by hash, and gives `None`
//! for anything it does not know.

use std::collections::{HashMap, VecDeque};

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

/// A place in the state.
type Place = (Address, Field);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Link {
    number: u64,
    hash: B256,
    parent: B256,
    /// Every place with a point at this block. To undo the block or to push
    /// it out is a look at these alone, and not at all that is held.
    touched: Vec<Place>,
}

/// A value at a point in the chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Point {
    /// The block number and the block access index.
    at: (u64, u32),
    value: U256,
    /// Whether the block changed it to this. The alternative is a value that
    /// was proven to be there, or that a block before the oldest one wrote.
    written: bool,
}

/// How many of a place's points are before `at`.
fn before(points: &[Point], at: (u64, u32)) -> usize {
    points.partition_point(|point| point.at < at)
}

/// The writes of one unbroken run of blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    /// Oldest first, each the parent of the next.
    blocks: VecDeque<Link>,
    /// The number of each of them.
    numbers: HashMap<B256, u64>,
    /// The points of each place, in the order of the chain. A place whose
    /// last write was pushed out keeps one point where that write was.
    points: HashMap<Place, Vec<Point>>,
    /// The places with a proven value at the parent of the oldest block.
    below: Vec<Place>,
    /// Whether a block was pushed out. The run then grows at the new end
    /// only: which places the blocks before it touched is forgotten.
    cut: bool,
    /// How many points there are.
    held: usize,
    /// How many there may be.
    most: usize,
}

impl Default for Journal {
    fn default() -> Self {
        Self::holding(MAX_VALUES)
    }
}

impl Journal {
    /// An empty journal.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty journal that keeps at most this many values.
    pub(crate) fn holding(most: usize) -> Self {
        Self {
            blocks: VecDeque::new(),
            numbers: HashMap::new(),
            points: HashMap::new(),
            below: Vec::new(),
            cut: false,
            held: 0,
            most,
        }
    }

    /// The blocks held, oldest first.
    pub fn blocks(&self) -> impl Iterator<Item = B256> {
        self.blocks.iter().map(|link| link.hash)
    }

    /// The number of the newest block.
    pub(crate) fn newest(&self) -> Option<u64> {
        self.blocks.back().map(|link| link.number)
    }

    /// Whether a block is here, or can be joined to what is.
    pub(crate) fn joins(&self, number: u64, hash: B256, parent: B256) -> bool {
        self.numbers.contains_key(&hash)
            || self.ancestor(number, parent).is_some()
            || self.joins_front(number, hash)
    }

    /// The number of a block's parent, when that is here.
    fn ancestor(&self, number: u64, parent: B256) -> Option<u64> {
        let ancestor = self.numbers.get(&parent).copied()?;
        (ancestor + 1 == number).then_some(ancestor)
    }

    fn joins_front(&self, number: u64, hash: B256) -> bool {
        let first = self.blocks.front();
        first.is_some_and(|first| first.parent == hash && first.number == number + 1)
            && !self.cut
            && self.blocks.len() < MAX_BLOCKS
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
        let mut link = Link {
            number,
            hash,
            parent,
            touched: Vec::new(),
        };
        if self.numbers.contains_key(&hash) {
            return Advance::Known;
        }
        if let Some(ancestor) = self.ancestor(number, parent) {
            let mut dropped = Vec::new();
            while let Some(newest) = self.blocks.pop_back_if(|newest| newest.number > ancestor) {
                self.undo(&newest);
                dropped.push(newest.hash);
            }
            self.write(&mut link, change_list);
            self.blocks.push_back(link);
            self.trim();
            return if dropped.is_empty() {
                Advance::Extended
            } else {
                Advance::Reorged { ancestor, dropped }
            };
        }
        // A reader that walks back adds older blocks at the other end.
        if self.joins_front(number, hash) {
            // What was proven at its end is a value at a block that is here
            // from now on.
            link.touched = std::mem::take(&mut self.below);
            self.write(&mut link, change_list);
            self.blocks.push_front(link);
            self.trim();
            return Advance::Extended;
        }
        let restarted = !self.blocks.is_empty();
        *self = Self::holding(self.most);
        self.write(&mut link, change_list);
        self.blocks.push_back(link);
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
        let place = (account, field);
        let points = self.points.entry(place).or_default();
        // A point at or before this one has the same value: nothing wrote
        // the place since, or that would be a point too.
        if points
            .first()
            .is_some_and(|first| first.at <= (number, END))
        {
            return;
        }
        let point = Point {
            at: (number, END),
            value,
            written: false,
        };
        points.insert(0, point);
        self.held += 1;
        let first = self.blocks.front().map_or(0, |first| first.number);
        let position = number.checked_sub(first).map(|position| position as usize);
        match position.and_then(|position| self.blocks.get_mut(position)) {
            Some(link) => link.touched.push(place),
            None => self.below.push(place),
        }
        self.trim();
    }

    /// The value after everything up to block access index `after` of a
    /// block, or `None` when no write and no proof here says.
    pub fn value(&self, account: Address, field: Field, block: B256, after: u32) -> Option<U256> {
        let at = (self.number(block, after)?, after);
        let points = self.points.get(&(account, field))?;
        let next = points.partition_point(|point| point.at <= at);
        if let Some(last) = next.checked_sub(1) {
            return Some(points[last].value);
        }
        // Nothing before is known. A value proven later was already there
        // when nothing in between wrote it.
        points
            .get(next)
            .filter(|point| !point.written)
            .map(|point| point.value)
    }

    /// The number of a block that is here. The one right before them all
    /// counts too, but only for its end: nothing here writes between that
    /// and the oldest, and what the block itself wrote is not here.
    fn number(&self, hash: B256, after: u32) -> Option<u64> {
        let first = self.blocks.front()?;
        if first.parent == hash {
            return first.number.checked_sub(1).filter(|_| after == END);
        }
        self.numbers.get(&hash).copied()
    }

    /// Adds what a block wrote, and the block's number.
    fn write(&mut self, link: &mut Link, change_list: &ChangeList) {
        let number = link.number;
        self.numbers.insert(link.hash, number);
        for account in change_list.accounts() {
            let mut put = |field: Field, writes: &mut dyn ExactSizeIterator<Item = (u64, U256)>| {
                if writes.len() == 0 {
                    return;
                }
                let place = (account.address, field);
                link.touched.push(place);
                let points = self.points.entry(place).or_default();
                points.reserve_exact(writes.len());
                for (idx, value) in writes {
                    // A list with an index that does not fit is refused when
                    // it is read.
                    let point = Point {
                        at: (number, u32::try_from(idx).unwrap_or(END - 1)),
                        value,
                        written: true,
                    };
                    let position = before(points, point.at);
                    match points.get_mut(position).filter(|it| it.at == point.at) {
                        Some(same) => *same = point,
                        None => {
                            points.insert(position, point);
                            self.held += 1;
                        }
                    }
                }
            };
            for slot in &account.storage_changes {
                let writes = slot.changes.iter();
                put(
                    Field::Slot(slot.slot),
                    &mut writes.map(|it| (it.block_access_index.0, it.new_value)),
                );
            }
            let writes = account.balance_changes.iter();
            put(
                Field::Balance,
                &mut writes.map(|it| (it.block_access_index.0, it.post_balance)),
            );
            let writes = account.nonce_changes.iter();
            put(
                Field::Nonce,
                &mut writes.map(|it| (it.block_access_index.0, U256::from(it.new_nonce))),
            );
            let writes = account.code_changes.iter();
            put(
                Field::CodeHash,
                &mut writes.map(|it| {
                    let hash = keccak256(it.new_code());
                    (it.block_access_index.0, U256::from_be_bytes(hash.0))
                }),
            );
        }
    }

    /// Takes back everything at the newest block and after it.
    fn undo(&mut self, newest: &Link) {
        self.numbers.remove(&newest.hash);
        for place in &newest.touched {
            self.keep(place, |points| {
                points.truncate(before(points, (newest.number, 0)));
            });
        }
    }

    /// Changes the points of a place, which has none any more when it was
    /// touched twice and is gone already.
    fn keep(&mut self, place: &Place, change: impl FnOnce(&mut Vec<Point>)) {
        let Some(points) = self.points.get_mut(place) else {
            return;
        };
        let count = points.len();
        change(points);
        self.held -= count - points.len();
        if points.is_empty() {
            self.points.remove(place);
        }
    }

    /// Keeps the journal under both limits. What it forgets is only asked
    /// for again.
    fn trim(&mut self) {
        while self.blocks.len() > MAX_BLOCKS {
            self.push_out(1);
        }
        if self.held <= self.most {
            return;
        }
        // First what was proven or carried over, then whole blocks. That is
        // a look at everything, so some room is made for the next ones.
        self.points.retain(|_, points| {
            points.retain(|point| point.written);
            !points.is_empty()
        });
        self.held = self.points.values().map(Vec::len).sum();
        self.below.clear();
        while self.held > self.most - self.most / 8 && self.blocks.len() > 1 {
            self.push_out(0);
        }
    }

    /// Drops the oldest block. The last value of each place in it stays when
    /// `carried` is 1, as a value known to be there at its end.
    fn push_out(&mut self, carried: usize) {
        let Some(oldest) = self.blocks.pop_front() else {
            return;
        };
        self.numbers.remove(&oldest.hash);
        self.below.clear();
        self.cut = true;
        for place in &oldest.touched {
            self.keep(place, |points| {
                let old = before(points, (oldest.number + 1, 0));
                points.drain(..old.saturating_sub(carried));
                if carried == 1 && old > 0 {
                    points[0].at = (oldest.number, END);
                    points[0].written = false;
                }
            });
        }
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
            let held: usize = journal.points.values().map(Vec::len).sum();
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
