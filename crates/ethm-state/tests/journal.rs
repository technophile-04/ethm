//! P10: after apply, revert and apply of another branch, the journal is the
//! one a clean apply of that branch gives, and every answer it has is the
//! answer of a plain replay.

use std::collections::BTreeMap;

use alloy_primitives::{Address, B256, U256, keccak256};
use ethm_core::{ChangeList, wire};
use ethm_state::{Advance, Field, Journal};
use serde_json::json;

/// A small repeatable source of numbers.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below
    }
}

/// `(account, slot, idx) -> value`, with few accounts and slots so that
/// blocks write over each other.
type Writes = BTreeMap<(u8, u8, u32), u64>;

#[derive(Clone)]
struct Block {
    number: u64,
    hash: B256,
    parent: B256,
    writes: Writes,
}

impl Block {
    fn child(numbers: &mut Numbers, parent: Option<&Block>) -> Self {
        let writes = (0..numbers.next(6))
            .map(|_| {
                let place = (
                    numbers.next(2) as u8,
                    numbers.next(3) as u8,
                    numbers.next(4) as u32,
                );
                (place, numbers.next(1_000))
            })
            .collect();
        Self {
            number: parent.map_or(100, |parent| parent.number + 1),
            hash: keccak256(numbers.next(u64::MAX).to_be_bytes()),
            parent: parent.map_or(B256::ZERO, |parent| parent.hash),
            writes,
        }
    }

    fn change_list(&self) -> ChangeList {
        let accounts: Vec<_> = (0..2u8)
            .map(|account| {
                let slots: Vec<_> = (0..3u8)
                    .map(|slot| {
                        let changes: Vec<_> = self
                            .writes
                            .range((account, slot, 0)..=(account, slot, u32::MAX))
                            .map(|((_, _, idx), value)| {
                                json!({ "index": format!("{idx:#x}"), "value": format!("{value:#x}") })
                            })
                            .collect();
                        json!({ "key": format!("{slot:#x}"), "changes": changes })
                    })
                    .filter(|slot| !slot["changes"].as_array().unwrap().is_empty())
                    .collect();
                json!({
                    "address": Address::repeat_byte(account),
                    "storageChanges": slots,
                    "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
                })
            })
            .collect();
        let rlp = wire::change_list_rlp(json!(accounts).to_string().as_bytes()).unwrap();
        ChangeList::unverified(&rlp).unwrap()
    }

    fn apply(&self, journal: &mut Journal) -> Advance {
        journal.advance(self.number, self.hash, self.parent, &self.change_list())
    }
}

/// The value a reader that replays the chain sees, or `None` before the
/// first write.
fn replay(chain: &[Block], at: usize, account: u8, slot: u8, after: u32) -> Option<U256> {
    chain[..=at]
        .iter()
        .enumerate()
        .flat_map(|(position, block)| {
            let last = if position == at { after } else { u32::MAX };
            block
                .writes
                .range((account, slot, 0)..=(account, slot, last))
        })
        .next_back()
        .map(|(_, value)| U256::from(*value))
}

fn ask(journal: &Journal, block: &Block, account: u8, slot: u8, after: u32) -> Option<U256> {
    let field = Field::Slot(U256::from(slot));
    journal.value(Address::repeat_byte(account), field, block.hash, after)
}

#[test]
fn a_reorg_leaves_the_journal_a_clean_apply_gives() {
    let mut reorgs = 0;
    for seed in 1..=400u64 {
        let mut numbers = Numbers(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut journal = Journal::new();
        let mut chain: Vec<Block> = Vec::new();
        for _ in 0..12 {
            // Every so often the next block forks off below the tip. One in
            // four of those goes back to blocks that were dropped before.
            if chain.len() > 1 && numbers.next(3) == 0 {
                let keep = 1 + numbers.next(chain.len() as u64 - 1) as usize;
                let dropped = chain.split_off(keep);
                if numbers.next(4) == 0 {
                    let detour = Block::child(&mut numbers, chain.last());
                    detour.apply(&mut journal);
                    chain.extend(dropped);
                    for block in &chain[keep..] {
                        block.apply(&mut journal);
                    }
                }
            }
            let block = Block::child(&mut numbers, chain.last());
            if let Advance::Reorged { ancestor, dropped } = block.apply(&mut journal) {
                reorgs += 1;
                assert_eq!(ancestor, block.number - 1);
                assert!(
                    dropped
                        .iter()
                        .all(|hash| journal.blocks().all(|b| b != *hash))
                );
            }
            chain.push(block);

            let mut clean = Journal::new();
            for block in &chain {
                block.apply(&mut clean);
            }
            assert_eq!(journal, clean, "seed {seed}");
        }
        for (at, block) in chain.iter().enumerate() {
            for (account, slot, after) in (0..2)
                .flat_map(|account| (0..3).map(move |slot| (account, slot)))
                .flat_map(|(account, slot)| [0, 1, 3, u32::MAX].map(|after| (account, slot, after)))
            {
                assert_eq!(
                    ask(&journal, block, account, slot, after),
                    replay(&chain, at, account, slot, after),
                    "seed {seed}"
                );
            }
        }
    }
    assert!(reorgs > 200, "only {reorgs} reorgs were tried");
}

/// Everything a reader does, in any order: it follows the tip, walks back,
/// proves values here and there, and sees reorgs, until old blocks are pushed
/// out. The journal may not know an answer, and it never has a wrong one.
#[test]
fn no_order_of_events_makes_a_wrong_answer() {
    /// What each slot held before the first block.
    fn held(chain: &[Block], at: usize, account: u8, slot: u8, after: u32) -> U256 {
        let start = 5_000 + u64::from(account) * 10 + u64::from(slot);
        replay(chain, at, account, slot, after).unwrap_or(U256::from(start))
    }
    let (mut known, mut reorgs, mut pushed_out) = (0, 0, 0);
    for seed in 1..=40u64 {
        let mut numbers = Numbers(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut chain: Vec<Block> = Vec::new();
        for _ in 0..200 {
            chain.push(Block::child(&mut numbers, chain.last()));
        }
        let mut journal = Journal::new();
        chain[199].apply(&mut journal);
        for step in 0..1_200 {
            let first = journal.blocks().next().unwrap();
            let first = chain.iter().position(|it| it.hash == first).unwrap();
            match numbers.next(16) {
                0..=6 => {
                    let block = Block::child(&mut numbers, chain.last());
                    block.apply(&mut journal);
                    chain.push(block);
                }
                7..=8 if first > 0 && journal.blocks().count() < 256 => {
                    chain[first - 1].apply(&mut journal);
                }
                9 => {
                    let far = 1 + numbers.next(6) as usize;
                    let keep = (chain.len() - far).max(first + 1);
                    chain.truncate(keep);
                    let block = Block::child(&mut numbers, chain.last());
                    let done = block.apply(&mut journal);
                    reorgs += usize::from(matches!(done, Advance::Reorged { .. }));
                    chain.push(block);
                }
                _ => {
                    // One before the first is a place to prove a value too.
                    let from = first.saturating_sub(1);
                    let at = from + numbers.next((chain.len() - from) as u64) as usize;
                    let (account, slot) = (numbers.next(2) as u8, numbers.next(3) as u8);
                    let value = held(&chain, at, account, slot, u32::MAX);
                    let place = Field::Slot(U256::from(slot));
                    journal.observe(Address::repeat_byte(account), place, chain[at].hash, value);
                }
            }
            pushed_out += usize::from(journal.blocks().count() == 256);
            for _ in 0..8 {
                let at = chain.len() - 1 - numbers.next(chain.len().min(300) as u64) as usize;
                let (account, slot) = (numbers.next(2) as u8, numbers.next(3) as u8);
                let after = [0, 1, 3, u32::MAX][numbers.next(4) as usize];
                if let Some(value) = ask(&journal, &chain[at], account, slot, after) {
                    known += 1;
                    let right = held(&chain, at, account, slot, after);
                    assert_eq!(value, right, "seed {seed}, step {step}, block {at}");
                }
            }
        }
    }
    assert!(known > 50_000, "only {known} answers were compared");
    assert!(reorgs > 1_000, "only {reorgs} reorgs were tried");
    assert!(pushed_out > 1_000, "only {pushed_out} times it was full");
}

/// Values that were proven stay right through a reorg: one proven on the
/// dropped branch is forgotten, and one from below it is not.
#[test]
fn a_proven_value_lives_as_long_as_its_block() {
    let block = |number: u64, parent: B256, value: Option<u64>| Block {
        number,
        hash: keccak256([number.to_be_bytes(), value.unwrap_or(0).to_be_bytes()].concat()),
        parent,
        writes: value.map(|value| ((0, 0, 2), value)).into_iter().collect(),
    };
    let first = block(100, B256::ZERO, None);
    let second = block(101, first.hash, Some(7));
    let third = block(102, second.hash, None);
    let mut journal = Journal::new();
    for block in [&first, &second, &third] {
        block.apply(&mut journal);
    }
    let (account, slot) = (Address::ZERO, Field::Slot(U256::ZERO));
    // Nothing says what the slot held before the write.
    assert_eq!(ask(&journal, &first, 0, 0, u32::MAX), None);
    journal.observe(account, slot, first.hash, U256::from(5));
    assert_eq!(ask(&journal, &first, 0, 0, 0), Some(U256::from(5)));
    assert_eq!(ask(&journal, &second, 0, 0, 1), Some(U256::from(5)));
    assert_eq!(ask(&journal, &second, 0, 0, 2), Some(U256::from(7)));

    // Slot 1 is written nowhere, so a proof at the tip covers every block.
    let unwritten = Field::Slot(U256::from(1));
    journal.observe(account, unwritten, third.hash, U256::from(9));
    assert_eq!(ask(&journal, &first, 0, 1, 0), Some(U256::from(9)));

    let other = block(101, first.hash, Some(8));
    assert_eq!(
        other.apply(&mut journal),
        Advance::Reorged {
            ancestor: 100,
            dropped: vec![third.hash, second.hash]
        }
    );
    assert_eq!(ask(&journal, &other, 0, 0, u32::MAX), Some(U256::from(8)));
    assert_eq!(ask(&journal, &other, 0, 0, 1), Some(U256::from(5)));
    assert_eq!(ask(&journal, &other, 0, 1, u32::MAX), None);
    assert_eq!(ask(&journal, &second, 0, 0, u32::MAX), None);
}

/// A long chain is cut at the old end, and what it wrote is still known.
#[test]
fn old_blocks_are_folded_into_what_was_there() {
    let mut numbers = Numbers(7);
    let mut chain: Vec<Block> = Vec::new();
    let mut journal = Journal::new();
    for _ in 0..400 {
        let block = Block::child(&mut numbers, chain.last());
        block.apply(&mut journal);
        chain.push(block);
    }
    let held = journal.blocks().count();
    assert_eq!(held, 256);
    for (at, block) in chain.iter().enumerate().skip(400 - held) {
        for (account, slot) in [(0, 0), (1, 2)] {
            assert_eq!(
                ask(&journal, block, account, slot, 1),
                replay(&chain, at, account, slot, 1)
            );
        }
    }
    assert_eq!(ask(&journal, &chain[0], 0, 0, u32::MAX), None);
}
