//! Many calls as one.
//!
//! `Multicall3` runs them all in one `eth_call`, so they see one state and take
//! one round trip, and each can fail by itself.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloy_primitives::{Address, address};
use alloy_sol_types::{SolCall, sol};

use super::{Answer, Called, ContractCall, Rpc, by_hash};
use crate::{
    answers::Pinned,
    chain_rpc::{RpcCall, RpcError},
    failure::{Failure, reverted},
};
use serde_json::{Value, json};

/// `Multicall3`, which has this address on every chain that has it.
pub const MULTICALL3: Address = address!("cA11bde05977b3631167028862bE2a173976CA11");

/// The most calls in one. They share the gas a node gives to one `eth_call`,
/// so more of them are several folds in the same request.
pub(super) const FOLD: usize = 100;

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
    /// A contract sees another number than that of the block it runs in.
    other_numbers: AtomicBool,
}

impl Folds {
    /// Whether a fold can say which block it runs in.
    pub(super) fn name_their_block(&self) -> bool {
        self.missing_until.load(Ordering::Relaxed) == 0
            && !self.other_numbers.load(Ordering::Relaxed)
    }

    pub(super) fn cannot_name_their_block(&self) {
        self.other_numbers.store(true, Ordering::Relaxed);
    }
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
        let asked = self.together(calls, Some(at.number));
        let said = self.send(asked.iter().map(|call| call.at(&by_hash(at))).collect());
        self.heard_together(calls, &asked, said, at)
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
        at: Pinned,
    ) -> Vec<Answer<Called>> {
        if let Together::Each(_) = asked {
            return said.into_iter().map(|said| self.called(said)).collect();
        }
        let mut answers: Vec<Option<Answer<Called>>> = Vec::with_capacity(calls.len());
        for (some, said) in calls.chunks(FOLD).zip(said) {
            answers.extend(self.unfold(some.len(), said, at));
        }
        // What the fold could not say is asked without one.
        let left =
            |(call, answer): (&ContractCall, &Option<_>)| answer.is_none().then(|| call.clone());
        let left: Vec<ContractCall> = calls.iter().zip(&answers).filter_map(left).collect();
        let mut alone = match left.is_empty() {
            true => Vec::new(),
            false => self.each(&left, at),
        }
        .into_iter();
        let answer = |answer: Option<_>| answer.or_else(|| alone.next());
        answers.into_iter().filter_map(answer).collect()
    }

    /// Reads what a fold of `count` calls gave. `None` is a call that has to
    /// be asked by itself.
    pub(super) fn unfold(
        &self,
        count: usize,
        said: Result<Box<serde_json::value::RawValue>, RpcError>,
        at: Pinned,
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
            let until = at.number.saturating_add(1);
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
    pub(super) fn each(&self, calls: &[ContractCall], at: Pinned) -> Vec<Answer<Called>> {
        let said = self.send(calls.iter().map(|call| call.at(&by_hash(at))).collect());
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

impl ContractCall {
    /// The question at a block.
    pub(super) fn at(&self, block: &Value) -> RpcCall {
        RpcCall {
            method: METHOD,
            params: json!([self.request(), block]),
        }
    }
}

pub(super) fn fold(calls: &[ContractCall]) -> ContractCall {
    let calls = calls.iter().map(|call| Call3 {
        target: call.to,
        allowFailure: true,
        callData: call.data.clone(),
    });
    let calls = calls.collect();
    ContractCall::new(MULTICALL3, aggregate3Call { calls }.abi_encode())
}
