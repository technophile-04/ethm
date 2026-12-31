//! Logs over a range of blocks, in parts that a node accepts.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};

use alloy_primitives::{Address, B256, U64};
use serde_json::{Value, json};

use super::{Answer, Rpc};
use crate::{
    answers::{BlockRange, Log},
    chain_rpc::RpcCall,
    failure::{Failure, RpcFailure},
};

const METHOD: &str = "eth_getLogs";

/// The most parts to ask for in one request.
const TOGETHER: usize = 24;
/// The most parts of one question. A range that needs more is refused.
const PARTS: u64 = 2_000;

/// Which logs to look for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogFilter {
    /// Emitted by one of these contracts, or by any when there is none.
    pub addresses: Vec<Address>,
    /// For each place, one of these topics, or any when there is none.
    pub topics: Vec<Vec<B256>>,
}

/// How many blocks the last question took at once: one number for questions
/// that name a contract and one for those that do not, since nodes have
/// another limit for each. Zero is no limit.
///
/// It is where to start and no more. A node also counts the logs it finds, and
/// another contract can have fewer.
#[derive(Default)]
pub(super) struct Widths([AtomicU64; 2]);

impl Rpc {
    /// The logs of a range of blocks, in order. A range that the node refuses
    /// is halved until it does not, and the width it took is where the next
    /// question starts.
    pub fn logs(&self, filter: &LogFilter, range: BlockRange) -> Answer<Vec<Log>> {
        let known = &self.widths.0[usize::from(filter.addresses.is_empty())];
        let mut width = match known.load(Ordering::Relaxed) {
            0 => u64::MAX,
            width if range.parts_of(width) > PARTS => u64::MAX,
            width => width,
        };
        let mut found: BTreeMap<u64, Vec<Log>> = BTreeMap::new();
        // The last one is asked first.
        let mut open = vec![range];
        while !open.is_empty() {
            let parts = open
                .iter()
                .fold(0_u64, |parts, it| parts.saturating_add(it.parts_of(width)));
            if parts > PARTS {
                return Err(self.too_wide());
            }
            open = open.iter().flat_map(|it| it.parts(width)).collect();
            let asked = open.split_off(open.len().saturating_sub(TOGETHER));
            let calls = asked.iter().map(|part| RpcCall {
                method: METHOD,
                params: json!([filter.request(*part)]),
            });
            let said = self.send(calls.collect());
            for (part, said) in asked.into_iter().zip(said) {
                let failed = match said {
                    Ok(said) => {
                        found.insert(part.from, self.read_as(METHOD, &said, "those logs")?);
                        continue;
                    }
                    Err(error) => self.failed(METHOD, &error),
                };
                if failed.failure != Failure::RangeTooWide || part.blocks() < 2 {
                    return Err(failed);
                }
                let half = part.blocks().div_ceil(2);
                width = width.min(half);
                open.push(part);
            }
        }
        // No limit was seen when the whole range was taken at once.
        let took = if width == u64::MAX { 0 } else { width };
        known.store(took, Ordering::Relaxed);
        Ok(found.into_values().flatten().collect())
    }

    fn too_wide(&self) -> RpcFailure {
        RpcFailure {
            node: self.node(),
            method: METHOD,
            failure: Failure::RangeTooWide,
        }
    }
}

impl LogFilter {
    fn request(&self, range: BlockRange) -> Value {
        let mut request = json!({
            "fromBlock": U64::from(range.from),
            "toBlock": U64::from(range.to),
        });
        if !self.addresses.is_empty() {
            request["address"] = json!(self.addresses);
        }
        if !self.topics.is_empty() {
            let any_of = |topics: &Vec<B256>| match topics.is_empty() {
                true => Value::Null,
                false => json!(topics),
            };
            request["topics"] = self.topics.iter().map(any_of).collect();
        }
        request
    }
}
