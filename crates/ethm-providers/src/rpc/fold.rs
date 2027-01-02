//! Many calls as one.
//!
//! `Multicall3` runs them all in one `eth_call`, so they see one state and take
//! one round trip, and each can fail by itself.

use std::sync::atomic::{AtomicU64, Ordering};

use alloy_primitives::{Address, U64, address};
use alloy_sol_types::{SolCall, sol};

use super::{Answer, Called, ContractCall, Rpc, by_hash};
use crate::{
    answers::Pinned,
    chain_rpc::{RpcCall, RpcError},
    failure::{Failure, reverted},
    parallel::in_parallel,
};
use serde_json::{Value, json};

/// `Multicall3`, which has this address on every chain that has it.
pub const MULTICALL3: Address = address!("cA11bde05977b3631167028862bE2a173976CA11");

/// The most calls in one. They share the gas a node gives to one `eth_call`,
/// so more of them are several folds in the same request.
const FOLD: usize = 100;

const METHOD: &str = "eth_call";

sol! {
    struct Call3 { address target; bool allowFailure; bytes callData; }
    struct Result3 { bool success; bytes returnData; }
    function aggregate3(Call3[] calls) returns (Result3[] results);
}

/// What is known of folding on this chain.
#[derive(Default)]
pub(super) struct Folds {
    /// `Multicall3` is not there up to this block. A later one can have it.
    missing_until: AtomicU64,
}

/// How several calls go out together.
pub(super) enum Together {
    /// In folds of at most [`FOLD`].
    Folded(Vec<ContractCall>),
    /// Beside each other in one request.
    Each(Vec<ContractCall>),
}

impl Together {
    /// What is sent.
    pub(super) fn iter(&self) -> std::slice::Iter<'_, ContractCall> {
        match self {
            Self::Folded(calls) | Self::Each(calls) => calls.iter(),
        }
    }
}

impl Rpc {
    /// Calls contracts, all at one block. They are one question to the node,
    /// and each has its own answer: one that fails takes no other with it.
    ///
    /// They share the gas of that question. One that reverts with nothing may
    /// have had too little of it, and is asked again alone. One that reverts
    /// with a reason is taken at its word.
    pub fn call_batch(&self, calls: &[ContractCall], at: Pinned) -> Vec<Answer<Called>> {
        self.calls_at(calls, at.number, &by_hash(at))
    }

    /// Calls contracts in many blocks, in one round trip, with the answers of
    /// each block in the order of its calls.
    pub fn call_in_blocks(
        &self,
        asked: &[(CallBlock, Vec<ContractCall>)],
    ) -> Vec<Vec<Answer<Called>>> {
        let alone = |(at, calls): &(CallBlock, Vec<ContractCall>)| {
            self.calls_at(calls, at.number(), &at.tag())
        };
        // Each block would have to be asked for by its number on its own.
        if self.takes_no_hash.load(Ordering::Relaxed) {
            return in_parallel(asked, alone);
        }
        let folded = asked.iter().map(|(at, calls)| {
            let together = self.together(calls, Some(at.number()));
            let sent: Vec<RpcCall> = together.iter().map(|it| it.at(&at.tag())).collect();
            (together, sent)
        });
        let folded: Vec<(Together, Vec<RpcCall>)> = folded.collect();
        let sent: Vec<RpcCall> = folded.iter().flat_map(|(_, sent)| sent.clone()).collect();
        let mut said = self.send_as_is(&sent).into_iter();
        let said = folded.into_iter().map(|(together, sent)| {
            let its: Vec<_> = said.by_ref().take(sent.len()).collect();
            (together, sent, its)
        });
        let said: Vec<_> = said.collect();
        let each = asked.iter().zip(said);
        each.map(|(one, (together, sent, said))| {
            // One that knows no such block, or no hash of one, is asked again
            // the way that a question about a single block is.
            match self.has_no_such_block(&sent, &said) {
                true => alone(one),
                false => {
                    let (at, calls) = one;
                    self.heard_together(calls, &together, said, at.number(), &at.tag())
                }
            }
        })
        .collect()
    }

    fn calls_at(&self, calls: &[ContractCall], number: u64, tag: &Value) -> Vec<Answer<Called>> {
        let asked = self.together(calls, Some(number));
        let sent: Vec<RpcCall> = asked.iter().map(|call| call.at(tag)).collect();
        let said = self.send(&sent);
        self.heard_together(calls, &asked, said, number, tag)
    }

    /// Chooses how calls go out together, at a block with this number when it
    /// is known.
    pub(super) fn together(&self, calls: &[ContractCall], number: Option<u64>) -> Together {
        let missing_until = self.folds.missing_until.load(Ordering::Relaxed);
        let folds = calls.len() > 1
            && calls.iter().all(|call| call.from.is_none())
            && number.map_or(missing_until == 0, |number| missing_until <= number);
        match folds {
            true => Together::Folded(calls.chunks(FOLD).map(fold).collect()),
            false => Together::Each(calls.to_vec()),
        }
    }

    /// Reads what [`Rpc::together`] sent, and asks what is left of it at the
    /// block.
    pub(super) fn heard_together(
        &self,
        calls: &[ContractCall],
        asked: &Together,
        said: Vec<Result<Box<serde_json::value::RawValue>, RpcError>>,
        number: u64,
        tag: &Value,
    ) -> Vec<Answer<Called>> {
        if let Together::Each(_) = asked {
            return said.into_iter().map(|said| self.called(said)).collect();
        }
        let mut answers: Vec<Option<Answer<Called>>> = Vec::with_capacity(calls.len());
        for (some, said) in calls.chunks(FOLD).zip(said) {
            answers.extend(self.unfold(some.len(), said, number));
        }
        // What the fold could not say is asked without one.
        let left =
            |(call, answer): (&ContractCall, &Option<_>)| answer.is_none().then(|| call.clone());
        let left: Vec<ContractCall> = calls.iter().zip(&answers).filter_map(left).collect();
        let mut alone = match left.is_empty() {
            true => Vec::new(),
            false => self.each(&left, tag),
        }
        .into_iter();
        let answer = |answer: Option<_>| answer.or_else(|| alone.next());
        answers.into_iter().filter_map(answer).collect()
    }

    /// Reads what a fold of `count` calls gave. `None` is a call that has to
    /// be asked by itself.
    fn unfold(
        &self,
        count: usize,
        said: Result<Box<serde_json::value::RawValue>, RpcError>,
        number: u64,
    ) -> Vec<Option<Answer<Called>>> {
        let returned = match self.called(said) {
            Ok(Called::Returned(returned)) => returned,
            // Together they used up the gas.
            Ok(Called::Reverted(_)) => return vec![None; count],
            Err(failed) if matches!(failed.failure, Failure::Refused(_)) => {
                return vec![None; count];
            }
            Err(failed) => return vec![Some(Err(failed)); count],
        };
        if returned.is_empty() {
            // An address with no code answers every call with nothing.
            let until = number.saturating_add(1);
            self.folds.missing_until.fetch_max(until, Ordering::Relaxed);
            return vec![None; count];
        }
        let results = aggregate3Call::abi_decode_returns(&returned).unwrap_or_default();
        if results.len() != count {
            return vec![None; count];
        }
        let one = |it: Result3| match (it.success, it.returnData.is_empty()) {
            (true, _) => Some(Ok(Called::Returned(it.returnData))),
            // A call that ran out of the gas they share looks like this, and
            // so does a bare `revert()`.
            (false, true) => None,
            (false, false) => Some(Ok(Called::Reverted(it.returnData))),
        };
        results.into_iter().map(one).collect()
    }

    /// Calls contracts in one request, each by itself.
    pub(super) fn each(&self, calls: &[ContractCall], tag: &Value) -> Vec<Answer<Called>> {
        let asked: Vec<RpcCall> = calls.iter().map(|call| call.at(tag)).collect();
        let said = self.send(&asked);
        said.into_iter().map(|said| self.called(said)).collect()
    }

    /// Reads the answer to an `eth_call`.
    pub(super) fn called(
        &self,
        said: Result<Box<serde_json::value::RawValue>, RpcError>,
    ) -> Answer<Called> {
        match said {
            Ok(said) => self
                .read_as(METHOD, &said, "a result")
                .map(Called::Returned),
            Err(error) => reverted(METHOD, &error)
                .map(Called::Reverted)
                .ok_or_else(|| self.failed(METHOD, &error)),
        }
    }
}

/// The block that some calls run in, when there are calls in many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallBlock {
    /// This block.
    At(Pinned),
    /// The one before it, for what was there when its first transaction ran.
    /// Only its number is known. When the block after it is asked by its hash
    /// beside it, that one says whether this is still its chain.
    Before(Pinned),
}

impl CallBlock {
    fn number(self) -> u64 {
        match self {
            Self::At(at) => at.number,
            Self::Before(at) => at.number.saturating_sub(1),
        }
    }

    fn tag(self) -> Value {
        match self {
            Self::At(at) => by_hash(at),
            Self::Before(_) => json!(U64::from(self.number())),
        }
    }
}

impl ContractCall {
    /// The question at a block.
    pub(super) fn at(&self, block: &Value) -> RpcCall {
        RpcCall {
            method: METHOD,
            params: json!([self.request(), block]),
        }
    }
}

fn fold(calls: &[ContractCall]) -> ContractCall {
    let calls = calls.iter().map(|call| Call3 {
        target: call.to,
        allowFailure: true,
        callData: call.data.clone(),
    });
    let calls = calls.collect();
    ContractCall::new(MULTICALL3, aggregate3Call { calls }.abi_encode())
}
