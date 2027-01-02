//! Nodes that keep all state and that anybody may ask, for what the node of a
//! chain does not have any more (ADR 0020).
//!
//! They are somebody's gift, and each of them counts. So they are asked for
//! little at a time and no faster than all of them take, and when one says that
//! it was too much the next one is asked.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{
    chain_rpc::{ChainRpc, RpcCall, RpcError},
    endpoint::{OUT_OF_TIME, is_over_in},
    failure::Failure,
    parallel::in_parallel,
    rpc::{Rpc, held},
};

/// Calls in one request. One of them takes no more without a key.
const BATCH: usize = 3;
/// The time that one request stands for, so that 22 calls go out in a second.
/// The strictest of them takes 25.
const EACH: Duration = Duration::from_millis(136);
/// How many requests go out at once after a rest.
const BURST: u32 = 4;
/// The most calls that go out at once after a rest. A search asks for no more
/// in one round trip.
pub(crate) const AT_ONCE: usize = BATCH * BURST as usize;

/// An archive that is asked no faster than it takes.
struct Paced {
    node: Arc<dyn ChainRpc>,
    /// When all that was sent so far is paid for.
    paid: Mutex<Option<Instant>>,
}

impl Paced {
    /// How long to wait until the next request may start. None when that is
    /// after `last_start`: then it does not start, and is not counted either.
    /// Who asks next would wait for nothing.
    fn turn(&self, last_start: Option<Instant>) -> Option<Duration> {
        let now = Instant::now();
        let mut paid = held(&self.paid);
        let from = paid.map_or(now, |paid| paid.max(now));
        let start = from.checked_sub(EACH * (BURST - 1));
        let wait = start.map_or(Duration::ZERO, |it| it.saturating_duration_since(now));
        if is_over_in(wait, last_start) {
            return None;
        }
        *paid = Some(from + EACH);
        Some(wait)
    }
}

impl ChainRpc for Paced {
    fn name(&self) -> String {
        self.node.name()
    }

    fn is_public(&self) -> bool {
        self.node.is_public()
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.send_until(calls, None)
    }

    fn send_until(
        &self,
        calls: &[RpcCall],
        last_start: Option<Instant>,
    ) -> Vec<Result<Box<RawValue>, RpcError>> {
        let is_over = AtomicBool::new(false);
        let some: Vec<&[RpcCall]> = calls.chunks(BATCH).collect();
        let ask = |calls: &&[RpcCall]| {
            let none = |error: RpcError| vec![Err(error); calls.len()];
            let too_much = || is_over.load(Ordering::Relaxed);
            if too_much() {
                return none(RpcError::Status(429));
            }
            let Some(wait) = self.turn(last_start) else {
                return none(RpcError::Silent(OUT_OF_TIME.into()));
            };
            thread::sleep(wait);
            // One that went before can have been too much by now.
            if too_much() {
                return none(RpcError::Status(429));
            }
            let said = self.node.send_until(calls, last_start);
            let too_often = |it: &Result<_, RpcError>| {
                let error = it.as_ref().err();
                error.is_some_and(|it| Failure::of("", it) == Failure::RateLimited)
            };
            if said.iter().any(too_often) {
                is_over.store(true, Ordering::Relaxed);
            }
            said
        };
        in_parallel(&some, ask).into_iter().flatten().collect()
    }
}

/// The archives behind a node. It is the same list for every command, and who
/// was asked is of one command.
#[derive(Clone, Default)]
pub(crate) struct Archives {
    nodes: Arc<Vec<Rpc>>,
    /// The one that had everything the last time.
    first: Arc<AtomicUsize>,
    /// The newest block whose state the node said in this command not to have.
    /// It is one more than its number, and zero when there is none.
    gone: Arc<AtomicU64>,
    asked: Arc<Mutex<BTreeMap<String, bool>>>,
}

/// An archive that a command asked beside its node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskedArchive {
    /// Its scheme and host.
    pub node: String,
    /// Whether something in the answer is by its word.
    pub answered: bool,
}

impl Archives {
    /// `open` makes of each what it is asked through.
    pub(crate) fn new(
        nodes: Vec<Arc<dyn ChainRpc>>,
        open: impl Fn(Arc<dyn ChainRpc>) -> Rpc,
    ) -> Self {
        let paced = nodes.into_iter().map(|node| {
            open(Arc::new(Paced {
                node,
                paid: Mutex::default(),
            }))
        });
        Self {
            nodes: Arc::new(paced.collect()),
            ..Self::default()
        }
    }

    /// The same for another command.
    pub(crate) fn for_command(&self) -> Self {
        Self {
            asked: Arc::default(),
            // The node is asked first, each time. It can have more by now, and
            // behind its name there can be another one.
            gone: Arc::default(),
            ..self.clone()
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub(crate) fn nodes(&self) -> &[Rpc] {
        &self.nodes
    }

    /// Those that were asked in this command, by their names.
    pub(crate) fn asked(&self) -> Vec<AskedArchive> {
        let asked = held(&self.asked);
        let one = |(node, answered): (&String, &bool)| AskedArchive {
            node: node.clone(),
            answered: *answered,
        };
        asked.iter().map(one).collect()
    }

    /// Notes that one was asked.
    pub(crate) fn note(&self, node: String, answered: bool) {
        *held(&self.asked).entry(node).or_default() |= answered;
    }

    /// Whether the node said in this command that it has no state from so long
    /// ago.
    pub(crate) fn has_gone(&self, block: u64) -> bool {
        block < self.gone.load(Ordering::Relaxed)
    }

    pub(crate) fn is_gone(&self, block: u64) {
        self.gone
            .fetch_max(block.saturating_add(1), Ordering::Relaxed);
    }

    /// The places of the archives, in the order in which to ask them.
    pub(crate) fn order(&self) -> impl Iterator<Item = usize> + use<> {
        let (first, count) = (self.first.load(Ordering::Relaxed), self.nodes.len());
        (0..count).map(move |step| (first + step) % count)
    }

    pub(crate) fn had_all(&self, at: usize) {
        self.first.store(at, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Takes a moment to say that it was asked too often.
    #[derive(Default)]
    struct TooOften(AtomicUsize);

    impl ChainRpc for TooOften {
        fn name(&self) -> String {
            "https://archive.example".into()
        }

        fn is_public(&self) -> bool {
            true
        }

        fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(20));
            vec![Err(RpcError::Status(429)); calls.len()]
        }
    }

    /// Requests that wait for their turn do not go out once one that went
    /// before them was too much.
    #[test]
    fn what_waits_for_its_turn_is_not_sent_after_a_limit() {
        let node = Arc::new(TooOften::default());
        let paced = Paced {
            node: node.clone(),
            paid: Mutex::default(),
        };
        let call = RpcCall {
            method: "eth_getLogs",
            params: json!([]),
        };
        let said = paced.send(&vec![call; AT_ONCE + 2 * BATCH]);
        assert_eq!(said.len(), AT_ONCE + 2 * BATCH);
        let is_limit = |it: &Result<_, RpcError>| matches!(it, Err(RpcError::Status(429)));
        assert!(said.iter().all(is_limit));
        let sent = node.0.load(Ordering::Relaxed);
        assert!(sent <= BURST as usize, "{sent}");
    }
}
