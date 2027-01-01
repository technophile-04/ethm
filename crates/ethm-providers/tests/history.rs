//! What an account did: from recorded blocks, and from what a node alone can
//! tell.

mod common;
mod questions;
#[path = "../src/served.rs"]
mod served;

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, U256, address, keccak256};
use common::rpc;
use ethm_providers::{
    BlockRange, BlockRef, Enough, Failure, HistoryProvider, LiveRpc, Log, LogFilter, Mined,
    ProviderError, RecentLogs, RecordedHistory, Rpc,
};
use serde_json::{Value, json};
use served::Served;

fn blocks(from: u64, to: u64) -> BlockRange {
    BlockRange { from, to }
}

// --- What a recording knows ---

/// Everything in a recorded block.
fn mined(rpc: &Rpc, at: ethm_providers::Pinned) -> Vec<Mined> {
    let block = rpc.block(BlockRef::At(at)).unwrap();
    let receipts = rpc.block_receipts(at).unwrap();
    let all = block.transactions.into_iter().zip(receipts);
    all.map(|(transaction, receipt)| Mined {
        transaction,
        receipt,
    })
    .collect()
}

#[test]
fn an_account_has_the_transactions_it_had_to_do_with() {
    let (rpc, _, at) = rpc("hoodi-block");
    let all = mined(&rpc, at);
    let history = RecordedHistory::new(560_048, blocks(at.number, at.number), all.clone());
    let asked = blocks(at.number - 50, at.number);
    let sender = all[0].transaction.from;
    let is_its = |it: &&Mined| it.transaction.from == sender;
    let sent = all.iter().filter(is_its).count();
    let activity = history.activity(560_048, sender, asked, 100).unwrap();
    // It says how far it looked, which is not as far as it was asked.
    assert_eq!(activity.range, blocks(at.number, at.number));
    assert_eq!(activity.sent.len(), sent);
    assert!(!activity.more);
    let none = history.activity(560_048, sender, asked, 0).unwrap();
    assert!(none.sent.is_empty() && none.more);
    let nobody = Address::repeat_byte(0x11);
    let activity = history.activity(560_048, nobody, asked, 100).unwrap();
    assert!(activity.sent.is_empty() && activity.received.is_empty());
    let elsewhere = history.activity(1, sender, asked, 100).unwrap();
    assert!(elsewhere.sent.is_empty());
}

/// Whoever has the transactions can have them in any order.
#[test]
fn the_newest_transactions_are_given_whatever_order_they_came_in() {
    let (rpc, _, at) = rpc("hoodi-block");
    let mut all = mined(&rpc, at);
    let newest = all.last().unwrap().clone();
    all.reverse();
    let mut older = all[0].clone();
    older.receipt.block_number = alloy_primitives::U64::from(at.number - 1);
    older.transaction.hash = B256::ZERO;
    all.insert(0, older);
    let range = blocks(at.number - 1, at.number);
    let history = RecordedHistory::new(560_048, range, all);
    let sender = newest.transaction.from;
    let activity = history.activity(560_048, sender, range, 1).unwrap();
    assert_eq!(activity.sent, [newest]);
}

// --- What a node alone can tell ---

const ACCOUNT: Address = address!("00000000000000000000000000000000000acc07");
const TOKEN: Address = address!("0000000000000000000000000000000000070ce4");
const OTHER: Address = address!("00000000000000000000000000000000000074e4");
const HEAD: u64 = 26_750_000;

/// A chain with a few transactions in it, behind HTTP.
#[derive(Clone)]
struct Chain {
    /// Block, sender, nonce, and whether it moves a token to the account.
    transactions: Vec<(u64, Address, u64, bool)>,
    /// The first block that the node has the state of.
    keeps_from: u64,
    /// The most blocks it gives logs of when no contract is named.
    logs_of: u64,
    has_receipts: bool,
}

impl Chain {
    fn of(sent: &[u64]) -> Self {
        let sent = (0..).zip(sent);
        Self {
            transactions: sent
                .map(|(nonce, at)| (*at, ACCOUNT, nonce, false))
                .collect(),
            keeps_from: 0,
            logs_of: 1,
            has_receipts: true,
        }
    }

    fn hash(number: u64) -> B256 {
        keccak256(number.to_be_bytes())
    }

    /// Every seventh block is missed, so a time is not a number of blocks.
    fn time(number: u64) -> u64 {
        (number + number / 7) * 12
    }

    fn sent(block: u64, from: Address, nonce: u64) -> B256 {
        keccak256(
            (block, from, nonce)
                .1
                .into_word()
                .0
                .map(|it| it ^ (nonce as u8 + 1)),
        )
    }

    fn block(&self, number: u64) -> Value {
        let of = self.transactions.iter().filter(|it| it.0 == number);
        let transactions = of.map(|it| self.transaction(it));
        json!({
            "number": format!("{number:#x}"), "hash": Self::hash(number),
            "parentHash": Self::hash(number.wrapping_sub(1)), "timestamp": format!("{:#x}", Self::time(number)), "gasUsed": "0x0",
            "gasLimit": "0x1", "miner": Address::ZERO, "transactions": transactions.collect::<Vec<_>>(),
        })
    }

    fn transaction(&self, (block, from, nonce, _): &(u64, Address, u64, bool)) -> Value {
        json!({
            "hash": Self::sent(*block, *from, *nonce), "from": from, "to": OTHER, "value": "0x1",
            "input": "0x", "gas": "0x5208", "nonce": format!("{nonce:#x}"),
        })
    }

    fn logs(&self, (block, from, nonce, moves): &(u64, Address, u64, bool)) -> Vec<Value> {
        let log = json!({
            "address": TOKEN,
            "topics": [
                keccak256("Transfer(address,address,uint256)"), from.into_word(), ACCOUNT.into_word()
            ],
            "data": B256::from(U256::ONE), "blockNumber": format!("{block:#x}"),
            "blockHash": Self::hash(*block), "transactionHash": Self::sent(*block, *from, *nonce),
            "transactionIndex": "0x0", "logIndex": format!("{nonce:#x}"),
        });
        moves.then_some(log).into_iter().collect()
    }

    fn receipt(&self, it: &(u64, Address, u64, bool)) -> Value {
        let (block, from, nonce, _) = it;
        json!({
            "transactionHash": Self::sent(*block, *from, *nonce), "transactionIndex": "0x0",
            "blockNumber": format!("{block:#x}"), "blockHash": Self::hash(*block), "from": from,
            "to": OTHER, "status": "0x1", "gasUsed": "0x5208", "logs": self.logs(it),
        })
    }

    fn answer(&self, call: &Value) -> Result<Value, (i64, &'static str)> {
        let params = &call["params"];
        let number = |it: &Value| u64::from_str_radix(&it.as_str().unwrap()[2..], 16).unwrap();
        let by_hash = |hash: &Value| {
            let is_it =
                |it: &&(u64, Address, u64, bool)| json!(Self::sent(it.0, it.1, it.2)) == *hash;
            *self.transactions.iter().find(is_it).unwrap()
        };
        Ok(match call["method"].as_str().unwrap() {
            "eth_getTransactionCount" => {
                let at = number(&params[1]);
                if at < self.keeps_from {
                    return Err((-32000, "missing trie node"));
                }
                let its = self
                    .transactions
                    .iter()
                    .filter(|it| it.1 == ACCOUNT && it.0 <= at);
                json!(format!("{:#x}", its.count()))
            }
            "eth_getBlockByNumber" => self.block(number(&params[0])),
            "eth_getTransactionByHash" => self.transaction(&by_hash(&params[0])),
            "eth_getTransactionReceipt" => self.receipt(&by_hash(&params[0])),
            "eth_getBlockReceipts" if self.has_receipts => {
                let at = number(&params[0]);
                let of = self.transactions.iter().filter(|it| it.0 == at);
                json!(of.map(|it| self.receipt(it)).collect::<Vec<_>>())
            }
            "eth_getLogs" => {
                let filter = &params[0];
                let (from, to) = (number(&filter["fromBlock"]), number(&filter["toBlock"]));
                if to - from + 1 > self.logs_of {
                    // One that has none without a name says so, and another
                    // has a limit. The parts are halves for the second only.
                    return Err(match self.logs_of {
                        0 | 1 => (-32701, "Please specify an address in your request"),
                        _ => (-32005, "query exceeds max block range"),
                    });
                }
                let topics = filter["topics"].as_array().cloned().unwrap_or_default();
                let takes = |log: &Value| {
                    let mut each = topics.iter().zip(log["topics"].as_array().unwrap());
                    each.all(|(any, it)| any.is_null() || any.as_array().unwrap().contains(it))
                };
                let inside = self
                    .transactions
                    .iter()
                    .filter(|it| (from..=to).contains(&it.0));
                json!(
                    inside
                        .flat_map(|it| self.logs(it))
                        .filter(takes)
                        .collect::<Vec<_>>()
                )
            }
            _ => return Err((-32601, "method not found")),
        })
    }

    /// The node of this chain, and what counts its round trips.
    fn serve(self) -> (Rpc, Served) {
        let served = Served::by(move |_, body| {
            let asked: Value = serde_json::from_slice(body).unwrap();
            let one = |call: &Value| {
                let mut said = json!({ "jsonrpc": "2.0", "id": call["id"] });
                match self.answer(call) {
                    Ok(result) => said["result"] = result,
                    Err((code, message)) => {
                        said["error"] = json!({ "code": code, "message": message });
                    }
                }
                said
            };
            let said = match asked.as_array() {
                Some(all) => json!(all.iter().map(one).collect::<Vec<_>>()),
                None => one(&asked),
            };
            (200, said.to_string())
        });
        (Rpc::new(Arc::new(LiveRpc::new(&served.url)), None), served)
    }
}

fn window() -> BlockRange {
    blocks(HEAD - 49, HEAD)
}

fn places(all: &[Mined]) -> Vec<u64> {
    all.iter().map(|it| it.receipt.block_number.to()).collect()
}

fn methods(served: &Served) -> BTreeMap<String, usize> {
    let mut methods = BTreeMap::new();
    for body in served.bodies() {
        let body: Value = serde_json::from_slice(&body).unwrap();
        let one = [body.clone()];
        for call in body.as_array().map_or(&one[..], |all| all) {
            *methods
                .entry(call["method"].as_str().unwrap().into())
                .or_default() += 1;
        }
    }
    methods
}

/// Tokens that came in are found by their logs, and what the account sent by
/// its nonce, though it moved no token.
#[test]
fn recent_transactions_are_found_with_no_index() {
    let mut chain = Chain::of(&[HEAD - 30, HEAD - 2]);
    chain.transactions.push((HEAD - 7, OTHER, 0, true));
    // It is too old to count.
    chain.transactions.push((HEAD - 90, OTHER, 1, true));
    let (rpc, _) = chain.serve();
    let activity = RecentLogs::over(&rpc, None)
        .activity(1, ACCOUNT, window(), 5)
        .unwrap();
    assert_eq!(places(&activity.sent), [HEAD - 2, HEAD - 30]);
    assert_eq!(places(&activity.received), [HEAD - 7]);
    assert_eq!(activity.tokens, [TOKEN]);
    assert_eq!((activity.more, activity.older), (false, None));
}

/// A node that keeps no old state says so once. What it does have is given.
#[test]
fn a_node_without_old_state_is_asked_for_it_once() {
    let mut chain = Chain::of(&[1_000, 20_000, HEAD - 10]);
    chain.keeps_from = HEAD - 127;
    let (rpc, served) = chain.clone().serve();
    let activity = RecentLogs::over(&rpc, None)
        .activity(1, ACCOUNT, window(), 5)
        .unwrap();
    assert_eq!(places(&activity.sent), [HEAD - 10]);
    let Some(ProviderError::Node(gone)) = &activity.older else {
        panic!("{activity:?}");
    };
    assert_eq!(gone.failure, Failure::TooOld);
    // One look at the state of long ago, two at the ends of the window, and one
    // at each block inside it.
    assert_eq!(methods(&served)["eth_getTransactionCount"], 3 + 49);

    // With nothing in the window, that one look is all.
    chain.transactions.pop();
    let (rpc, served) = chain.serve();
    let activity = RecentLogs::over(&rpc, None)
        .activity(1, ACCOUNT, window(), 5)
        .unwrap();
    assert!(activity.sent.is_empty() && activity.older.is_some());
    assert_eq!(methods(&served)["eth_getTransactionCount"], 3);
}

/// The last five of a long life are found in a few round trips, whether they
/// are far from each other or in one block.
#[test]
fn a_node_with_all_state_leads_to_older_transactions() {
    for sent in [
        vec![5, 17, 46_147, 5_000_000, 12_345_678, 12_345_679, 26_000_000],
        vec![1, 2, 3, 4, 5, 6],
        vec![900_000, 900_000, 900_000],
        vec![HEAD - 49, HEAD],
        (0..40).map(|it| 8_000_000 + it * 31).collect(),
    ] {
        let (rpc, _) = Chain::of(&sent).serve();
        let start = rpc.round_trips();
        let activity = RecentLogs::over(&rpc, None)
            .activity(1, ACCOUNT, window(), 5)
            .unwrap();
        let newest: Vec<u64> = sent.iter().rev().take(5).copied().collect();
        assert_eq!(places(&activity.sent), newest);
        assert_eq!(activity.older, None);
        // Two for the logs, one that probes, six that look, and two that fetch.
        // The widest question for logs is refused once for each filter.
        let took = rpc.round_trips() - start;
        assert!(took <= 4 + 1 + 6 + 2, "{sent:?} took {took}");
    }
}

#[test]
fn a_search_that_is_out_of_time_says_so() {
    let mut chain = Chain::of(&[5_000_000]);
    chain.logs_of = 50;
    let rpc = odd_node(chain, |call, _| {
        if call["method"] == "eth_getTransactionCount" {
            std::thread::sleep(Duration::from_millis(600));
        }
    });
    let soon = Some(Instant::now() + Duration::from_millis(500));
    let activity = RecentLogs::over(&rpc, soon)
        .activity(1, ACCOUNT, window(), 5)
        .unwrap();
    assert!(activity.sent.is_empty());
    let why = activity.older.unwrap().to_string();
    assert!(why.contains("not found in time"), "{why}");
}

/// How often a node is asked for one thing or for three when a question starts
/// with so long to go, and why there is no answer. The node takes `slow` to say
/// this, whatever it is asked.
fn asked_so_often(
    three: bool,
    until: Option<Duration>,
    slow: Duration,
    said: (u16, Value),
) -> (usize, String) {
    let served = Served::by(move |_, body| {
        let mut call: Value = serde_json::from_slice(body).unwrap();
        if call["params"][0] != "latest" {
            std::thread::sleep(slow);
            let mut answer = said.1.clone();
            answer["id"] = call["id"].clone();
            return (said.0, answer.to_string());
        }
        call["params"][0] = json!(format!("{HEAD:#x}"));
        let head = Chain::of(&[]).answer(&call).unwrap();
        (200, json!({ "id": call["id"], "result": head }).to_string())
    });
    let rpc = Rpc::new(Arc::new(LiveRpc::new(&served.url)), None);
    let head = rpc.head(BlockRef::Latest).unwrap().pinned();
    let before = served.bodies().len();
    let rpc = rpc.until(until.map(|it| Instant::now() + it));
    let why = match three {
        false => rpc.nonce(ACCOUNT, head).unwrap_err(),
        true => rpc.whole_block(BlockRef::At(head)).unwrap_err(),
    };
    (served.bodies().len() - before, why.to_string())
}

/// Many nodes answer to one name. One that does not have the newest block yet
/// calls a transaction in it too old, for it knows of no newer one.
#[test]
fn a_receipt_that_a_node_does_not_have_yet_is_asked_for_again() {
    let chain = Chain::of(&[HEAD]);
    let hash = Chain::sent(HEAD, ACCOUNT, 0);
    let refused = "Archive requests require a personal token.";
    for too_old in [true, false] {
        let chain = chain.clone();
        let asked = Arc::new(AtomicUsize::new(0));
        let served = Served::by({
            let asked = asked.clone();
            move |_, body| {
                let call: Value = serde_json::from_slice(body).unwrap();
                let said = match asked.fetch_add(1, Ordering::Relaxed) {
                    0 if too_old => json!({ "error": { "code": -32602, "message": refused } }),
                    0 => json!({ "result": null }),
                    _ => json!({ "result": chain.answer(&call).unwrap() }),
                };
                let mut said = said;
                said["id"] = call["id"].clone();
                (200, said.to_string())
            }
        });
        let rpc = Rpc::new(Arc::new(LiveRpc::new(&served.url)), None);
        let receipts = rpc.receipts(&[hash]);
        assert_eq!(receipts[0].as_ref().unwrap().transaction_hash, hash);
        assert_eq!(asked.load(Ordering::Relaxed), 2);
    }
}

/// To ask again is to ask. What a node said first is the answer when there is
/// no time to ask it once more, or to ask it in another way.
#[test]
fn nothing_is_asked_again_out_of_time() {
    let error = |code: i64, why: &str| json!({ "error": { "code": code, "message": why } });
    let (quick, slow) = (Duration::ZERO, Duration::from_millis(400));
    for (three, status, said, takes, words) in [
        // It does not have the newest block yet, and is asked in a moment.
        (
            false,
            200,
            error(-32000, "header not found"),
            quick,
            "header not found",
        ),
        // It is busy, and is asked after a pause.
        (false, 503, json!({}), quick, "503"),
        // It takes no hash, and is asked by the number.
        (
            false,
            200,
            error(-32602, "invalid block"),
            slow,
            "invalid block",
        ),
        // It takes one question at once and no more.
        (true, 200, error(-32600, "no batches"), slow, "ran out"),
    ] {
        let asked = |until| asked_so_often(three, until, takes, (status, said.clone()));
        let (times, why) = asked(Some(Duration::from_millis(200)));
        assert_eq!(times, 1, "{words}: {why}");
        assert!(why.contains(words), "{words}: {why}");
        assert!(asked(None).0 > 1, "{words}");
    }
}

/// Whoever is out of time before the first question asks none, and not for
/// whole blocks in place of logs.
#[test]
fn nothing_is_asked_once_the_time_is_over() {
    let over = Some(Instant::now());
    for logs_of in [0, 50] {
        let mut chain = Chain::of(&[HEAD - 30, HEAD - 2]);
        chain.logs_of = logs_of;
        let (rpc, served) = chain.serve();
        let why = RecentLogs::over(&rpc, over).activity(1, ACCOUNT, window(), 5);
        let why = why.unwrap_err().to_string();
        assert!(why.contains("time for it ran out"), "{why}");
        let enough = Enough {
            until: over,
            ..Enough::default()
        };
        let why = rpc.newest_logs(&LogFilter::default(), window(), enough);
        assert!(matches!(why.unwrap_err().failure, Failure::Unreachable(_)));
        assert_eq!(methods(&served), BTreeMap::new());
    }
    // It can be over by the time that the node refused.
    let mut chain = Chain::of(&[]);
    chain.logs_of = 0;
    let asked = Arc::new(AtomicUsize::new(0));
    let served = Served::by({
        let asked = asked.clone();
        move |_, body| {
            asked.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(600));
            let call: Value = serde_json::from_slice(body).unwrap();
            let (code, message) = chain.answer(&call).unwrap_err();
            let said = json!({ "jsonrpc": "2.0", "id": call["id"],
                "error": { "code": code, "message": message } });
            (200, said.to_string())
        }
    });
    let rpc = Rpc::new(Arc::new(LiveRpc::new(&served.url)), None);
    let enough = Enough {
        until: Some(Instant::now() + Duration::from_millis(500)),
        ..Enough::default()
    };
    let one = blocks(HEAD, HEAD);
    let why = rpc.newest_logs(&LogFilter::default(), one, enough);
    assert!(why.unwrap_err().to_string().contains("ran out"));
    assert_eq!(asked.load(Ordering::Relaxed), 1);
}

#[test]
fn an_account_that_never_sent_anything_has_no_older_transactions() {
    let mut chain = Chain::of(&[]);
    chain.keeps_from = HEAD - 127;
    let (rpc, _) = chain.serve();
    let activity = RecentLogs::over(&rpc, None)
        .activity(1, ACCOUNT, window(), 5)
        .unwrap();
    assert_eq!((activity.sent.len(), activity.older), (0, None));
}

/// The node of a chain that says one method in another way.
fn odd_node(chain: Chain, odd: fn(&Value, &mut Value)) -> Rpc {
    let served = Served::by(move |_, body| {
        let asked: Value = serde_json::from_slice(body).unwrap();
        let one = |call: &Value| {
            let mut result = chain.answer(call).unwrap();
            odd(call, &mut result);
            json!({ "jsonrpc": "2.0", "id": call["id"], "result": result })
        };
        let said = match asked.as_array() {
            Some(all) => json!(all.iter().map(one).collect::<Vec<_>>()),
            None => one(&asked),
        };
        (200, said.to_string())
    });
    let rpc = Rpc::new(Arc::new(LiveRpc::new(&served.url)), None);
    // It serves for as long as the test runs.
    std::mem::forget(served);
    rpc
}

/// A transaction is looked for by the number of its block. When its receipt is
/// of another one, that is not the chain that was looked at.
#[test]
fn a_transaction_is_of_the_block_that_it_was_found_in() {
    let mut chain = Chain::of(&[HEAD - 30]);
    chain.logs_of = 50;
    let ask = |chain: &Chain, odd| {
        let rpc = odd_node(chain.clone(), odd);
        RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 5)
    };
    assert_eq!(ask(&chain, |_, _| {}).unwrap().sent.len(), 1);
    let moved: fn(&Value, &mut Value) = |call, it| {
        if call["method"] == "eth_getTransactionReceipt" {
            it["blockHash"] = json!(B256::ZERO);
            for log in it["logs"].as_array_mut().unwrap() {
                log["blockHash"] = json!(B256::ZERO);
            }
        }
    };
    let why = ask(&chain, moved).unwrap_err().to_string();
    assert!(why.contains("not of the block"), "{why}");
    // Nor is one that its hash gives another nonce or another sender.
    let other_nonce: fn(&Value, &mut Value) = |call, it| {
        if call["method"] == "eth_getTransactionByHash" {
            it["nonce"] = json!("0x9");
        }
    };
    let other_sender: fn(&Value, &mut Value) = |call, it| {
        if ["eth_getTransactionByHash", "eth_getTransactionReceipt"]
            .contains(&call["method"].as_str().unwrap())
        {
            it["from"] = json!(OTHER);
        }
    };
    for odd in [other_nonce, other_sender] {
        let why = ask(&chain, odd).unwrap_err().to_string();
        assert!(why.contains("another sender or nonce"), "{why}");
    }
    // The same of one that others sent.
    chain.transactions = vec![(HEAD - 7, OTHER, 0, true)];
    let why = ask(&chain, moved).unwrap_err().to_string();
    assert!(why.contains("not of the block"), "{why}");
}

/// A nonce only goes up. With one that does not, no block is the one that a
/// transaction is in.
#[test]
fn nonces_that_go_down_lead_to_nothing() {
    let chain = Chain {
        logs_of: 50,
        ..Chain::of(&[HEAD - 30, HEAD - 2])
    };
    let rpc = odd_node(chain, |call, it| {
        let is_nonce = call["method"] == "eth_getTransactionCount";
        if is_nonce && call["params"][1] == json!(format!("{:#x}", HEAD - 50)) {
            *it = json!("0x9");
        }
    });
    let why = RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 5);
    let why = why.unwrap_err().to_string();
    assert!(why.contains("lower in a later block"), "{why}");
}

/// An index can know what an account holds. A node alone knows of no more than
/// what moved lately.
#[test]
fn holdings_are_for_an_index_to_say() {
    let mut chain = Chain::of(&[]);
    chain.transactions = vec![(HEAD - 7, OTHER, 0, true)];
    chain.logs_of = 50;
    let (rpc, _) = chain.serve();
    let recent = RecentLogs::over(&rpc, None);
    assert_eq!(recent.holdings(1, ACCOUNT).unwrap(), Vec::<Address>::new());
    let received = recent.activity(1, ACCOUNT, window(), 5).unwrap().received;
    assert_eq!(received.len(), 1);
    let index = RecordedHistory::new(1, window(), received);
    assert_eq!(index.holdings(1, ACCOUNT).unwrap(), [TOKEN]);
    assert!(index.holdings(8453, ACCOUNT).unwrap().is_empty());
}

// --- Logs in parts ---

/// Each block has one log, so a part that is left out or taken twice is seen.
#[test]
fn logs_in_parts_have_every_block_once() {
    let mut chain = Chain::of(&[]);
    chain.transactions = (0..50)
        .map(|it| (HEAD - 49 + it, OTHER, it, true))
        .collect();
    let numbers =
        |logs: Vec<Log>| -> Vec<u64> { logs.iter().map(|it| it.block_number.to()).collect() };
    let filter = LogFilter {
        addresses: Vec::new(),
        topics: vec![vec![keccak256("Transfer(address,address,uint256)")]],
    };
    let whole = Chain {
        logs_of: 1_000,
        ..chain.clone()
    };
    let whole = whole.serve().0.logs(&filter, window()).unwrap();
    assert_eq!(
        numbers(whole.clone()),
        (HEAD - 49..=HEAD).collect::<Vec<_>>()
    );
    for logs_of in [1, 2, 3, 7, 49] {
        let part = Chain {
            logs_of,
            ..chain.clone()
        };
        let (rpc, _) = part.serve();
        // The first question learns the width, and the second starts from it.
        assert_eq!(rpc.logs(&filter, window()).unwrap(), whole, "{logs_of}");
        assert_eq!(rpc.logs(&filter, window()).unwrap(), whole, "{logs_of}");
    }
}

/// A node that wants the name of a contract even for one block has the block
/// whole, and the same logs in it.
#[test]
fn logs_of_any_contract_are_in_the_receipts_too() {
    let mut chain = Chain::of(&[HEAD - 3]);
    chain.transactions.push((HEAD - 7, OTHER, 0, true));
    chain.transactions.push((HEAD - 9, OTHER, 1, true));
    let filter = LogFilter {
        addresses: Vec::new(),
        topics: vec![Vec::new(), vec![OTHER.into_word()]],
    };
    let expected = chain.clone().serve().0.logs(&filter, window()).unwrap();
    assert_eq!(expected.len(), 2);
    chain.logs_of = 0;
    let (rpc, _) = chain.clone().serve();
    assert_eq!(rpc.logs(&filter, window()).unwrap(), expected);
    // More blocks than that are megabytes that nobody asked for.
    let wide = rpc.logs(&filter, blocks(HEAD - 50, HEAD)).unwrap_err();
    assert_eq!(wide.failure, Failure::RangeTooWide);
    // One that is named has to be asked about by its name.
    let named = LogFilter {
        addresses: vec![TOKEN],
        ..filter.clone()
    };
    assert!(rpc.logs(&named, window()).is_err());
    chain.has_receipts = false;
    assert!(chain.serve().0.logs(&filter, window()).is_err());
}

/// Nobody reads more than so many. What is there of them is the newest
/// blocks, each with all of its logs.
#[test]
fn enough_logs_are_those_of_the_newest_blocks() {
    let mut chain = Chain::of(&[]);
    chain.transactions = (0..50)
        .flat_map(|it| [0, 1].map(|at| (HEAD - 49 + it, OTHER, 2 * it + at, true)))
        .collect();
    let filter = LogFilter::default();
    let most = |logs| Enough {
        logs: Some(logs),
        ..Enough::default()
    };
    for logs_of in [1, 3, 50] {
        let part = Chain {
            logs_of,
            ..chain.clone()
        };
        let (rpc, _) = part.serve();
        for (logs, blocks) in [(100, 50), (99, 49), (20, 10), (7, 3), (1, 1)] {
            let newest = rpc.newest_logs(&filter, window(), most(logs)).unwrap();
            assert_eq!(newest.logs.len(), 2 * blocks, "{logs} {logs_of}");
            let first = newest.logs[0].block_number.to::<u64>();
            assert_eq!(first, HEAD + 1 - blocks as u64);
            assert_eq!(newest.from, first, "{logs} {logs_of}");
        }
    }
    // Out of time there is what came first, and it is the end of the range.
    let part = Chain {
        logs_of: 1,
        ..chain
    };
    // It is seen before how much the node takes at once.
    let rpc = slow_node(part);
    rpc.logs(&LogFilter::default(), blocks(HEAD - 1, HEAD))
        .unwrap();
    let late = Enough {
        until: Some(Instant::now() + Duration::from_millis(400)),
        ..Enough::default()
    };
    let wide = blocks(HEAD - 199, HEAD);
    let newest = rpc.newest_logs(&LogFilter::default(), wide, late).unwrap();
    assert!(
        (HEAD - 199..=HEAD - 49).contains(&newest.from),
        "{newest:?}"
    );
    assert_eq!(newest.logs.len(), 100);
}

/// A node that takes one block at a time counts each of them, so an account is
/// looked for in the newest few. The next question starts with that.
#[test]
fn an_account_is_looked_for_in_few_blocks_where_each_is_asked_alone() {
    let mut chain = Chain::of(&[HEAD - 30, HEAD - 2]);
    chain.logs_of = 1;
    let (rpc, served) = chain.serve();
    let history = RecentLogs::over(&rpc, None);
    let asked = || {
        let before = methods(&served).get("eth_getLogs").copied().unwrap_or(0);
        let activity = history.activity(1, ACCOUNT, window(), 5).unwrap();
        assert_eq!(activity.range, blocks(HEAD - 11, HEAD));
        methods(&served)["eth_getLogs"] - before
    };
    assert!(asked() > 2 * 12, "the first one sees how much it takes");
    assert_eq!(asked(), 2 * 12);
}

/// Parts of three blocks are cut into two and one, and a node that takes two
/// gives the newer piece of each at once. What is enough of them has no hole.
#[test]
fn enough_logs_have_no_block_missing_among_them() {
    let mut chain = Chain::of(&[]);
    chain.transactions = (100..120).map(|at| (at, OTHER, at, true)).collect();
    chain.logs_of = 2;
    let (rpc, _) = chain.serve();
    let enough = Enough {
        logs: Some(5),
        ..Enough::default()
    };
    let newest = rpc.newest_logs(&LogFilter::default(), blocks(100, 119), enough);
    let newest = newest.unwrap();
    let numbers: Vec<u64> = newest.logs.iter().map(|it| it.block_number.to()).collect();
    assert_eq!(numbers, [115, 116, 117, 118, 119]);
    assert_eq!(newest.from, 115);
}

/// The node of a chain that takes half a second for more than a few calls.
fn slow_node(chain: Chain) -> Rpc {
    let served = Served::by(move |_, body| {
        let asked: Value = serde_json::from_slice(body).unwrap();
        let one = |call: &Value| match chain.answer(call) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": call["id"], "result": result }),
            Err((code, message)) => json!({ "jsonrpc": "2.0", "id": call["id"],
                "error": { "code": code, "message": message } }),
        };
        let said = match asked.as_array() {
            Some(all) => {
                if all.len() > 2 {
                    std::thread::sleep(Duration::from_millis(500));
                }
                json!(all.iter().map(one).collect::<Vec<_>>())
            }
            None => one(&asked),
        };
        (200, said.to_string())
    });
    let rpc = Rpc::new(Arc::new(LiveRpc::new(&served.url)), None);
    // It serves for as long as the test runs.
    std::mem::forget(served);
    rpc
}

/// A node that says these logs, whatever it is asked.
fn says(logs: Vec<Value>) -> (Rpc, Served) {
    let served = Served::by(move |_, body| {
        let asked: Value = serde_json::from_slice(body).unwrap();
        let said = json!({ "jsonrpc": "2.0", "id": asked["id"], "result": logs });
        (200, said.to_string())
    });
    (Rpc::new(Arc::new(LiveRpc::new(&served.url)), None), served)
}

/// While blocks are replaced a node can give logs of both chains. None of that
/// is an answer about one.
#[test]
fn logs_of_a_replaced_block_are_no_answer() {
    let mut chain = Chain::of(&[]);
    chain.transactions = vec![(HEAD - 1, OTHER, 0, true), (HEAD, OTHER, 1, true)];
    let logs = || -> Vec<Value> {
        let all = chain.transactions.iter();
        all.flat_map(|it| chain.logs(it)).collect()
    };
    let named = LogFilter {
        addresses: vec![TOKEN],
        topics: Vec::new(),
    };
    let ask = |logs: Vec<Value>| {
        let (rpc, _served) = says(logs);
        rpc.logs(&named, blocks(HEAD - 1, HEAD))
    };
    assert_eq!(ask(logs()).unwrap().len(), 2);
    // The same log twice is one log.
    assert_eq!(ask([logs(), logs()].concat()).unwrap().len(), 2);

    let refused = |change: fn(&mut Value), words: &str| {
        let mut other = logs().remove(1);
        change(&mut other);
        let mut all = logs();
        all.push(other);
        let why = ask(all).unwrap_err().to_string();
        assert!(why.contains(words), "{why}");
    };
    refused(|it| it["removed"] = json!(true), "was replaced");
    refused(|it| it["data"] = json!(B256::ZERO), "two say another thing");
    refused(
        |it| {
            it["blockHash"] = json!(B256::ZERO);
            it["logIndex"] = json!("0x9");
        },
        "two say another thing",
    );
    refused(
        |it| it["blockNumber"] = json!(format!("{:#x}", HEAD + 1)),
        "not asked for",
    );
}

/// Two filters are two questions, and the receipts of a block are many
/// answers. Two logs in one place are of two chains wherever they come from.
#[test]
fn logs_that_contradict_each_other_are_no_answer_wherever_they_come_from() {
    // What the account sent to itself is found by both filters.
    let mut chain = Chain::of(&[]);
    chain.transactions = vec![(HEAD - 1, ACCOUNT, 0, true)];
    chain.logs_of = 50;
    let ask = |odd| {
        let rpc = odd_node(chain.clone(), odd);
        RecentLogs::over(&rpc, None).activity(1, ACCOUNT, window(), 5)
    };
    assert_eq!(ask(|_, _| {}).unwrap().tokens, [TOKEN]);
    let why = ask(|call, it| {
        if call["method"] == "eth_getLogs" && call["params"][0]["topics"][1].is_null() {
            it[0]["data"] = json!(B256::ZERO);
        }
    });
    let why = why.unwrap_err().to_string();
    assert!(why.contains("two say another thing"), "{why}");

    // Two transactions of one block, each with a log at place 1.
    chain.transactions = vec![(HEAD, OTHER, 1, true), (HEAD, ACCOUNT, 1, true)];
    chain.logs_of = 0;
    let only = |from: Address| LogFilter {
        addresses: Vec::new(),
        topics: vec![Vec::new(), vec![from.into_word()]],
    };
    for filter in [LogFilter::default(), only(OTHER)] {
        let (rpc, served) = chain.clone().serve();
        let why = rpc.logs(&filter, blocks(HEAD - 1, HEAD)).unwrap_err();
        assert!(why.to_string().contains("two say another thing"), "{why}");
        assert_eq!(methods(&served)["eth_getBlockReceipts"], 2);
    }
}

/// A block takes no fixed time on every chain, so the first one since then is
/// looked for and not worked out.
#[test]
fn the_first_block_since_a_time_is_found() {
    let (rpc, _) = Chain::of(&[]).serve();
    let head = rpc.head(BlockRef::Number(HEAD)).unwrap();
    let is_first = |time: u64, found: u64| {
        assert!(Chain::time(found) >= time, "{time} {found}");
        assert!(
            found == 0 || Chain::time(found - 1) < time,
            "{time} {found}"
        );
    };
    for ago in [0, 1, 11, 12, 13, 24, 600, 3_600, 86_400, 30 * 86_400] {
        let before = rpc.round_trips();
        let time = head.timestamp - ago;
        is_first(time, rpc.first_block_since(time, head).unwrap());
        let trips = rpc.round_trips() - before;
        assert!(trips <= 8, "{ago}: {trips}");
    }
    is_first(0, rpc.first_block_since(0, head).unwrap());
    // Nothing is newer than the newest.
    let later = head.timestamp + 100;
    assert_eq!(rpc.first_block_since(later, head).unwrap(), HEAD);
}

/// Behind the name of a node there can be many, and one of them told of a
/// block that another does not have yet. Its silence is no answer.
#[test]
fn a_node_that_is_a_moment_behind_is_asked_again() {
    let mut chain = Chain::of(&[]);
    chain.transactions = vec![(HEAD - 1, OTHER, 0, true), (HEAD, OTHER, 1, true)];
    chain.logs_of = 50;
    let asked = Arc::new(AtomicUsize::new(0));
    let served = Served::by({
        let asked = asked.clone();
        move |_, body| {
            let body: Value = serde_json::from_slice(body).unwrap();
            let calls = body
                .as_array()
                .cloned()
                .unwrap_or_else(|| vec![body.clone()]);
            let is_about_logs = calls.iter().any(|it| it["method"] == "eth_getLogs");
            // The first two that hear of the logs do not have the head.
            let is_behind = is_about_logs && asked.fetch_add(1, Ordering::Relaxed) < 2;
            let one = |call: &Value| {
                let named = &call["params"][0];
                let mut call = call.clone();
                if named == "latest" {
                    call["params"][0] = json!(format!("{HEAD:#x}"));
                }
                let result = match call["method"].as_str().unwrap() {
                    "eth_getBlockByNumber" if is_behind => Value::Null,
                    "eth_getLogs" if is_behind => json!(chain.logs(&chain.transactions[0])),
                    _ => chain.answer(&call).unwrap(),
                };
                json!({ "jsonrpc": "2.0", "id": call["id"], "result": result })
            };
            let said = match body.is_array() {
                true => json!(calls.iter().map(one).collect::<Vec<_>>()),
                false => one(&body),
            };
            (200, said.to_string())
        }
    });
    let rpc = Rpc::new(Arc::new(LiveRpc::new(&served.url)), None);
    assert_eq!(rpc.head(BlockRef::Latest).unwrap().number, HEAD);
    let logs = rpc.logs(&LogFilter::default(), window()).unwrap();
    assert_eq!(logs.len(), 2);
    assert_eq!(asked.load(Ordering::Relaxed), 3);
}
