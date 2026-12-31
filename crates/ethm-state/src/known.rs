//! What is known of the state, from proofs and from what blocks wrote.
//!
//! A proof says what a place held at the end of one block. The journal
//! carries that to the blocks around it, as long as it holds them. The two
//! come in any order: a value is often proven at the head before the blocks
//! that lead there are read. So each is kept, and whichever comes second is
//! joined to the first.

use std::collections::{HashMap, VecDeque};

use alloy_primitives::{Address, B256, U256};
use ethm_core::ChangeList;

use crate::journal::{Advance, Field, Journal};

/// Proven values in memory before the oldest are given up.
const PROVEN: usize = 200_000;
/// Values the run of older blocks may hold.
const ASIDE: usize = 200_000;

/// Values by place, for the blocks of a chain.
pub(crate) struct Known {
    /// The blocks that end at the head.
    tip: Journal,
    /// Older blocks that somebody looks at and that do not join those. They
    /// have a run of their own, so that a look at the past does not cost the
    /// next question about the head everything it could be answered from.
    aside: Journal,
    proven: Proven,
    /// Those blocks, in the order they came.
    order: VecDeque<B256>,
    /// How many proven values there are.
    count: usize,
}

/// A block on its way into a run.
#[derive(Clone, Copy)]
pub(crate) struct Joining<'a> {
    pub(crate) number: u64,
    pub(crate) hash: B256,
    pub(crate) parent: B256,
    pub(crate) list: &'a ChangeList,
}

/// Values proven at the end of a block, by block.
type Proven = HashMap<B256, HashMap<(Address, Field), U256>>;

/// Adds a block to a run, with what was proven around it before it came.
fn add(run: &mut Journal, proven: &Proven, block: &Joining<'_>) {
    let Joining {
        number,
        hash,
        parent,
        list,
    } = *block;
    if run.advance(number, hash, parent, list) == Advance::Known {
        return;
    }
    for block in [parent, hash] {
        for ((account, field), value) in proven.get(&block).into_iter().flatten() {
            run.observe(*account, *field, block, *value);
        }
    }
}

impl Default for Known {
    fn default() -> Self {
        Self {
            tip: Journal::new(),
            aside: Journal::holding(ASIDE),
            proven: HashMap::new(),
            order: VecDeque::new(),
            count: 0,
        }
    }
}

impl Known {
    /// Adds the blocks of a chain, oldest first. Each Change List must be the
    /// one its header commits to.
    ///
    /// Some of them can be here already, in the middle too: whoever looks
    /// into one block reads that one alone. So the others are joined to it
    /// from both ends, and only a chain that touches nothing here starts a
    /// new run.
    pub(crate) fn join(&mut self, chain: &[Joining<'_>]) {
        let mut left: Vec<&Joining<'_>> = chain.iter().collect();
        for run in [&mut self.tip, &mut self.aside] {
            for _ in 0..2 {
                left.retain(|block| {
                    let joins = run.joins(block.number, block.hash, block.parent);
                    if joins {
                        add(run, &self.proven, block);
                    }
                    !joins
                });
                // First on from the newest, and then back from the oldest.
                left.reverse();
            }
        }
        let newer = |run: &Journal, block: &Joining<'_>| {
            run.newest().is_none_or(|newest| block.number > newest)
        };
        let run = match left.last() {
            Some(newest) if newer(&self.tip, newest) => &mut self.tip,
            _ => &mut self.aside,
        };
        for block in left {
            add(run, &self.proven, block);
        }
    }

    /// Adds a value that was proven at the end of a block.
    pub(crate) fn prove(&mut self, account: Address, field: Field, block: B256, value: U256) {
        self.tip.observe(account, field, block, value);
        self.aside.observe(account, field, block, value);
        let values = self.proven.entry(block).or_insert_with(|| {
            self.order.push_back(block);
            HashMap::new()
        });
        self.count += usize::from(values.insert((account, field), value).is_none());
        while self.count > PROVEN
            && self.order.len() > 1
            && let Some(oldest) = self.order.pop_front()
        {
            self.count -= self.proven.remove(&oldest).map_or(0, |values| values.len());
        }
    }

    /// The value after everything up to block access index `after` of a
    /// block, or `None` when nothing here says.
    pub(crate) fn value(
        &self,
        account: Address,
        field: Field,
        block: B256,
        after: u32,
    ) -> Option<U256> {
        let written = |run: &Journal| run.value(account, field, block, after);
        let proven = || self.proven.get(&block)?.get(&(account, field)).copied();
        written(&self.tip)
            .or_else(|| written(&self.aside))
            .or_else(|| (after == u32::MAX).then(proven)?)
    }
}

#[cfg(test)]
mod tests {
    use ethm_core::wire;

    use super::*;

    const PLACE: (Address, Field) = (Address::ZERO, Field::Balance);

    fn hash(number: u64) -> B256 {
        B256::from(U256::from(number))
    }

    /// Reads the blocks of a chain in which nothing is written.
    fn read(known: &mut Known, numbers: impl IntoIterator<Item = u64>) {
        let rlp = wire::change_list_rlp(b"[]").unwrap();
        let list = &ChangeList::unverified(&rlp).unwrap();
        let block = |number| Joining {
            number,
            hash: hash(number),
            parent: hash(number - 1),
            list,
        };
        known.join(&numbers.into_iter().map(block).collect::<Vec<_>>());
    }

    fn at(known: &Known, number: u64) -> Option<U256> {
        known.value(PLACE.0, PLACE.1, hash(number), u32::MAX)
    }

    /// A card proves what a contract is at the head, and reads the blocks
    /// before it after that.
    #[test]
    fn a_value_proven_before_its_block_is_read_reaches_the_blocks_around_it() {
        let mut known = Known::default();
        known.prove(PLACE.0, PLACE.1, hash(104), U256::from(7));
        assert_eq!(at(&known, 101), None);
        read(&mut known, 101..=104);
        // Nothing wrote it, so it was there at the end of block 100 too.
        assert_eq!(at(&known, 100), Some(U256::from(7)));
        assert_eq!(at(&known, 99), None);
    }

    /// One reader looks into the head while another reads the blocks before
    /// it, so the head can be here first and by itself.
    #[test]
    fn blocks_join_the_head_that_was_read_before_them() {
        for alone in 101..=104 {
            let mut known = Known::default();
            known.prove(PLACE.0, PLACE.1, hash(104), U256::from(7));
            read(&mut known, [alone]);
            read(&mut known, 101..=104);
            for number in 100..=104 {
                let value = at(&known, number);
                assert_eq!(value, Some(U256::from(7)), "{alone} first, at {number}");
            }
        }
    }

    #[test]
    fn a_look_at_the_past_does_not_forget_the_head() {
        let mut known = Known::default();
        read(&mut known, 1_000..=1_004);
        known.prove(PLACE.0, PLACE.1, hash(1_004), U256::from(7));
        read(&mut known, [500]);
        known.prove(PLACE.0, PLACE.1, hash(500), U256::from(3));
        read(&mut known, [501]);
        assert_eq!(at(&known, 501), Some(U256::from(3)));
        assert_eq!(at(&known, 1_001), Some(U256::from(7)));
        // And the head goes on.
        read(&mut known, [1_005]);
        assert_eq!(at(&known, 1_005), Some(U256::from(7)));
    }

    #[test]
    fn proven_values_have_a_limit_and_the_newest_stay() {
        let mut known = Known::default();
        let account = |of: u64| Address::from_word(hash(of));
        for of in 0..PROVEN as u64 + 1_000 {
            known.prove(account(of), Field::Nonce, hash(of / 100), U256::from(of));
        }
        assert!(known.count <= PROVEN);
        let value = |of: u64| known.value(account(of), Field::Nonce, hash(of / 100), u32::MAX);
        assert_eq!(value(0), None);
        assert_eq!(value(PROVEN as u64), Some(U256::from(PROVEN)));
    }
}
