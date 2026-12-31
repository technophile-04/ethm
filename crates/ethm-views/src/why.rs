//! Why a View moved: each step from the old value to the new one, with the
//! writes that made it.
//!
//! No transaction runs here. A Change List has each value after each block
//! access index, so the state at every point inside a block is known, and
//! the View is run there. Each step is the View's true value at a real point,
//! so the steps cannot add up to anything but the whole change.

use std::collections::BTreeSet;

use alloy_primitives::{Address, B256};
use ethm_core::Fact;
use ethm_state::{Listed, State, StatePoint};
use serde::{Deserialize, Serialize};

use crate::{
    env::BlockEnv,
    reads::{EnvReads, ReadSet, Staleness, staleness},
    run::{Outcome, ViewError, ViewEval, ViewSpec, eval},
};

/// What moved a View.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The block itself is another one, before any write in it. These are the
    /// things the View reads of it, and none when the rules of a fork changed.
    Env(EnvReads),
    /// The writes at one block access index.
    Writes {
        /// The index: 0 is before the first transaction, and transaction `n`
        /// of the block is `n + 1`.
        idx: u32,
        /// The id of each Fact that is a change of something the View reads.
        facts: Vec<B256>,
    },
}

/// One step of a View's change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CauseStep {
    /// What made it.
    pub cause: Cause,
    /// The View right before.
    pub before: Outcome,
    /// The View right after.
    pub after: Outcome,
}

/// A View's change between two points.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewDelta {
    /// Where the old value holds.
    pub from: StatePoint,
    /// Where the new value holds.
    pub to: StatePoint,
    /// The old value.
    pub old: Outcome,
    /// The new value.
    pub new: Outcome,
    /// Each step, in order. `None` when the change is real and no list that
    /// was served accounts for it, so nothing here names a cause.
    pub steps: Option<Vec<CauseStep>>,
}

/// A View followed over some blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Followed {
    /// The View at the end of the last block.
    pub last: ViewEval,
    /// Each block that moved it, oldest first.
    pub deltas: Vec<ViewDelta>,
    /// How many blocks touched nothing it reads, so it was not run there.
    pub skipped: usize,
}

/// Takes a View from the end of one block to the end of the next, and says
/// what moved it.
///
/// `facts` gives the Facts of the block about the accounts whose writes are to
/// be named. It is asked once, and only when a write moved the View, so only
/// then does the block have to be read whole.
pub fn advance<E: From<ViewError>>(
    state: &State,
    spec: &ViewSpec,
    prev: &ViewEval,
    block: &Listed,
    facts: impl FnOnce(&BTreeSet<Address>) -> Result<Vec<Fact>, E>,
) -> Result<(ViewEval, ViewDelta), E> {
    let from = StatePoint::end(block.header.parent_hash());
    let to = StatePoint::end(block.header.hash());
    debug_assert_eq!(prev.at, from, "a View goes one block at a time");
    let env = BlockEnv::new(state.chain(), &block.header, block.trusted);
    let before = state.at(from).map_err(ViewError::from)?;
    let inside = state.at(to).map_err(ViewError::from)?;
    // It mostly reads what it read last time.
    let ahead = before.fetch_ahead(&prev.reads.slots, &prev.reads.accounts());
    ahead.map_err(ViewError::from)?;

    // The state from before the block, in the block: the clock's step.
    let mut now = eval(before, &env, spec)?;
    let mut steps = Vec::new();
    if now.outcome != prev.outcome {
        steps.push(CauseStep {
            cause: Cause::Env(now.reads.env.with(prev.reads.env)),
            before: prev.outcome.clone(),
            after: now.outcome.clone(),
        });
    }
    // Then the state after each index that touches what the View reads by
    // then. A write can send it down another path that reads other things.
    let list = &block.change_list;
    let mut done = None;
    let mut moved: Vec<(usize, u32, ReadSet)> = Vec::new();
    while let Some(idx) = now
        .reads
        .touched_at(list)
        .into_iter()
        .find(|idx| done.is_none_or(|done| *idx > done))
    {
        done = Some(idx);
        let next = eval(inside.after(idx), &env, spec)?;
        if next.outcome != now.outcome {
            moved.push((steps.len(), idx, now.reads.clone()));
            steps.push(CauseStep {
                cause: Cause::Writes { idx, facts: vec![] },
                before: now.outcome,
                after: next.outcome.clone(),
            });
        }
        now = next;
    }
    // Nothing after the last of them touches the View, so it ends the block
    // like this. A list that no header commits to is no proof of that, and
    // the state at the end is, so there the View is run once more.
    let mut explained = true;
    if !block.committed {
        let ahead = inside.fetch_ahead(&now.reads.slots, &now.reads.accounts());
        ahead.map_err(ViewError::from)?;
        let end = eval(inside, &env, spec)?;
        explained = end.outcome == now.outcome;
        now = end;
    }
    now.at = to;

    if explained && !moved.is_empty() {
        let accounts = moved
            .iter()
            .flat_map(|(_, _, reads)| reads.touched_accounts(list))
            .collect();
        let facts = facts(&accounts)?;
        for (step, idx, reads) in moved {
            let cited = facts
                .iter()
                .filter(|fact| fact.at.idx == idx && reads.holds(fact))
                .map(|fact| fact.id())
                .collect();
            steps[step].cause = Cause::Writes { idx, facts: cited };
        }
    }
    let delta = ViewDelta {
        from,
        to,
        old: prev.outcome.clone(),
        new: now.outcome.clone(),
        steps: explained.then_some(steps),
    };
    Ok((now, delta))
}

/// Takes a View from the end of one block over the blocks after it.
///
/// A block that touches nothing the View read is skipped, and the answer is
/// the one a run after every block gives. `blocks` is a chain, oldest first,
/// that starts right after the block of `prev`.
pub fn follow<E: From<ViewError>>(
    state: &State,
    spec: &ViewSpec,
    prev: ViewEval,
    blocks: &[Listed],
    mut facts: impl FnMut(&Listed, &BTreeSet<Address>) -> Result<Vec<Fact>, E>,
) -> Result<Followed, E> {
    let mut followed = Followed {
        last: prev,
        deltas: Vec::new(),
        skipped: 0,
    };
    // Where the value was last run, when blocks were skipped since on the
    // word of a list that no header commits to.
    let mut unproven: Option<StatePoint> = None;
    let mut rules = None;
    for block in blocks {
        let env = BlockEnv::new(state.chain(), &block.header, block.trusted);
        let same_rules = match &rules {
            Some(before) => env.same_rules(before),
            None => {
                let before = state.header(block.header.parent_hash());
                let before = before.map_err(ViewError::from)?;
                env.same_rules(&BlockEnv::new(state.chain(), &before, block.trusted))
            }
        };
        rules = Some(env);
        if same_rules && staleness(&followed.last.reads, block) == Staleness::Fresh {
            if !block.committed {
                unproven.get_or_insert(followed.last.at);
            }
            followed.last.at = StatePoint::end(block.header.hash());
            followed.skipped += 1;
            continue;
        }
        if let Some(since) = unproven.take() {
            prove(state, spec, since, &mut followed)?;
        }
        let (last, delta) = advance(state, spec, &followed.last, block, |accounts| {
            facts(block, accounts)
        })?;
        followed.last = last;
        // A value that a list says moved and the state says did not has no
        // steps, and there is nothing to tell.
        let stepped = delta.steps.as_ref().is_some_and(|steps| !steps.is_empty());
        if delta.old != delta.new || stepped {
            followed.deltas.push(delta);
        }
    }
    if let Some(since) = unproven {
        prove(state, spec, since, &mut followed)?;
    }
    // A value that was carried here is worth what this block is: a trusted
    // header vouches for every block before it, and an untrusted one for
    // nothing.
    let here = state.at(followed.last.at).map_err(ViewError::from)?;
    followed.last.inputs = here.grade();
    Ok(followed)
}

/// Runs a View where it was carried to by lists nobody commits to. A value
/// that moved without a write in any of them is reported with no cause.
fn prove(
    state: &State,
    spec: &ViewSpec,
    since: StatePoint,
    followed: &mut Followed,
) -> Result<(), ViewError> {
    let header = state.header(followed.last.at.block)?;
    let proven = crate::run::eval_at(state, &header, spec)?;
    if proven.outcome != followed.last.outcome {
        followed.deltas.push(ViewDelta {
            from: since,
            to: proven.at,
            old: followed.last.outcome.clone(),
            new: proven.outcome.clone(),
            steps: None,
        });
    }
    followed.last = proven;
    Ok(())
}
