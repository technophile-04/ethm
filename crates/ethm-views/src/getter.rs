//! Whether a public function is a getter of one slot, and which.
//!
//! A name for a slot has to be earned. The function is run once, which shows
//! what it reads and how each slot was hashed. Then the identity test, in two
//! parts. The slot is read as other values, and what the function returns
//! must be that value every time, whole or in one fixed range of its bits.
//! And each other slot the function reads is changed too, while the slot
//! holds something: what comes back must still be the slot's own value.
//!
//! The second part is what tells a getter from arithmetic that changes
//! nothing today, such as a balance at a rate of one. A function that computes
//! anything fails, and stays a View.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::{B256, Bytes, U256, keccak256};
use ethm_eip8317::{BytesKeyEnc, HashOrder, SlotPath};
use ethm_state::StateReader;

use crate::{
    env::BlockEnv,
    run::{Outcome, RunError, ViewError, ViewEval, ViewSpec, run_ahead},
    source::{Source, ToldState},
    trial::{Place, Trials},
};

/// Random values per slot. One range of bits out of 256 agrees with a `bool`
/// by chance half the time, so a wrong one is left with odds of 2^-56.
const TRIALS: u64 = 64;
/// Random values among the changes of each other slot the function reads.
const OTHERS: u64 = 4;
/// How far from a hash a slot can be and still count from it: the largest
/// struct a getter returns a part of.
const NEAR: U256 = U256::from_limbs([1_024, 0, 0, 0]);
/// The most mapping levels.
const LEVELS: usize = 8;

/// A slot that a function returns unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetterSlot {
    /// The slot, in the storage of the contract that was asked.
    pub slot: U256,
    /// How it is reached, from what the run hashed.
    pub path: SlotPath,
    /// The lowest bit that is returned.
    pub lo: u16,
    /// How many bits are.
    pub bits: u16,
}

/// Why a function names no slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NotGetter {
    /// It gave no answer.
    #[error("the call fails")]
    Fails,
    /// It returned something else than one word.
    #[error("it does not return one word")]
    Shape,
    /// It reads the block or a balance, so its answer is no slot's.
    #[error("it reads more than storage")]
    MoreThanStorage,
    /// It returns none of the slots it reads as they are.
    #[error(
        "no slot it reads comes back unchanged, so it computes its answer (slots read: {slots}, accounts: {accounts})"
    )]
    Computed {
        /// The slots it read.
        slots: usize,
        /// The accounts it read any of.
        accounts: usize,
    },
    /// It returns a slot unchanged, and says nothing once another one it
    /// reads is changed. What that one decides is then not known.
    #[error("it gives no answer after any change of another slot it reads")]
    Unsettled,
    /// It returns a slot unchanged, and more than one reading fits how that
    /// slot was hashed.
    #[error("how its slot is reached can be read in more than one way")]
    Path,
}

/// What one call says about a function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetterProbe {
    /// The run.
    pub eval: ViewEval,
    /// The slot it is a getter of, or why it is only a View.
    pub getter: Result<GetterSlot, NotGetter>,
}

/// Runs a public function once and tests whether it returns one slot
/// unchanged.
///
/// A function can read other slots and still be a getter, if they only decide
/// whether it answers: USDT looks at `deprecated` before every read. So each
/// of them is changed too. An answer that comes must be the slot's value, and
/// one that does not come says nothing: a function that answers after no
/// change of a slot is not taken for a getter.
pub fn probe_getter(
    state: StateReader<'_>,
    env: &BlockEnv,
    call: &ViewSpec,
) -> Result<GetterProbe, ViewError> {
    probe(&state, env, call).map_err(RunError::proven)
}

/// The same on what a node says.
pub fn probe_told(
    state: &ToldState,
    env: &BlockEnv,
    call: &ViewSpec,
) -> Result<GetterProbe, RunError> {
    probe(state, env, call)
}

pub(crate) fn probe(
    state: &impl Source,
    env: &BlockEnv,
    call: &ViewSpec,
) -> Result<GetterProbe, RunError> {
    let eval = run_ahead(state, env, call)?;
    let getter = test(state, env, call, &eval)?;
    Ok(GetterProbe { eval, getter })
}

/// What a run with made-up values says.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Said {
    /// One word.
    Word(U256),
    /// Something of another shape.
    Other,
    /// Nothing: it failed, returned no bytes, or left for an account that
    /// only the made-up value names.
    Nothing,
}

/// The one word a run returned.
fn word(outcome: &Outcome) -> Option<U256> {
    match outcome {
        Outcome::Returned(bytes) if bytes.len() == 32 => Some(U256::from_be_slice(bytes)),
        _ => None,
    }
}

fn test(
    state: &impl Source,
    env: &BlockEnv,
    call: &ViewSpec,
    eval: &ViewEval,
) -> Result<Result<GetterSlot, NotGetter>, RunError> {
    let reads = &eval.reads;
    match &eval.outcome {
        Outcome::Returned(bytes) if bytes.is_empty() => return Ok(Err(NotGetter::Fails)),
        Outcome::Returned(_) if word(&eval.outcome).is_none() => return Ok(Err(NotGetter::Shape)),
        Outcome::Returned(_) => {}
        Outcome::Reverted(_) | Outcome::Halted(_) => return Ok(Err(NotGetter::Fails)),
    }
    if !reads.env.is_empty() || !reads.balances.is_empty() {
        return Ok(Err(NotGetter::MoreThanStorage));
    }
    let seed = state.point().block;
    let mut trials = Trials::new(state, env, call, reads);
    let mut run = |changed: &[(Place, U256)]| -> Result<Said, RunError> {
        Ok(match trials.run(changed)? {
            Some(Outcome::Returned(bytes)) if bytes.is_empty() => Said::Nothing,
            Some(ref returned @ Outcome::Returned(_)) => {
                word(returned).map_or(Said::Other, Said::Word)
            }
            _ => Said::Nothing,
        })
    };
    let mut found = None;
    for (account, slot) in &reads.slots {
        if *account != call.target {
            continue;
        }
        let mut ranges = Ranges::all();
        for trial in 0..TRIALS {
            let value = random(seed, *slot, trial);
            match run(&[((*account, *slot), value)])? {
                Said::Word(returned) => ranges.keep(value, returned),
                Said::Other | Said::Nothing => ranges = Ranges::default(),
            }
            if ranges.0.is_empty() {
                break;
            }
        }
        if let Some((lo, bits)) = ranges.only() {
            found = Some((*slot, lo, bits));
            break;
        }
    }
    let computed = NotGetter::Computed {
        slots: reads.slots.len(),
        accounts: reads.accounts().len(),
    };
    let Some((slot, lo, bits)) = found else {
        return Ok(Err(computed));
    };
    let place = (call.target, slot);

    // A random value is nearly always a huge one. What a contract holds is
    // not, and there a floor or a subtraction can show that a huge one hides.
    let held = [bits / 4, bits / 2].map(|size| sized(seed, slot, lo, bits, size.max(1)));
    for (value, part) in held {
        if run(&[(place, value)])? != Said::Word(part) {
            return Ok(Err(computed));
        }
    }
    // Zero can stand for "not set", and be refused.
    if !matches!(
        run(&[(place, U256::ZERO)])?,
        Said::Word(U256::ZERO) | Said::Nothing
    ) {
        return Ok(Err(computed));
    }

    for other in &reads.slots {
        if *other == place {
            continue;
        }
        let mut agreed = false;
        for changed in changes(
            state.slot(other.0, other.1).map_err(RunError::from)?,
            seed,
            other.1,
        ) {
            // With zero in the slot a product would be zero whatever the
            // other one holds.
            for (value, part) in held {
                match run(&[(place, value), (*other, changed)])? {
                    Said::Word(word) if word == part => agreed = true,
                    Said::Nothing => {}
                    Said::Word(_) | Said::Other => return Ok(Err(computed)),
                }
            }
        }
        if !agreed {
            return Ok(Err(NotGetter::Unsettled));
        }
    }
    Ok(match path(slot, &eval.preimages, &call.call, LEVELS) {
        Some(path) => Ok(GetterSlot {
            slot,
            path,
            lo,
            bits,
        }),
        None => Err(NotGetter::Path),
    })
}

/// What another slot is changed to: the values next to the one it has, those
/// that mean "none" and "one", and a bit in each byte, since nothing that
/// shares a slot is smaller. Large changes alone would not do: a subtraction
/// fails on them, and a limit that far away does not bind.
fn changes(real: U256, seed: B256, slot: U256) -> impl Iterator<Item = U256> {
    let one = U256::from(1);
    [
        U256::ZERO,
        one,
        real.wrapping_sub(one),
        real.wrapping_add(one),
    ]
    .into_iter()
    .chain((0..256).step_by(8).map(move |bit| real ^ (one << bit)))
    .chain((0..OTHERS).map(move |trial| random(seed, slot, trial)))
    .filter(move |changed| *changed != real)
}

/// A value whose range of bits holds a number of exactly `size` bits, and
/// that number. The bits around it are random.
fn sized(seed: B256, slot: U256, lo: u16, bits: u16, size: u16) -> (U256, U256) {
    let mask = U256::MAX >> (256 - usize::from(bits));
    let value = random(seed, slot, TRIALS + u64::from(size));
    let top = U256::from(1) << usize::from(size - 1);
    let part = (value & (top - U256::from(1))) | top;
    let lo = usize::from(lo);
    ((value & !(mask << lo)) | (part << lo), part)
}

/// A value nobody chose. It is made from the block's hash, so a second probe
/// of the same call tests the same values.
fn random(seed: B256, slot: U256, trial: u64) -> U256 {
    let mut bytes = [0; 72];
    bytes[..32].copy_from_slice(seed.as_slice());
    bytes[32..64].copy_from_slice(&slot.to_be_bytes::<32>());
    bytes[64..].copy_from_slice(&trial.to_be_bytes());
    keccak256(bytes).into()
}

/// The ranges of bits that every trial so far agrees with: a lowest bit, and
/// the most bits there can be from it.
#[derive(Default)]
struct Ranges(Vec<(u16, u16)>);

impl Ranges {
    fn all() -> Self {
        Self((0..256).map(|lo| (lo, 256 - lo)).collect())
    }

    fn keep(&mut self, value: U256, returned: U256) {
        self.0.retain_mut(|(lo, bits)| {
            let differs = (value >> usize::from(*lo)) ^ returned;
            *bits = (*bits).min(differs.trailing_zeros() as u16);
            // What is returned has nothing above the range.
            *bits > 0 && returned.bit_len() <= usize::from(*bits)
        });
    }

    fn only(self) -> Option<(u16, u16)> {
        let mut left = self.0.into_iter();
        left.next().filter(|_| left.next().is_none())
    }
}

/// How a slot is reached, from what the run hashed. `None` when the hash can
/// be read in two ways: a key and a position are both just words.
fn path(
    slot: U256,
    preimages: &BTreeMap<B256, Bytes>,
    call: &[u8],
    levels: usize,
) -> Option<SlotPath> {
    // The closest hash at or below the slot. A hash that is not there would
    // have been recorded, so without one the slot is a fixed position.
    let hashed = preimages
        .range(..=B256::from(slot))
        .next_back()
        .map(|(hash, bytes)| (slot - U256::from_be_bytes(hash.0), bytes))
        .filter(|(offset, _)| *offset <= NEAR);
    let Some((offset, bytes)) = hashed else {
        return Some(SlotPath::slot(slot));
    };
    let levels = levels.checked_sub(1)?;
    let words: BTreeSet<&[u8]> = call.get(4..)?.chunks_exact(32).collect();
    let from = |base: &[u8]| path(U256::from_be_slice(base), preimages, call, levels);
    let path = match bytes.len() {
        32 => from(bytes)?.deref(),
        64 => {
            let (first, second) = bytes.split_at(32);
            match (words.contains(first), words.contains(second)) {
                (true, false) => {
                    from(second)?.word_key(U256::from_be_slice(first), HashOrder::KeySlot)
                }
                (false, true) => {
                    from(first)?.word_key(U256::from_be_slice(second), HashOrder::SlotKey)
                }
                _ => return None,
            }
        }
        len if len > 32 => {
            let (key, base) = bytes.split_at(len - 32);
            let given = call.windows(key.len()).any(|part| part == key);
            given.then_some(())?;
            from(base)?.bytes_key(key, BytesKeyEnc::Raw, HashOrder::KeySlot)
        }
        _ => return None,
    };
    let path = path.plus(offset);
    (path.eval() == slot).then_some(path)
}
