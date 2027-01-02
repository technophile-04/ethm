//! Who is asked for what the node of a chain does not have any more, what is
//! asked of them, and what is kept of it (ADR 0020).

mod chain;
mod common;
mod questions;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use alloy_primitives::B256;
use chain::{ACCOUNT, Chain, HEAD, OTHER, TOKEN, places, window};
use common::Scratch;
use ethm_providers::{
    AskedArchive, BlockRange, BlockRef, ChainId, ChainRpc, ContractCall, Enough, EnsUniversal,
    Failure, HistoryProvider, LogFilter, NameProvider, NodeChoice, Pinned, ProviderError,
    RecentLogs, Rpc, RpcCall, RpcError, ToldCache,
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
    Rpc::new(own.clone(), cache)
        .on_chain(1)
        .with_archives(archives.collect())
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

/// What a node says of a transaction can leave out a part of where it is. That
/// is no transaction that waits for a block, and nothing else is made of it.
#[test]
fn a_part_of_a_place_is_no_place() {
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    for left_out in ["blockNumber", "blockHash", "transactionIndex"] {
        let mut chain = Chain::of(&[OLD]);
        chain.left_out = vec![left_out];
        let own = Node::of(OWN, chain);
        let failed = over(&own, &[], None).transaction(hash).unwrap_err();
        assert!(failed.to_string().contains("a part of where"), "{failed}");
    }
    let mut chain = Chain::of(&[OLD]);
    chain.left_out = vec!["blockNumber", "blockHash", "transactionIndex"];
    chain.receipts_from = HEAD;
    let waiting = over(&Node::of(OWN, chain), &[], None);
    assert_eq!(waiting.transaction(hash).unwrap().block(), None);
}

/// The answer to a name has no place to say who gave it. So no archive is asked
/// for one, whoever makes the lookup, and whatever the node says.
#[test]
fn a_name_is_asked_of_no_archive() {
    let gone = |call: &RpcCall| {
        (call.method == "eth_call").then(|| refused(-32000, "missing trie node 0xab (path )"))
    };
    let chain = Chain::of(&[OLD]);
    let (own, archive) = (
        Node::odd(OWN, chain.clone(), gone),
        Node::odd(ARCHIVE, chain, gone),
    );
    let rpc = Arc::new(over(&own, &[&archive], None));
    let ens = EnsUniversal::new(rpc.clone());
    let at = BlockRef::Number(OLD);
    ens.resolve("vitalik.eth", at).unwrap_err();
    ens.reverse(&[ACCOUNT], at).unwrap_err();
    assert!(own.count("eth_call") > 0);
    assert_eq!(archive.all(), 0);
    // The same question without a name goes there.
    let at = rpc.pin(at).unwrap();
    let _ = rpc.call(&ContractCall::new(OTHER, vec![0; 4]), at);
    assert_eq!(archive.count("eth_call"), 1);
}

/// A node that says of an old receipt that it is gone, as Geth does, and not
/// that there is none.
fn says_gone(chain: Chain) -> Arc<Node> {
    Node::odd(OWN, chain, |call| {
        (call.method == "eth_getTransactionReceipt")
            .then(|| refused(-32000, "missing trie node 0xab (path )"))
    })
}

/// A node that says its old receipts are gone told of the transaction all the
/// same. So its block stays the one that the node said, whoever is asked next.
#[test]
fn a_receipt_that_is_gone_is_held_to_its_block_like_one_that_is_missing() {
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let block = Pinned {
        number: OLD,
        hash: Chain::hash(OLD),
    };
    let chain = Chain::of(&[OLD]);
    let own = says_gone(chain.clone());
    // Another block of the same transaction, somebody who has no time, and
    // nobody at all.
    let other = Node::of(ARCHIVE, Chain::of(&[OLD + 1]));
    let busy = Node::odd(BUSY, chain.clone(), busy);
    for archives in [&[&other, &busy][..], &[]] {
        let rpc = over(&own, archives, None);
        let sent = rpc.transaction(hash).unwrap();
        assert_eq!(
            (sent.receipt.as_ref(), sent.block(), sent.is_final),
            (None, Some((block, 0)), Some(true))
        );
        assert!(rpc.asked_archives().iter().all(|it| !it.answered));
        // A search wants the receipt, and says that it is gone.
        let failed = rpc.mined(&[hash]).pop().unwrap().unwrap_err();
        assert_eq!(failed.failure, Failure::TooOld);
    }
    let archive = Node::of(ARCHIVE, chain);
    let rpc = over(&own, &[&archive], None);
    let sent = rpc.transaction(hash).unwrap();
    assert_eq!(sent.receipt.unwrap().block_hash, block.hash);
    assert_eq!(rpc.asked_archives(), [asked(ARCHIVE, true)]);
}

/// What an archive said is kept under its name alone. So the same node with
/// nobody behind it, which says that it has nothing, has nothing here either.
#[test]
fn what_an_archive_said_is_never_kept_as_the_word_of_the_node() {
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let at = Pinned {
        number: OLD,
        hash: Chain::hash(OLD),
    };
    // Everything of the old block is gone, and each question says so.
    let own = Node::odd(OWN, Chain::of(&[OLD]), |call| {
        let is_old = !matches!(call.params[0].as_str(), Some("finalized"));
        is_old.then(|| refused(-32000, "missing trie node 0xab (path )"))
    });
    let archive = Node::of(ARCHIVE, Chain::of(&[OLD]));
    let ask: [fn(&Rpc, B256, Pinned) -> bool; 5] = [
        |rpc, hash, _| rpc.transaction(hash).is_ok_and(|it| it.receipt.is_some()),
        |rpc, hash, _| rpc.mined(&[hash]).remove(0).is_ok(),
        |rpc, _, at| rpc.block(BlockRef::At(at)).is_ok(),
        |rpc, _, at| rpc.block_receipts(at).is_ok(),
        |rpc, _, at| {
            rpc.whole_block(BlockRef::At(at))
                .is_ok_and(|it| it.receipts.is_ok())
        },
    ];
    for (place, ask) in ask.into_iter().enumerate() {
        let home = Scratch::new(&format!("word{place}"));
        let rpc = over(&own, &[&archive], Some(&home));
        rpc.head(BlockRef::Finalized).unwrap();
        assert!(ask(&rpc, hash, at), "{place}");
        let files = home.files();
        assert!(!files.is_empty(), "{place}");
        let is_its = |it: &String| it.contains("/https___archive.example/");
        assert!(files.iter().all(is_its), "{place}: {files:?}");
        assert!(!ask(&over(&own, &[], Some(&home)), hash, at), "{place}");
        // Who has the archive behind it reads what it said, and says whose
        // word that is.
        let (again, before) = (over(&own, &[&archive], Some(&home)), archive.all());
        assert!(ask(&again, hash, at), "{place}");
        assert_eq!(again.asked_archives(), [asked(ARCHIVE, true)], "{place}");
        if place > 0 {
            assert_eq!(archive.all(), before, "{place}");
        }
    }
}

/// What is final is known from the same round trip, so the first look at an old
/// transaction keeps its receipt already.
#[test]
fn the_first_look_at_an_old_transaction_keeps_its_receipt() {
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let chain = Chain::of(&[OLD]);
    for own in [pruned(chain.clone()), says_gone(chain.clone())] {
        let archive = Node::of(ARCHIVE, chain.clone());
        let home = Scratch::new("first-look");
        let look = || {
            let rpc = over(&own, &[&archive], Some(&home));
            let sent = rpc.transaction(hash).unwrap();
            assert_eq!(rpc.asked_archives(), [asked(ARCHIVE, true)]);
            sent
        };
        let first = look();
        let files = home.files();
        let kept = format!("transactions/https___archive.example/1-{hash}-receipt.json");
        assert_eq!(files, [kept]);
        assert_eq!((look(), archive.all()), (first, 1));
    }
}

/// A node that had no old state for one command is asked first by the next one.
/// In one command it is not asked again for what is older still.
#[test]
fn each_search_asks_the_node_first() {
    let chain = Chain::of(&[5_000_000, 12_000_000, 26_000_000]);
    let (own, archive) = (pruned(chain.clone()), Node::of(ARCHIVE, chain));
    let all = over(&own, &[&archive], None);
    let search = |rpc: &Rpc| {
        let before = own.count("eth_getTransactionCount");
        let history = RecentLogs::over(rpc, None);
        let found = history.activity(1, ACCOUNT, window(), 3).unwrap();
        assert_eq!(places(&found.sent), [26_000_000, 12_000_000, 5_000_000]);
        own.count("eth_getTransactionCount") - before
    };
    let first = search(&all.for_command());
    assert!(first > 2);
    assert_eq!(search(&all.for_command()), first);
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
    assert!(
        has("transactions/https___archive.example/1-0x"),
        "{files:?}"
    );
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

/// What is kept stays what it was, so when it does not fit what the node says
/// now it is dropped, and the search has its answer: now and the next time.
#[test]
fn what_is_kept_is_dropped_when_what_is_said_now_contradicts_it() {
    let chain = Chain::of(&[5_000_000, 26_000_000]);
    let own = Node::of(OWN, chain);
    let wrong: [fn(&mut Value); 5] = [
        // A nonce that is higher than the newest one, and one that the node
        // gives for the same block.
        |it| it["nonces"]["7000000"] = json!(9),
        |it| it["nonces"][(HEAD - 64).to_string()] = json!(7),
        // A block that the transaction is not in, a transaction that there is
        // none of, and one of its own that is said to be of others.
        |it| it["sent"]["0"]["block_hash"] = json!(B256::ZERO),
        |it| it["sent"]["0"]["hash"] = json!(B256::ZERO),
        |it| it["used"]["0"] = json!(5_000_000),
    ];
    for (place, wrong) in wrong.into_iter().enumerate() {
        let home = Scratch::new(&format!("now{place}"));
        let range = BlockRange {
            from: HEAD - 63,
            to: HEAD,
        };
        let search = || {
            let rpc = over(&own, &[], Some(&home));
            let history = RecentLogs::over(&rpc, None);
            places(&history.activity(1, ACCOUNT, range, 5).unwrap().sent)
        };
        assert_eq!(search(), [26_000_000, 5_000_000]);
        let file = home
            .0
            .join(format!("accounts/https___own.example/1-{ACCOUNT:#x}.json"));
        let read = || -> Value { serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap() };
        let sound = read();
        let mut past = sound.clone();
        wrong(&mut past);
        std::fs::write(&file, past.to_string()).unwrap();
        for _ in 0..2 {
            assert_eq!(search(), [26_000_000, 5_000_000], "{place}");
            assert_eq!(read(), sound, "{place}");
        }
    }
}

/// That a nonce was used up by others follows from a block and from the nonces
/// around it, and is by the word of everybody who gave a part. Here an archive
/// is wrong about the nonces and the block is the node's own. So it is kept as
/// the word of neither, and the node alone finds its transaction all the same.
#[test]
fn a_nonce_that_others_used_up_is_by_the_word_of_who_gave_the_nonces() {
    let chain = Chain::of(&[OLD]);
    chain.is_final_from(0);
    let (own, archive) = (
        pruned(chain.clone()),
        Node::of(ARCHIVE, Chain::of(&[OLD + 2])),
    );
    let home = Scratch::new("used-by");
    let rpc = over(&own, &[&archive], Some(&home));
    let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 1);
    assert!(found.unwrap().sent.is_empty());
    assert_eq!(who_keeps_used(&home), [] as [&str; 0]);

    // By now it has the old state again.
    let rpc = over(&Node::of(OWN, chain), &[], Some(&home));
    let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 1);
    let found = found.unwrap();
    assert_eq!((places(&found.sent), found.older), (vec![OLD], None));
    assert_eq!(rpc.asked_archives(), []);
}

/// Those in whose name a nonce is kept that others used up.
fn who_keeps_used(home: &Scratch) -> Vec<&'static str> {
    let has_some = |node: &&str| {
        let node = node.replace([':', '/'], "_");
        let file = format!("accounts/{node}/1-{ACCOUNT:#x}.json");
        let Ok(past) = std::fs::read(home.0.join(file)) else {
            return false;
        };
        let past: Value = serde_json::from_slice(&past).unwrap();
        past["used"].as_object().is_some_and(|it| !it.is_empty())
    };
    [OWN, BUSY, ARCHIVE].into_iter().filter(has_some).collect()
}

/// The same with two archives: one has the nonces, and another one says that the
/// block has no transaction of the account. Without that one the transaction is
/// found. What one archive said alone is kept under its name.
#[test]
fn a_nonce_that_others_used_up_is_kept_only_as_the_word_of_one() {
    let without_old_blocks = |name, mut chain: Chain, keeps_from| {
        chain.keeps_from = keeps_from;
        Node::odd(name, chain, |call| {
            let at = call.params[0].as_str().unwrap_or_default();
            let at = u64::from_str_radix(at.trim_start_matches("0x"), 16);
            (call.method == "eth_getBlockByNumber" && at.is_ok_and(|it| it < HEAD - 127))
                .then(|| refused(-32000, "missing trie node 0xab (path )"))
        })
    };
    let chain = Chain::of(&[OLD]);
    chain.is_final_from(0);
    let own = without_old_blocks(OWN, chain.clone(), HEAD - 127);
    let has_nonces = without_old_blocks(ARCHIVE, chain.clone(), 0);
    let has_block = Node::of(BUSY, Chain::of(&[OLD + 2]));
    let home = Scratch::new("used-by-two");
    let search = |archives: &[&Arc<Node>], home| {
        let rpc = over(&own, archives, Some(home));
        let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 1);
        places(&found.unwrap().sent)
    };
    assert_eq!(search(&[&has_nonces, &has_block], &home), [] as [u64; 0]);
    assert_eq!(who_keeps_used(&home), [] as [&str; 0]);
    assert_eq!(search(&[&Node::of(ARCHIVE, chain)], &home), [OLD]);

    let mut chain = Chain::of(&[]);
    chain.used = vec![OLD];
    let archive = Node::of(ARCHIVE, chain.clone());
    let own = without_old_blocks(OWN, chain, HEAD - 127);
    own.chain.is_final_from(0);
    let home = Scratch::new("used-by-one");
    for _ in 0..2 {
        let rpc = over(&own, &[&archive], Some(&home));
        let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 1);
        assert!(found.unwrap().sent.is_empty());
        assert_eq!(who_keeps_used(&home), [ARCHIVE]);
        assert_eq!(archive.count("eth_getBlockByNumber"), 1);
    }
}

/// What is kept of older transactions is no answer when the search stopped
/// before them. So it says that it did, as it does with nothing kept.
#[test]
fn older_transactions_that_are_kept_and_not_given_are_still_said_to_be_missing() {
    let home = Scratch::new("kept-before-used");
    let search = |used: Vec<u64>, to: u64| {
        let mut chain = Chain::of(&[1_000, 9_000]);
        chain.used = used;
        let rpc = over(&Node::of(OWN, chain), &[], Some(&home));
        let range = BlockRange { from: to - 49, to };
        let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, range, 2);
        let found = found.unwrap();
        (places(&found.sent), found.older.map(|it| it.to_string()))
    };
    let used = |count: u64| (0..count).map(|it| 20_000 + 400_000 * it).collect();
    assert_eq!(search(used(66), 15_000), (vec![9_000, 1_000], None));
    let (sent, older) = search(used(66), HEAD);
    assert_eq!(sent, [] as [u64; 0]);
    let why = older.unwrap();
    assert!(why.contains("66 of its last nonces were used up"), "{why}");
}

/// A nonce goes up in the block that used it up. With one that is higher before
/// that block, or is no higher in it, the block was another one.
#[test]
fn a_nonce_that_others_used_up_is_held_to_the_nonces_that_are_said_now() {
    for (sent, used) in [(HEAD - 60, HEAD - 40), (HEAD - 10, HEAD - 55)] {
        let chain = Chain::of(&[sent]);
        chain.is_final_from(0);
        let home = Scratch::new("used-now");
        let file = format!("accounts/https___own.example/1-{ACCOUNT:#x}.json");
        let file = home.0.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let past = json!({ "nonces": { "0": 0 }, "used": { "0": used } });
        std::fs::write(&file, past.to_string()).unwrap();
        let rpc = over(&Node::of(OWN, chain), &[], Some(&home));
        let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 1);
        assert_eq!(places(&found.unwrap().sent), [sent]);
    }
}

/// When a transaction was kept and its receipt was not, the node is asked for
/// the receipt before anybody else, for it can have it by now.
#[test]
fn a_receipt_that_was_not_kept_is_asked_of_the_node_first() {
    const RECEIPT: &str = "eth_getTransactionReceipt";
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let chain = Chain::of(&[OLD]);
    for has_it in [true, false] {
        let home = Scratch::new("receipt-first");
        let rpc = over(&pruned(chain.clone()), &[], Some(&home));
        rpc.head(BlockRef::Finalized).unwrap();
        rpc.mined(&[hash]).remove(0).unwrap_err();
        let kept = [format!(
            "transactions/https___own.example/1-{hash}-transaction.json"
        )];
        assert_eq!(home.files(), kept);

        let own = match has_it {
            true => Node::of(OWN, chain.clone()),
            false => pruned(chain.clone()),
        };
        let archive = Node::of(ARCHIVE, chain.clone());
        let rpc = over(&own, &[&archive], Some(&home));
        let mined = rpc.mined(&[hash]).remove(0).unwrap();
        assert_eq!(mined.receipt.block_hash, Chain::hash(OLD));
        let of_archive = usize::from(!has_it);
        assert_eq!((own.count(RECEIPT), archive.all()), (1, of_archive));
        assert_eq!(rpc.asked_archives().len(), of_archive);
    }
}

/// What is kept of an archive and goes into no answer does not get it named.
#[test]
fn an_archive_whose_transaction_was_kept_alone_is_not_named() {
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let chain = Chain::of(&[OLD]);
    let own = Node::odd(OWN, chain.clone(), |call| {
        (call.params[0] != "finalized").then(|| refused(-32000, "missing trie node 0xab (path )"))
    });
    let mut without = chain.clone();
    without.receipts_from = HEAD;
    let home = Scratch::new("kept-alone");
    let rpc = over(&own, &[&Node::of(ARCHIVE, without)], Some(&home));
    rpc.head(BlockRef::Finalized).unwrap();
    rpc.mined(&[hash]).remove(0).unwrap_err();
    let kept = [format!(
        "transactions/https___archive.example/1-{hash}-transaction.json"
    )];
    assert_eq!(home.files(), kept);

    let archive = Node::of(ARCHIVE, chain.clone());
    let rpc = over(&Node::of(OWN, chain), &[&archive], Some(&home));
    rpc.mined(&[hash]).remove(0).unwrap();
    assert_eq!((rpc.asked_archives(), archive.all()), (vec![], 0));
}

/// A node that was wrong about a block is right by now. What was kept of the
/// transaction does not fit where it is found, so it is asked for again, and
/// the right one is kept.
#[test]
fn what_is_kept_of_a_transaction_is_held_to_where_it_is_found() {
    const BY_HASH: &str = "eth_getTransactionByHash";
    let (wrong, right) = (HEAD - 40, HEAD - 80);
    let range = BlockRange {
        from: HEAD - 59,
        to: HEAD,
    };
    // With what was kept of the account too, and with the transaction alone.
    for has_notes in [true, false] {
        let home = Scratch::new("found-again");
        let search = |at: u64| {
            let chain = Chain::of(&[at]);
            chain.is_final_from(0);
            let own = Node::of(OWN, chain);
            let rpc = over(&own, &[], Some(&home));
            let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, range, 1);
            (places(&found.unwrap().sent), own.count(BY_HASH))
        };
        assert_eq!(search(wrong), (vec![wrong], 1));
        if !has_notes {
            std::fs::remove_dir_all(home.0.join("accounts")).unwrap();
        }
        assert_eq!(search(right), (vec![right], 1), "{has_notes}");
        assert_eq!(search(right), (vec![right], 0), "{has_notes}");
    }
}

/// To look past nonces that others used up, more of them are looked at than
/// were asked for. That nobody has the state of those is no reason when there
/// are as many transactions as were asked for, and it is one when a newer
/// transaction was not found.
#[test]
fn older_state_that_is_gone_matters_only_when_something_is_missing() {
    let search = |own: Arc<Node>| {
        let rpc = over(&own, &[], None);
        let range = BlockRange {
            from: HEAD - 119,
            to: HEAD,
        };
        let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, range, 2);
        let found = found.unwrap();
        (places(&found.sent), found.older)
    };
    let mut chain = Chain::of(&[1_000, HEAD - 100, HEAD - 90]);
    chain.used = vec![HEAD - 80];
    let found = search(pruned(chain));
    assert_eq!(found, (vec![HEAD - 90, HEAD - 100], None));

    let mut chain = Chain::of(&[HEAD - 110, HEAD - 60, HEAD - 5]);
    chain.used = vec![HEAD - 3];
    chain.keeps_from = HEAD - 127;
    let own = Node::odd(OWN, chain, |call| {
        let at = call.params[1].as_str().unwrap_or_default();
        let at = u64::from_str_radix(at.trim_start_matches("0x"), 16).unwrap_or_default();
        (HEAD - 80..HEAD - 40)
            .contains(&at)
            .then(|| refused(-32000, "missing trie node 0xab (path )"))
    });
    let (found, older) = search(own);
    assert_eq!(found, [HEAD - 5, HEAD - 110]);
    assert!(matches!(older, Some(ProviderError::Node(it)) if it.failure == Failure::TooOld));
}

/// A node with no time for a transaction does not say that there is none, so
/// what is kept of where it is stays.
#[test]
fn what_is_kept_stays_when_the_node_has_no_time() {
    let chain = Chain::of(&[5_000_000]);
    let home = Scratch::new("no-time");
    let kept = format!("accounts/https___own.example/1-{ACCOUNT:#x}.json");
    let search = |own: Arc<Node>| {
        let rpc = over(&own, &[], Some(&home));
        let found = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 1);
        let past = std::fs::read(home.0.join(&kept)).unwrap();
        (found.unwrap(), past, own.count("eth_getTransactionCount"))
    };
    let (_, before, _) = search(Node::of(OWN, chain.clone()));
    std::fs::remove_dir_all(home.0.join("transactions")).unwrap();
    let (found, after, asked) = search(Node::odd(OWN, chain, |call| {
        (call.method == "eth_getTransactionByHash")
            .then(|| busy(call))
            .flatten()
    }));
    assert!(
        matches!(found.older, Some(ProviderError::Node(it)) if it.failure == Failure::RateLimited)
    );
    assert_eq!((found.sent.len(), after == before, asked), (0, true, 2));
}

/// An archive is named when something in the answer is by its word. That there
/// is a file of it is not enough.
#[test]
fn an_archive_whose_word_was_dropped_is_not_named() {
    let chain = Chain::of(&[HEAD - 30]);
    for (past, is_named) in [
        // Nothing, of a block after the question, and against the node's own.
        (json!({}), false),
        (json!({ "nonces": { (HEAD + 9).to_string(): 3 } }), false),
        (json!({ "nonces": { "0": 0, "9": 7 } }), false),
        (json!({ "nonces": { "0": 0 } }), true),
    ] {
        let home = Scratch::new("not-named");
        let file = format!("accounts/https___archive.example/1-{ACCOUNT:#x}.json");
        let file = home.0.join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, past.to_string()).unwrap();
        let (own, archive) = (
            Node::of(OWN, chain.clone()),
            Node::of(ARCHIVE, chain.clone()),
        );
        let rpc = over(&own, &[&archive], Some(&home));
        let history = RecentLogs::over(&rpc, None);
        let found = history.activity(1, ACCOUNT, window(), 1).unwrap();
        assert_eq!(places(&found.sent), [HEAD - 30]);
        let named = rpc.asked_archives();
        assert_eq!(!named.is_empty(), is_named, "{past}: {named:?}");
        assert_eq!(archive.all(), 0);
    }
}

/// When the newest block is answered by an archive too, that is its word and is
/// kept as such. So is that of each block that it gave.
#[test]
fn what_an_archive_said_in_a_search_is_kept_under_its_name() {
    let chain = Chain::of(&[5_000_000]);
    let own = Node::odd(OWN, chain.clone(), |call| {
        let is_final = call.params[0] == "finalized";
        (!is_final && call.method != "eth_getLogs")
            .then(|| refused(-32000, "missing trie node 0xab (path )"))
    });
    let archive = Node::of(ARCHIVE, chain);
    let home = Scratch::new("under-its-name");
    let rpc = over(&own, &[&archive], Some(&home));
    let to = HEAD - 100;
    let range = BlockRange { from: to - 49, to };
    let history = RecentLogs::over(&rpc, None);
    let found = history.activity(1, ACCOUNT, range, 5).unwrap();
    assert_eq!(places(&found.sent), [5_000_000]);
    let files = home.files();
    assert!(!files.is_empty());
    let is_its = |it: &String| it.contains("/https___archive.example/");
    assert!(files.iter().all(is_its), "{files:?}");
}

/// A search says that the next one goes on from there only when what it found
/// is there for it.
#[test]
fn a_search_that_could_keep_nothing_does_not_say_to_go_on() {
    let chain = Chain::of(&[5, 46_147, 5_000_000, 12_345_678]);
    let (own, archive) = (pruned(chain.clone()), Node::of(ARCHIVE, chain));
    let home = Scratch::new("no-room");
    // No directory can be made where there is a file.
    std::fs::create_dir_all(&home.0).unwrap();
    std::fs::write(home.0.join("accounts"), "").unwrap();
    let rpc = over(&own, &[&archive], Some(&home));
    let until = Instant::now() + Duration::from_millis(700);
    let history = RecentLogs::over(&rpc, Some(until));
    let found = history.activity(1, ACCOUNT, window(), 4).unwrap();
    let why = found.older.unwrap().to_string();
    assert!(why.ends_with("they were not found in time"), "{why}");
}

/// A daemon lives for hours, and more blocks are final after each of them. A
/// node that does not say how many for once takes nothing back.
#[test]
fn each_command_asks_how_much_is_final() {
    let hash = Chain::sent(HEAD - 30, ACCOUNT, 0);
    static IS_BUSY: AtomicBool = AtomicBool::new(false);
    let own = Node::odd(OWN, Chain::of(&[HEAD - 30]), |call| {
        let is_busy = call.params[0] == "finalized" && IS_BUSY.load(Relaxed);
        is_busy.then(|| refused(-32000, "no finalized block"))
    });
    let home = Scratch::new("final");
    let all = over(&own, &[], Some(&home));
    let search = || {
        let rpc = all.for_command();
        let history = RecentLogs::over(&rpc, None);
        history.activity(1, ACCOUNT, window(), 1).unwrap();
        let kept = format!("transactions/https___own.example/1-{hash}-receipt.json");
        home.files().contains(&kept)
    };
    assert!(!search());
    own.chain.is_final_from(0);
    assert!(search());
    let before = own.count("eth_getTransactionByHash");
    IS_BUSY.store(true, Relaxed);
    assert!(search());
    assert_eq!(own.count("eth_getTransactionByHash"), before);
}

/// One host can serve two chains, and a transaction can be on both of them with
/// one hash. What it did on the one is nothing that it did on the other.
#[test]
fn a_transaction_is_kept_for_its_chain() {
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let home = Scratch::new("chains");
    let on = |chain: Option<u64>, at: u64| {
        let own = Node::of(OWN, Chain::of(&[at]));
        let rpc = Rpc::new(own.clone(), Some(ToldCache::new(&home.0)));
        let rpc = chain.map_or_else(|| rpc.for_command(), |it| rpc.for_command().on_chain(it));
        rpc.head(BlockRef::Finalized).unwrap();
        let mined = rpc.mined(&[hash]).remove(0).unwrap();
        let block: u64 = mined.receipt.block_number.to();
        (block, own.count("eth_getTransactionByHash"))
    };
    assert_eq!((on(Some(1), OLD), on(Some(1), OLD)), ((OLD, 1), (OLD, 0)));
    assert_eq!(on(Some(10), OLD + 1), (OLD + 1, 1));
    // Where the chain is not known nothing is read, and nothing is kept.
    let files = home.files();
    assert_eq!(on(None, OLD + 2), (OLD + 2, 1));
    assert_eq!(home.files(), files);
}

/// A question that there is no time for is not asked, so it takes nobody's turn.
#[test]
fn a_question_out_of_time_takes_no_turn_of_an_archive() {
    let chain = Chain::of(&[OLD]);
    let (own, archive) = (pruned(chain.clone()), Node::of(ARCHIVE, chain));
    let rpc = over(&own, &[&archive], None);
    let hash = Chain::sent(OLD, ACCOUNT, 0);
    let hashes = vec![hash; 12];
    // All that goes out at once.
    rpc.mined(&hashes);
    let soon = || Some(Instant::now() + Duration::from_millis(20));
    for _ in 0..40 {
        rpc.until(soon()).transaction(hash).unwrap();
    }
    let start = Instant::now();
    assert!(rpc.transaction(hash).unwrap().receipt.is_some());
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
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

/// A block that is too old for the node can have more logs than an archive
/// gives. Then it is the archive that refuses them, and not the node.
#[test]
fn an_archive_that_refuses_logs_is_the_one_that_is_named() {
    let chain = Chain::of(&[OLD]);
    let own = Node::odd(OWN, chain.clone(), |call| {
        (call.method == "eth_getLogs").then(|| refused(-32000, "pruned history unavailable"))
    });
    let archive = Node::odd(ARCHIVE, chain, |call| {
        (call.method == "eth_getLogs")
            .then(|| refused(-32005, "query returned more than 10000 results"))
    });
    let one = BlockRange { from: OLD, to: OLD };
    let of_token = LogFilter {
        addresses: vec![TOKEN],
        ..LogFilter::default()
    };
    for (archives, node, failure) in [
        (&[&archive][..], ARCHIVE, Failure::RangeTooWide),
        (&[], OWN, Failure::TooOld),
    ] {
        let rpc = over(&own, archives, None);
        let failed = rpc.logs(&of_token, one).unwrap_err();
        assert_eq!((failed.node.as_str(), failed.failure), (node, failure));
    }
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

/// A search that is out of time says so, and not that there was enough. When
/// there is enough, that is why it ends, whatever a node said of older blocks.
#[test]
fn why_older_logs_are_left_out_is_what_it_was() {
    // Ten logs, and nothing of blocks before them.
    let mut chain = Chain::of(&[]);
    chain.transactions = (0..10).map(|it| (HEAD - it, OTHER, it, true)).collect();
    let own = Node::odd(OWN, chain, |call| {
        let from = call.params[0]["fromBlock"].as_str()?;
        let from = u64::from_str_radix(&from[2..], 16).unwrap();
        let is_one = call.params[0]["fromBlock"] == call.params[0]["toBlock"];
        (is_one && from < HEAD - 12).then(|| refused(-32000, "pruned history unavailable"))
    });
    let newest = |logs| {
        let rpc = Rpc::new(own.clone(), None);
        let logs = Some(logs);
        let some = Enough {
            logs,
            ..Enough::default()
        };
        let filter = LogFilter::default();
        let newest = rpc.newest_logs(&filter, last(90), some).unwrap();
        let why = newest.stopped.map(|it| it.failure);
        (newest.logs.len(), newest.from, why)
    };
    assert_eq!(newest(3), (3, HEAD - 2, None));
    assert_eq!(newest(20), (10, HEAD - 12, Some(Failure::TooOld)));

    let endless = Rpc::new(counting(usize::MAX, 0), None);
    let newest = endless.newest_logs(
        &LogFilter::default(),
        last(1_000_000),
        Enough {
            until: Some(Instant::now() + Duration::from_millis(200)),
            ..Enough::default()
        },
    );
    let newest = newest.unwrap();
    assert!(newest.from > HEAD - 1_000_000 && newest.logs.is_empty());
    let stopped = newest.stopped.unwrap();
    assert!(
        matches!(stopped.failure, Failure::Unreachable(_)),
        "{stopped}"
    );
}
