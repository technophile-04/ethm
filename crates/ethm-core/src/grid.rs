//! Keccak over many inputs at once.
//!
//! The search hashes millions of candidates a block and looks at almost none
//! of them again. This module hashes as many side by side as the processor
//! can, and hands each result to its caller in input order, so the width of
//! the processor never shows in an answer.

use alloc::vec::Vec;

use alloy_primitives::U256;
use ethm_eip8317::HashOrder;
use hybrid_array::{Array, typenum::Unsigned};
use keccak::{Backend, BackendClosure, Keccak, State1600};

/// A 32-byte word as the four lanes Keccak absorbs it in.
pub(crate) type Lanes = [u64; 4];

/// The last bit of the padding of an input that fits one block of
/// `keccak256`, in the last lane of its rate.
const PAD_END: u64 = 1 << 63;

#[inline(always)]
pub(crate) fn lanes(word: U256) -> Lanes {
    let limbs = word.as_limbs();
    [
        limbs[3].swap_bytes(),
        limbs[2].swap_bytes(),
        limbs[1].swap_bytes(),
        limbs[0].swap_bytes(),
    ]
}

#[inline(always)]
pub(crate) fn word(lanes: &Lanes) -> U256 {
    U256::from_limbs([
        lanes[3].swap_bytes(),
        lanes[2].swap_bytes(),
        lanes[1].swap_bytes(),
        lanes[0].swap_bytes(),
    ])
}

/// The first eight bytes of a hash as a number: enough to dismiss it.
#[inline(always)]
pub(crate) fn top(lanes: &Lanes) -> u64 {
    lanes[0].swap_bytes()
}

/// An input short enough for one block of `keccak256`: one word, or two.
type Input<'a> = (&'a Lanes, Option<&'a Lanes>);

/// Sets `state` to what it is once the input and its padding are absorbed.
#[inline(always)]
fn absorb(state: &mut State1600, (first, second): Input<'_>) {
    *state = [0; 25];
    state[..4].copy_from_slice(first);
    match second {
        Some(second) => {
            state[4..8].copy_from_slice(second);
            state[8] = 1;
        }
        None => state[4] = 1,
    }
    state[16] = PAD_END;
}

/// Hashes `inputs`, as many side by side as the processor can, and hands the
/// hashes to `out` in the order given.
#[inline(always)]
fn hash_all<'a>(inputs: impl Iterator<Item = Input<'a>>, out: impl FnMut(&Lanes)) {
    Keccak::new().with_backend(Task { inputs, out });
}

struct Task<I, O> {
    inputs: I,
    out: O,
}

impl<'a, I: Iterator<Item = Input<'a>>, O: FnMut(&Lanes)> BackendClosure for Task<I, O> {
    #[inline(always)]
    fn call_once<B: Backend>(mut self) {
        let permute = B::get_par_f1600();
        let width = B::ParSize1600::USIZE;
        let mut block: Array<State1600, B::ParSize1600> = Default::default();
        loop {
            let mut filled = 0;
            for (state, input) in block.iter_mut().zip(self.inputs.by_ref()) {
                absorb(state, input);
                filled += 1;
            }
            if filled == 0 {
                return;
            }
            permute(&mut block);
            for state in &block[..filled] {
                (self.out)(&[state[0], state[1], state[2], state[3]]);
            }
            if filled < width {
                return;
            }
        }
    }
}

/// One mapping level: every key at every base, all keys of the first base
/// first. `out` gets the positions of the base and the key with the hash.
#[inline(always)]
pub(crate) fn map(
    order: HashOrder,
    bases: &[Lanes],
    keys: &[Lanes],
    mut out: impl FnMut(usize, usize, &Lanes),
) {
    let (mut base, mut key) = (0, 0);
    let sink = |hash: &Lanes| {
        out(base, key, hash);
        key += 1;
        if key == keys.len() {
            (base, key) = (base + 1, 0);
        }
    };
    let grid = bases
        .iter()
        .flat_map(|base| keys.iter().map(move |key| (base, key)));
    match order {
        HashOrder::KeySlot => hash_all(grid.map(|(base, key)| (key, Some(base))), sink),
        HashOrder::SlotKey => hash_all(grid.map(|(base, key)| (base, Some(key))), sink),
    }
}

/// [`map`] with every hash kept, in the same order.
pub(crate) fn map_all(order: HashOrder, bases: &[Lanes], keys: &[Lanes]) -> Vec<Lanes> {
    let mut hashes = Vec::with_capacity(bases.len() * keys.len());
    map(order, bases, keys, |_, _, hash| hashes.push(*hash));
    hashes
}

/// `keccak256` of each word.
pub(crate) fn derefs(words: &[Lanes]) -> Vec<Lanes> {
    let mut hashes = Vec::with_capacity(words.len());
    hash_all(words.iter().map(|word| (word, None)), |hash| {
        hashes.push(*hash);
    });
    hashes
}

#[cfg(test)]
mod tests {
    use super::*;
    use ethm_eip8317::{KeyEnc, hash_key, hash_slot};

    /// Every width and both orders give the hashes the Slot Path gives, in
    /// input order, whatever is left over in the last block.
    #[test]
    fn a_grid_hashes_as_a_slot_path_does() {
        let words: Vec<U256> = (0..13u64)
            .map(|n| hash_slot(U256::from(n)).wrapping_add(U256::from(n)))
            .collect();
        let inputs: Vec<Lanes> = words.iter().map(|word| lanes(*word)).collect();
        for (bases, keys) in [(1, 1), (3, 5), (13, 13), (2, 0), (0, 2)] {
            for order in [HashOrder::KeySlot, HashOrder::SlotKey] {
                let hashes = map_all(order, &inputs[..bases], &inputs[..keys]);
                let expected: Vec<U256> = words[..bases]
                    .iter()
                    .flat_map(|base| {
                        words[..keys].iter().map(|key| {
                            hash_key(*base, &key.to_be_bytes::<32>(), KeyEnc::Word, order)
                        })
                    })
                    .collect();
                assert_eq!(hashes.iter().map(word).collect::<Vec<_>>(), expected);
            }
        }
        assert_eq!(
            derefs(&inputs).iter().map(word).collect::<Vec<_>>(),
            words
                .iter()
                .map(|word| hash_slot(*word))
                .collect::<Vec<_>>()
        );
    }
}
