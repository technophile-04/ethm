//! Who is asked for what the node of a chain does not have any more, what is
//! asked of them, and what is kept of it (ADR 0020).

mod chain;
mod common;
mod questions;

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use alloy_primitives::B256;
use chain::{ACCOUNT, Chain, HEAD, OTHER, places, window};
use common::Scratch;
use ethm_providers::{
    AskedArchive, BlockRange, ChainId, ChainRpc, Enough, Failure, HistoryProvider, LogFilter,
    NodeChoice, Pinned, ProviderError, RecentLogs, Rpc, RpcCall, RpcError, ToldCache,
};
use serde_json::{Value, json, value::RawValue};

/// A public node on a chain that remembers what it was asked. `odd` goes before
/// what the chain says.
struct Node {
    name: &'static str,
    chain: Chain,
    odd: fn(&RpcCall) -> Option<RpcError>,
    asked: Mutex<Vec<RpcCall>>,
}

impl Node {
    fn of(name: &'static str, chain: Chain) -> Arc<Self> {
        Self::odd(name, chain, |_| None)
    }

    fn odd(name: &'static str, chain: Chain, odd: fn(&RpcCall) -> Option<RpcError>) -> Arc<Self> {
        let asked = Mutex::default();
        Arc::new(Self {
            name,
            chain,
            odd,
            asked,
        })
    }

    /// How often it was asked this.
    fn count(&self, method: &str) -> usize {
        let asked = self.asked.lock().unwrap();
        asked.iter().filter(|it| it.method == method).count()
    }

    fn all(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl ChainRpc for Node {
    fn name(&self) -> String {
        self.name.into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.asked.lock().unwrap().extend_from_slice(calls);
        let answer = |call: &RpcCall| {
            if let Some(error) = (self.odd)(call) {
                return Err(error);
            }
            let asked = json!({ "method": call.method, "params": call.params });
            let said = self.chain.answer(&asked);
            let said = said.map_err(|(code, message)| refused(code, message))?;
            Ok(RawValue::from_string(said.to_string()).unwrap())
        };
        calls.iter().map(answer).collect()
    }
}

fn refused(code: i64, message: &str) -> RpcError {
    RpcError::Refused {
        code,
        message: message.into(),
        data: None,
        status: None,
    }
}

/// What Blast said to most calls on 2 January 2027.
fn busy(_: &RpcCall) -> Option<RpcError> {
    Some(refused(
        429,
        "Your app has exceeded its compute units per second capacity. If you have retries enabled, you can safely ignore this message.",
    ))
}

const OWN: &str = "https://own.example";
const BUSY: &str = "https://busy.example";
const ARCHIVE: &str = "https://archive.example";

/// A node that drops what is older than some blocks, as `publicnode` does.
fn pruned(mut chain: Chain) -> Arc<Node> {
    chain.keeps_from = HEAD - 127;
    chain.receipts_from = HEAD - 10_000;
    Node::of(OWN, chain)
}

fn over(own: &Arc<Node>, archives: &[&Arc<Node>], cache: Option<&Scratch>) -> Rpc {
    let cache = cache.map(|it| ToldCache::new(&it.0));
    let archives = archives.iter().map(|it| (*it).clone() as Arc<dyn ChainRpc>);
    Rpc::new(own.clone(), cache).with_archives(archives.collect())
}

fn asked(node: &str, answered: bool) -> AskedArchive {
    AskedArchive {
        node: node.into(),
        answered,
    }
}

const OLD: u64 = HEAD - 50_000;

/// `publicnode` has every transaction of mainnet and drops the receipts after
/// some days. Where the transaction is stays known.
#[test]
fn a_transaction_is_in_its_block_without_a_receipt_too() {
    let chain = Chain::of(&[OLD]);
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let own = pruned(chain.clone());
    let sent = over(&own, &[], None).transaction(hash).unwrap();
    let block = Pinned {
        number: OLD,
        hash: Chain::hash(OLD),
    };
    assert_eq!(
        (sent.receipt.as_ref(), sent.block()),
        (None, Some((block, 0)))
    );
    assert_eq!(sent.is_final, Some(true));

    // An archive has the receipt, and the next one is asked when the first has
    // no time for anybody.
    let (first, archive) = (
        Node::odd(BUSY, chain.clone(), busy),
        Node::of(ARCHIVE, chain),
    );
    let rpc = over(&own, &[&first, &archive], None);
    let sent = rpc.transaction(hash).unwrap();
    assert_eq!(sent.receipt.unwrap().block_hash, block.hash);
    assert_eq!(
        rpc.asked_archives(),
        [asked(ARCHIVE, true), asked(BUSY, false)]
    );
    // Nothing else is asked of them, and another command starts with nobody.
    assert_eq!(
        (archive.all(), rpc.for_command().asked_archives()),
        (1, vec![])
    );
}

/// One that says another block than the transaction is in does not have it.
#[test]
fn a_receipt_of_an_archive_is_held_to_the_block_of_its_transaction() {
    let chain = Chain::of(&[OLD]);
    let own = pruned(chain);
    // The same account and nonce in another block: the hash is the same one.
    let other = Node::of(ARCHIVE, Chain::of(&[OLD + 1]));
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let rpc = over(&own, &[&other], None);
    assert_eq!(rpc.transaction(hash).unwrap().receipt, None);
    assert_eq!(rpc.asked_archives(), [asked(ARCHIVE, false)]);
}

/// Only what the node does not have any more is asked of somebody else. What it
/// answers is its own, and so is a refusal for any other reason.
#[test]
fn an_archive_is_asked_only_for_what_is_gone() {
    let chain = Chain::of(&[OLD, HEAD - 3]);
    let (own, archive) = (pruned(chain.clone()), Node::of(ARCHIVE, chain.clone()));
    let rpc = over(&own, &[&archive], None);
    let at = |number| Pinned {
        number,
        hash: Chain::hash(number),
    };
    rpc.transaction(Chain::sent(HEAD - 3, ACCOUNT, 1)).unwrap();
    // No method of that name is there.
    assert!(rpc.balance(ACCOUNT, at(HEAD)).is_err());
    assert_eq!((archive.all(), rpc.asked_archives()), (0, vec![]));

    // A node that is too busy is not one that has nothing, either.
    let own = Node::odd(OWN, chain, busy);
    let rpc = over(&own, &[&archive], None);
    let failed = rpc.balance(ACCOUNT, at(OLD)).unwrap_err();
    assert_eq!(failed.failure, Failure::RateLimited);
    assert_eq!(archive.all(), 0);
}

/// Who names a node says who may learn of the question. So no archive stands
/// behind it, by whichever way it was named, and if it is the very node that is
/// built in.
#[test]
fn a_node_that_somebody_named_has_no_archives() {
    const BUILT_IN: &str = "https://ethereum-rpc.publicnode.com";
    let choose = |chain: Option<u64>, rpc: Option<&str>, set: Option<(&str, &str)>| {
        let variable = |name: &str| {
            let (it, value) = set?;
            (it == name).then(|| value.to_owned())
        };
        NodeChoice::new(chain.map(ChainId), rpc, variable).unwrap()
    };
    for named in [
        choose(None, Some(BUILT_IN), None),
        choose(Some(1), Some(BUILT_IN), None),
        choose(Some(8453), Some("https://node.example/key"), None),
        choose(Some(1), None, Some(("ETHM_RPC_MAINNET", BUILT_IN))),
        choose(None, None, Some(("ETH_RPC_URL", BUILT_IN))),
        choose(Some(1), Some("fixture:some.json"), None),
        choose(Some(31_337), None, None),
    ] {
        assert!(named.archives().is_empty(), "{named:?}");
    }
    for chain in [None, Some(1), Some(8453), Some(10)] {
        assert!(!choose(chain, None, None).archives().is_empty());
    }
    // Opening one that is built in asks nobody anything.
    let (profile, rpc) = choose(None, None, None).open(None).unwrap();
    assert_eq!((profile.chain_id, rpc.has_archives()), (1, true));
    let (_, rpc) = choose(Some(1), None, None).open(None).unwrap();
    assert!(rpc.has_archives() && rpc.asked_archives().is_empty());
    assert!(!rpc.alone().has_archives());
}

/// The older transactions of an account are found in the state that an archive
/// has. What is final is kept under the name of who said it, so that it is
/// asked for once.
#[test]
fn a_search_goes_on_where_the_last_one_ended() {
    let sent = [5, 46_147, 5_000_000, 12_345_678, 12_345_679, 26_000_000];
    let chain = Chain::of(&sent);
    let (own, archive) = (pruned(chain.clone()), Node::of(ARCHIVE, chain));
    let home = Scratch::new("search");
    let search = |within: Option<Duration>, most| {
        let rpc = over(&own, &[&archive], Some(&home));
        let until = within.map(|it| Instant::now() + it);
        let history = RecentLogs::over(&rpc, until);
        let found = history.activity(1, ACCOUNT, window(), most).unwrap();
        (found, rpc.asked_archives())
    };
    // Too little time for all of it. It says that the next one goes on.
    let (found, by) = search(Some(Duration::from_millis(900)), 5);
    let Some(ProviderError::Odd { problem, .. }) = found.older else {
        panic!("{:?}", found.older);
    };
    assert!(
        problem.ends_with("ask again to go on from there"),
        "{problem}"
    );
    assert_eq!(by, [asked(ARCHIVE, true)]);
    let first = archive.count("eth_getTransactionCount");

    let (found, _) = search(None, 5);
    let newest: Vec<u64> = sent.iter().rev().take(5).copied().collect();
    assert_eq!((places(&found.sent), found.older), (newest, None));
    let second = archive.count("eth_getTransactionCount") - first;
    assert!(second > 0 && first > 0);

    // All of it is there by now. Only the newest blocks are asked about, and
    // the answer still says whose word it is.
    let before = (own.count("eth_getTransactionByHash"), archive.all());
    let (again, by) = search(None, 5);
    assert_eq!(again.sent, found.sent);
    let after = (own.count("eth_getTransactionByHash"), archive.all());
    assert_eq!((before, by), (after, vec![asked(ARCHIVE, true)]));
    let files = home.files();
    let has = |start: &str| files.iter().any(|it| it.starts_with(start));
    assert!(has("accounts/https___archive.example/1-0x"));
    assert!(has("accounts/https___own.example/1-0x"));
    assert!(has("transactions/https___archive.example/0x"), "{files:?}");
}

/// A node that another one contradicts was wrong, or this one was. What was
/// kept of both is asked for again.
#[test]
fn what_is_kept_of_a_search_is_dropped_when_it_contradicts_itself() {
    let chain = Chain::of(&[5_000_000, 26_000_000]);
    let (own, archive) = (pruned(chain.clone()), Node::of(ARCHIVE, chain));
    let home = Scratch::new("contradicts");
    let search = || {
        let rpc = over(&own, &[&archive], Some(&home));
        let history = RecentLogs::over(&rpc, None);
        places(&history.activity(1, ACCOUNT, window(), 5).unwrap().sent)
    };
    assert_eq!(search(), [26_000_000, 5_000_000]);
    let files = home.files();
    let file = files
        .iter()
        .find(|it| it.contains("accounts/https___archive"));
    let file = home.0.join(file.unwrap());
    let mut past: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    past["nonces"]["7000000"] = json!(9);
    std::fs::write(&file, past.to_string()).unwrap();
    assert_eq!(search(), [26_000_000, 5_000_000]);
}

// --- Logs ---

/// What `publicnode` said on 2 January 2027 to a range of 10,000 blocks that
/// ends at its newest one, and to one of 9,000 blocks that is old.
const ARCHIVE_ONLY: &str =
    "Archive requests require a personal token. Get one at: https://crypto.allnodes.com/publicnode";

/// A node that takes 9,000 blocks at most and says that more of them are too
/// old, and that keeps the logs of the last 100,000.
struct Wide {
    name: &'static str,
    keeps: u64,
    most: u64,
    asked: Mutex<Vec<(u64, u64)>>,
}

impl Wide {
    fn new(name: &'static str, keeps: u64, most: u64) -> Arc<Self> {
        let asked = Mutex::default();
        Arc::new(Self {
            name,
            keeps,
            most,
            asked,
        })
    }
}

impl ChainRpc for Wide {
    fn name(&self) -> String {
        self.name.into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        let answer = |call: &RpcCall| {
            let end = |name: &str| {
                let number = call.params[0][name].as_str().unwrap();
                u64::from_str_radix(&number[2..], 16).unwrap()
            };
            let (from, to) = (end("fromBlock"), end("toBlock"));
            self.asked.lock().unwrap().push((from, to));
            let is_old = from < HEAD.saturating_sub(self.keeps);
            match is_old || to - from >= self.most {
                true => Err(refused(-32602, ARCHIVE_ONLY)),
                false => Ok(RawValue::from_string("[]".into()).unwrap()),
            }
        };
        calls.iter().map(answer).collect()
    }
}

fn last(blocks: u64) -> BlockRange {
    BlockRange {
        from: HEAD + 1 - blocks,
        to: HEAD,
    }
}

/// A range that is only too wide is cut, whatever the node calls it, and the
/// archives are not asked for it. Blocks that are gone are asked of them.
#[test]
fn a_range_that_is_called_too_old_is_cut_first() {
    let of_one = LogFilter {
        addresses: vec![OTHER],
        ..LogFilter::default()
    };
    let (own, archive) = (
        Wide::new(OWN, 100_000, 9_000),
        Wide::new(ARCHIVE, u64::MAX, 10_000),
    );
    let rpc = Rpc::new(own.clone(), None).with_archives(vec![archive.clone()]);
    assert_eq!(rpc.logs(&of_one, last(10_000)).unwrap(), []);
    assert_eq!(rpc.asked_archives(), []);
    assert!(archive.asked.lock().unwrap().is_empty());

    assert_eq!(rpc.logs(&of_one, last(120_000)).unwrap(), []);
    let of_archive = archive.asked.lock().unwrap().clone();
    assert!(!of_archive.is_empty());
    assert!(of_archive.iter().all(|it| it.0 < HEAD - 100_000));
    // With nobody behind it, that is why there is no answer.
    let alone = Rpc::new(own, None);
    let failed = alone.logs(&of_one, last(120_000)).unwrap_err();
    assert_eq!(failed.failure, Failure::TooOld);
}

/// A node that takes so many calls before it was asked too often, and some more
/// after a rest. It gives the logs of one block when no contract is named, like
/// `publicnode`.
struct Counting {
    left: Mutex<(usize, Instant)>,
    /// How many more each half a second.
    more: usize,
    most_at_once: Mutex<usize>,
    at_once: Mutex<usize>,
}

impl ChainRpc for Counting {
    fn name(&self) -> String {
        OWN.into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        {
            let mut now = self.at_once.lock().unwrap();
            *now += calls.len();
            let mut most = self.most_at_once.lock().unwrap();
            *most = (*most).max(*now);
        }
        std::thread::sleep(Duration::from_millis(5));
        let answer = |call: &RpcCall| {
            let params = &call.params[0];
            if params["fromBlock"] != params["toBlock"] {
                return Err(refused(-32701, "Please specify an address in your request"));
            }
            let mut left = self.left.lock().unwrap();
            if left.1.elapsed() > Duration::from_millis(500) {
                *left = (self.more, Instant::now());
            }
            match left.0.checked_sub(1) {
                None => Err(refused(-32005, "Rate limit exceeded.")),
                Some(less) => {
                    left.0 = less;
                    Ok(RawValue::from_string("[]".into()).unwrap())
                }
            }
        };
        let said = calls.iter().map(answer).collect();
        *self.at_once.lock().unwrap() -= calls.len();
        said
    }
}

fn counting(first: usize, more: usize) -> Arc<Counting> {
    Arc::new(Counting {
        left: Mutex::new((first, Instant::now())),
        more,
        most_at_once: Mutex::default(),
        at_once: Mutex::default(),
    })
}

/// Two filters over many blocks, as `--involving` asks. A node that takes one
/// block at a time is asked one request at a time, and again after a pause when
/// that was too much.
#[test]
fn a_node_that_was_asked_too_often_is_given_time() {
    let node = counting(40, 30);
    let rpc = Rpc::new(node.clone(), None);
    let filters = [vec![B256::ZERO], vec![]].map(|first| LogFilter {
        topics: vec![first, vec![B256::ZERO]],
        ..LogFilter::default()
    });
    let enough = Enough {
        until: Some(Instant::now() + Duration::from_secs(20)),
        ..Enough::default()
    };
    let ask = |filter: &LogFilter| rpc.newest_logs(filter, last(48), enough).unwrap();
    for newest in ethm_providers::in_parallel(&filters, ask) {
        assert_eq!((newest.from, newest.stopped), (HEAD - 47, None));
    }
    // The one call is how the other filter learns that it is such a node.
    assert!(*node.most_at_once.lock().unwrap() <= 24 + 1);
}

/// What came before a node takes no more is an answer, with the block that it
/// starts at and why it ends there. Who wants all of it is told that it is not.
#[test]
fn what_a_node_gave_before_it_took_no_more_is_kept() {
    let some = Enough {
        until: Some(Instant::now() + Duration::from_secs(20)),
        ..Enough::default()
    };
    let rpc = Rpc::new(counting(30, 0), None);
    let newest = rpc
        .newest_logs(&LogFilter::default(), last(5_000), some)
        .unwrap();
    assert_eq!(newest.from, HEAD - 29);
    let stopped = newest.stopped.unwrap();
    assert_eq!(stopped.failure, Failure::RateLimited);

    let rpc = Rpc::new(counting(30, 0), None);
    let failed = rpc.logs(&LogFilter::default(), last(100)).unwrap_err();
    assert_eq!(failed.failure, Failure::RateLimited);
}
