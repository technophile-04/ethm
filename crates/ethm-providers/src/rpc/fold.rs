//! Many calls as one.
//!
//! `Multicall3` runs them all in one `eth_call`, so they see one state and take
//! one round trip, and each can fail by itself.

use std::sync::atomic::{AtomicU64, Ordering};

use alloy_primitives::{Address, Bytes, address, hex};
use alloy_sol_types::{SolCall, sol};

use super::{Answer, Called, ContractCall, Rpc, by_hash};
use crate::{
    answers::Pinned,
    chain_rpc::{RpcCall, RpcError},
    failure::Failure,
};
use serde_json::json;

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

impl Rpc {
    /// Calls contracts, all at one block. They are one question to the node,
    /// and each has its own answer: one that fails takes no other with it.
    pub fn call_batch(&self, calls: &[ContractCall], at: Pinned) -> Vec<Answer<Called>> {
        let folds = calls.len() > 1
            && calls.iter().all(|call| call.from.is_none())
            && self.folds.missing_until.load(Ordering::Relaxed) <= at.number;
        if !folds {
            return self.each(calls, at);
        }
        let folded = calls.chunks(FOLD).map(|calls| request(&fold(calls), at));
        let said = self.send(folded.collect());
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
    fn unfold(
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
        let said = self.send(calls.iter().map(|call| request(call, at)).collect());
        said.into_iter().map(|said| self.called(said)).collect()
    }

    /// Reads the answer to an `eth_call`.
    fn called(&self, said: Result<Box<serde_json::value::RawValue>, RpcError>) -> Answer<Called> {
        match said {
            Ok(said) => self.read(METHOD, &said, "a result").map(Called::Returned),
            Err(error) => reverted(&error)
                .map(Called::Reverted)
                .ok_or_else(|| self.failed(METHOD, &error)),
        }
    }
}

fn request(call: &ContractCall, at: Pinned) -> RpcCall {
    RpcCall {
        method: METHOD,
        params: json!([call.request(), by_hash(at)]),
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

/// What a call reverted with, when the error is that it did. Geth and those
/// like it have a code for it, and the others say it.
fn reverted(error: &RpcError) -> Option<Bytes> {
    const WORDS: [&str; 3] = ["revert", "vm execution error", "invalid opcode"];
    let RpcError::Refused {
        code,
        message,
        data,
    } = error
    else {
        return None;
    };
    let message = message.to_ascii_lowercase();
    if *code != 3 && !WORDS.iter().any(|word| message.contains(word)) {
        return None;
    }
    // Nethermind puts `Reverted ` in front of the bytes.
    let data = data.as_deref().unwrap_or_default();
    let bytes = data.rsplit(' ').next().unwrap_or_default();
    Some(hex::decode(bytes).unwrap_or_default().into())
}
