//! How a node is asked, on what real nodes answered.

mod common;
mod questions;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes, U256, b256, hex};
use common::{replay, rpc};
use ethm_providers::{
    AccessEntry, BlockRange, BlockRef, CallBlock, Called, ChainRpc, ContractCall, ETH, Failure,
    GasPrice, Hints, LogFilter, MULTICALL3, Pinned, ReplayRpc, Rpc, RpcCall, RpcError, RpcFailure,
    StateAnswer, StateOverrides, StateQuery, Unsent,
};
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};

fn returned(called: &Called) -> &Bytes {
    match called {
        Called::Returned(returned) => returned,
        Called::Reverted(why) => panic!("reverted with {why}"),
    }
}

/// The text in a call's only return value.
fn text(called: &Called) -> String {
    let returned = returned(called);
    let length = U256::from_be_slice(&returned[32..64]).to::<usize>();
    String::from_utf8(returned[64..64 + length].to_vec()).unwrap()
}

fn number(called: &Called) -> u64 {
    U256::from_be_slice(returned(called)).to()
}

#[test]
fn many_calls_are_one_question() {
    for (recording, calls, symbols) in [
        (
            "mainnet-calls",
            questions::tokens(),
            &[("USDC", 6), ("DAI", 18), ("WETH", 18)][..],
        ),
        (
            "base-calls",
            questions::tokens_on_base(),
            &[("USDC", 6), ("WETH", 18)][..],
        ),
    ] {
        let (rpc, node, at) = rpc(recording);
        let called: Vec<Called> = rpc
            .call_batch(&calls, at)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        for (token, (symbol, decimals)) in called.chunks(2).zip(symbols) {
            assert_eq!((&*text(&token[0]), number(&token[1])), (*symbol, *decimals));
        }
        let asked = node.asked();
        assert_eq!(asked.len(), 1, "round trips");
        assert_eq!(asked[0].len(), 1, "calls in it");
        assert_eq!(
            asked[0][0].params[0]["to"],
            MULTICALL3.to_string().to_lowercase()
        );
    }
}

#[test]
fn everything_asked_of_state_names_one_block_by_its_hash() {
    let (rpc, node, at) = rpc("mainnet-calls");
    for calls in [
        questions::tokens(),
        questions::endings(),
        questions::as_somebody(),
    ] {
        for called in rpc.call_batch(&calls, at) {
            called.unwrap();
        }
    }
    let asked: Vec<_> = node.asked().into_iter().flatten().collect();
    assert_eq!(asked.len(), 5);
    for call in asked {
        assert_eq!(call.params[1]["blockHash"], at.hash.to_string());
    }
}

/// One call that fails takes no other with it, and each says what it says when
/// it is asked by itself.
#[test]
fn a_call_in_a_fold_ends_as_it_does_alone() {
    let (rpc, node, at) = rpc("mainnet-calls");
    let calls = questions::endings();
    let folded = rpc.call_batch(&calls, at);
    // A bare revert looks like a call that got no gas, so it is asked again.
    let sizes: Vec<usize> = node.asked().iter().map(Vec::len).collect();
    assert_eq!(sizes, [1, 1]);
    for (call, folded) in calls.iter().zip(&folded) {
        assert_eq!(folded, &rpc.call(call, at), "{}", call.to);
    }
    let folded: Vec<Called> = folded.into_iter().map(Result::unwrap).collect();
    assert_eq!(number(&folded[0]), 6);
    // `Error(string)` with the words of the DAI contract.
    let Called::Reverted(why) = &folded[1] else {
        panic!("{:?}", folded[1]);
    };
    assert_eq!(why[..4], hex!("08c379a0"));
    assert!(String::from_utf8_lossy(why).contains("Dai/insufficient-balance"));
    assert_eq!(folded[2], Called::Reverted(Bytes::new()));
    assert_eq!(folded[3], Called::Returned(Bytes::new()));
    assert_eq!(returned(&folded[4]).len(), 32);
}

/// Inside a fold the caller is `Multicall3`, so whoever names one is not in
/// it. The calls are still one round trip.
#[test]
fn calls_with_a_caller_go_beside_each_other() {
    let (rpc, node, at) = rpc("mainnet-calls");
    let called = rpc.call_batch(&questions::as_somebody(), at);
    assert_eq!(text(called[0].as_ref().unwrap()), "USDC");
    assert_eq!(number(called[1].as_ref().unwrap()), 6);
    let asked = node.asked();
    assert_eq!(asked.len(), 1);
    let somebody = questions::VITALIK.to_string().to_lowercase();
    let callers: Vec<_> = asked[0].iter().map(|it| &it.params[0]["from"]).collect();
    assert_eq!(callers, [&serde_json::Value::Null, &somebody.into()]);
}

/// A new Anvil has no `Multicall3`. That is found out once for a block.
#[test]
fn a_chain_with_no_multicall3_answers_too() {
    let (rpc, node, at) = rpc("local-calls");
    let calls = questions::tokens();
    for round_trips in [2, 3] {
        for called in rpc.call_batch(&calls, at) {
            assert_eq!(called, Ok(Called::Returned(Bytes::new())));
        }
        assert_eq!(node.asked().len(), round_trips);
    }
}

#[test]
fn a_call_that_the_node_does_not_answer_fails_with_what_to_do() {
    let (rpc, _, at) = rpc("base-calls");
    let failed = rpc
        .call(&ContractCall::new(questions::DAI, questions::SYMBOL), at)
        .unwrap_err();
    assert!(matches!(failed.failure, Failure::Unreachable(_)));
    let said = failed.to_string();
    assert!(
        said.starts_with("https://base-rpc.publicnode.com gave no answer to eth_call"),
        "{said}"
    );
    assert!(failed.hint().contains("--rpc"));
}

#[test]
fn the_state_of_an_account_is_read_as_types() {
    let (rpc, node, at) = rpc("mainnet-state");
    assert_eq!(rpc.pin(BlockRef::Hash(at.hash)), Ok(at));
    assert!(rpc.balance(questions::VITALIK, at).unwrap() > U256::ZERO);
    assert!(rpc.nonce(questions::VITALIK, at).unwrap() > 1_000);
    assert_eq!(rpc.code(questions::EMPTY, at), Ok(Bytes::new()));
    let implementation = rpc
        .storage(
            ethm_providers::UNIVERSAL_RESOLVER,
            questions::IMPLEMENTATION,
            at,
        )
        .unwrap();
    assert_eq!(
        implementation,
        b256!("000000000000000000000000cffd2ae680cd110d28739a70922636b5937b022b")
    );
    // One that was looked up is not looked up again.
    let before = node.asked().len();
    assert_eq!(rpc.pin(BlockRef::At(at)), Ok(at));
    assert_eq!(node.asked().len(), before);
}

#[test]
fn an_access_list_has_the_proxy_and_the_code_behind_it() {
    let (rpc, _, at) = rpc("mainnet-state");
    let list = rpc.access_lists(&[questions::decimals()], at).remove(0);
    let list = list.unwrap();
    let usdc = list
        .accounts
        .iter()
        .find(|(account, _)| *account == questions::USDC);
    // Its admin, its implementation and the number itself.
    assert_eq!(usdc.unwrap().1.len(), 3);
    assert_eq!(list.accounts.len(), 2);
    assert!(list.gas_used > 21_000);
}

/// ETH that moves is a log like a token's, and a transaction that reverts
/// leaves the one before it as it was.
#[test]
fn a_simulation_shows_eth_and_tokens_that_move() {
    let (rpc, _, at) = rpc("mainnet-state");
    let ran = rpc
        .simulate(
            &questions::transactions(),
            &StateOverrides::default(),
            None,
            at,
        )
        .unwrap();
    assert_eq!(ran.len(), 2);
    assert_eq!(ran[0].outcome, Called::Returned(Bytes::new()));
    let emitters: Vec<_> = ran[0].logs.iter().map(|log| log.address).collect();
    assert_eq!(emitters, [ETH, questions::WETH]);
    assert_eq!(U256::from_be_slice(&ran[0].logs[0].data), U256::ONE);
    assert_eq!(ran[1].outcome, Called::Reverted(Bytes::new()));
    assert!(ran[1].logs.is_empty());
}

/// What a contract can read of a transaction is asked of the node as well.
#[test]
fn a_transaction_is_sent_with_its_price_and_its_access_list() {
    let (rpc, replay, at) = rpc("mainnet-state");
    let with = |gas_price| Unsent {
        gas_price: Some(gas_price),
        access_list: vec![AccessEntry {
            address: questions::USDC,
            storage_keys: vec![B256::ZERO],
        }],
        ..questions::decimals()
    };
    let flat = with(GasPrice::Flat(7));
    let capped = with(GasPrice::Capped { most: 9, tip: 2 });
    // The recording has no answer, and what was asked is there to look at.
    let none = StateOverrides::default();
    assert!(rpc.simulate(&[flat, capped], &none, None, at).is_err());
    let asked = replay.asked().pop().unwrap().remove(0);
    let calls = &asked.params[0]["blockStateCalls"][0]["calls"];
    assert_eq!(calls[0]["gasPrice"], "0x7");
    assert_eq!(calls[1]["maxFeePerGas"], "0x9");
    assert_eq!(calls[1]["maxPriorityFeePerGas"], "0x2");
    let list = json!([{ "address": questions::USDC, "storageKeys": [B256::ZERO] }]);
    assert_eq!(
        (&calls[0]["accessList"], &calls[1]["accessList"]),
        (&list, &list)
    );
}

fn window(at: Pinned) -> BlockRange {
    BlockRange {
        from: at.number + 1 - questions::WINDOW,
        to: at.number,
    }
}

/// The node gives the logs of any contract for one block at a time, and those
/// of contracts that are named for all of them. Both are the same logs.
#[test]
fn logs_of_a_range_in_parts_are_those_of_the_range() {
    let (rpc, node, at) = rpc("mainnet-state");
    let filter = questions::new_owners();
    let halved = rpc.logs(&filter, window(at)).unwrap();
    assert!(!halved.is_empty());
    // All 8, and then 8 of 1: it wants the name of a contract for more.
    let sizes = |from: usize| -> Vec<usize> { node.asked()[from..].iter().map(Vec::len).collect() };
    assert_eq!(sizes(0), [1, 8]);
    assert_eq!(rpc.logs(&filter, window(at)).unwrap(), halved);
    assert_eq!(sizes(2), [8], "the width is remembered");

    let mut addresses: Vec<_> = halved.iter().map(|log| log.address).collect();
    addresses.sort();
    addresses.dedup();
    let named = LogFilter {
        addresses,
        ..filter
    };
    assert_eq!(rpc.logs(&named, window(at)).unwrap(), halved);
    assert_eq!(sizes(3), [1], "a named contract has a width of its own");
    let places = halved.iter().map(|log| (log.block_number, log.log_index));
    assert!(places.is_sorted());
}

#[test]
fn a_block_and_its_receipts_belong_together() {
    let (rpc, _, at) = rpc("hoodi-block");
    let block = rpc.block(BlockRef::Hash(at.hash)).unwrap();
    let receipts = rpc.block_receipts(at).unwrap();
    assert_eq!((block.number, block.hash), (at.number, at.hash));
    assert_eq!(block.transactions.len(), receipts.len());
    for (transaction, receipt) in block.transactions.iter().zip(&receipts) {
        assert_eq!(transaction.hash, receipt.transaction_hash);
        assert_eq!(transaction.from, receipt.from);
        assert_eq!(receipt.block_hash, at.hash);
    }
    let used: U256 = receipts.iter().map(|it| it.gas_used).sum();
    assert_eq!(used, U256::from(block.gas_used));
}

/// A node that answers of another block than it was asked of is not believed
/// even that far.
#[test]
fn an_answer_about_another_block_is_none() {
    let (node, at) = replay("hoodi-block");
    let mut recording = node.recording().clone();
    let other = b256!("1111111111111111111111111111111111111111111111111111111111111111");
    for exchange in &mut recording.exchanges {
        exchange.params[0] = serde_json::json!(other);
    }
    let node = ethm_providers::ReplayRpc::new(recording);
    let rpc = Rpc::new(std::sync::Arc::new(node), None);
    let said = rpc.block(BlockRef::Hash(other)).unwrap_err().to_string();
    assert!(said.contains(&at.hash.to_string()), "{said}");
    let other = Pinned { hash: other, ..at };
    assert!(rpc.block_receipts(other).is_err());
}

/// A node with a limit to how many logs it gives, in the words of Geth's. One
/// contract has some in every block, and the others have none.
struct Dense(Address, std::sync::atomic::AtomicUsize);

impl ChainRpc for Dense {
    fn name(&self) -> String {
        "https://node.example".into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let answer = |call: &RpcCall| {
            let filter = &call.params[0];
            let is_dense = filter["address"][0] == serde_json::json!(self.0);
            if is_dense && filter["fromBlock"] != filter["toBlock"] {
                return Err(RpcError::Refused {
                    code: -32005,
                    message: "query returned more than 10000 results".into(),
                    data: None,
                    status: None,
                });
            }
            Ok(RawValue::from_string("[]".into()).unwrap())
        };
        calls.iter().map(answer).collect()
    }
}

/// How many blocks a node takes depends on how many logs are in them, so what
/// one contract taught says little about another.
#[test]
fn a_busy_contract_does_not_narrow_the_question_about_a_quiet_one() {
    let node = std::sync::Arc::new(Dense(questions::WETH, Default::default()));
    let rpc = Rpc::new(node.clone(), None);
    let logs = |address, blocks| {
        let filter = LogFilter {
            addresses: vec![address],
            topics: Vec::new(),
        };
        let range = BlockRange {
            from: 1,
            to: blocks,
        };
        let before = node.1.load(std::sync::atomic::Ordering::Relaxed);
        let said = rpc.logs(&filter, range).map_err(|failed| failed.failure);
        let asked = node.1.load(std::sync::atomic::Ordering::Relaxed) - before;
        (said.map(|logs| logs.len()), asked)
    };
    assert_eq!(logs(questions::WETH, 4), (Ok(0), 3));
    assert_eq!(logs(questions::USDC, 100_000), (Ok(0), 1));
    // The node was asked, and it is still too much.
    let (said, asked) = logs(questions::WETH, 100_000);
    assert_eq!(said, Err(Failure::RangeTooWide));
    assert!(asked < 20, "{asked}");
}

/// A node that refuses more than 10,000 blocks at once, and says so.
struct Limited(AtomicUsize);

impl ChainRpc for Limited {
    fn name(&self) -> String {
        "https://node.example".into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        let answer = |call: &RpcCall| {
            let end = |name: &str| {
                let number = call.params[0][name].as_str().unwrap();
                u64::from_str_radix(&number[2..], 16).unwrap()
            };
            let range = end("toBlock") - end("fromBlock");
            // A range between the two is one that such a node stalls over.
            assert!(!(10_000..=50_000).contains(&range), "{range}");
            if range >= 10_000 {
                return Err(RpcError::Refused {
                    code: -32602,
                    message: format!("range {range} exceeds limit of 10000"),
                    data: None,
                    status: None,
                });
            }
            Ok(RawValue::from_string("[]".into()).unwrap())
        };
        calls.iter().map(answer).collect()
    }
}

/// The width that a node names is the next one that it is asked for.
#[test]
fn a_limit_that_a_node_names_is_not_searched_for() {
    let node = std::sync::Arc::new(Limited(AtomicUsize::new(0)));
    let rpc = Rpc::new(node.clone(), None);
    let week = BlockRange {
        from: 1,
        to: 50_400,
    };
    assert_eq!(rpc.logs(&LogFilter::default(), week).unwrap(), []);
    assert_eq!(node.0.load(Ordering::Relaxed), 2);
}

/// A node that runs the calls of a batch in an order of its own, as a client
/// with several workers does, while a new block comes in. Whatever it is asked
/// at `latest` is of the block before or of the new one, in turns. Each call
/// gives who called it and the block it ran in.
#[derive(Default)]
struct OutOfOrder {
    /// How many questions about the newest block it was asked.
    turns: AtomicUsize,
    /// Whether it is from before EIP-1898.
    takes_no_hash: bool,
    /// Whether block 1 was replaced by one that nobody asked for.
    is_replaced: bool,
    asked: Mutex<Vec<Vec<RpcCall>>>,
}

fn block_hash(number: u64) -> B256 {
    B256::with_last_byte(u8::try_from(number + 1).unwrap())
}

impl OutOfOrder {
    /// The number of the block that a question names.
    fn block(&self, named: &Value) -> Result<u64, RpcError> {
        let by_hash = |hash: &Value| (0..2).find(|it| json!(block_hash(*it)) == *hash);
        match named {
            Value::String(name) if name == "latest" => {
                Ok(1 - self.turns.fetch_add(1, Ordering::Relaxed) as u64 % 2)
            }
            Value::String(number) if number.len() < 10 => {
                Ok(U256::from_str_radix(&number[2..], 16).unwrap().to())
            }
            Value::String(_) => Ok(by_hash(named).unwrap()),
            _ if self.takes_no_hash => Err(RpcError::Refused {
                code: -32602,
                message: "invalid argument 1: json: cannot unmarshal object into Go value".into(),
                data: None,
                status: None,
            }),
            named => Ok(by_hash(&named["blockHash"]).unwrap()),
        }
    }

    fn answer(&self, call: &RpcCall) -> Result<Value, RpcError> {
        Ok(match call.method {
            "eth_getBlockByNumber" | "eth_getBlockByHash" => {
                let number = self.block(&call.params[0])?;
                let is_other = self.is_replaced && call.params[0] == json!("0x1");
                let hash = block_hash(if is_other { 9 } else { number });
                json!({ "number": format!("{number:#x}"), "hash": hash,
                    "parentHash": B256::ZERO, "timestamp": "0x1", "miner": Address::ZERO, "gasLimit": "0x1c9c380" })
            }
            "eth_getCode" => json!(Bytes::from(vec![
                u8::try_from(self.block(&call.params[1])?)
                    .unwrap();
                2
            ])),
            "eth_call" => {
                let from = call.params[0]["from"].as_str();
                let from: Address = from.map_or(Address::ZERO, |it| it.parse().unwrap());
                let mut word = from.into_word();
                word[0] = u8::try_from(self.block(&call.params[1])?).unwrap();
                json!(word)
            }
            other => panic!("{other} is not asked here"),
        })
    }
}

impl ChainRpc for OutOfOrder {
    fn name(&self) -> String {
        "https://node.example".into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.asked.lock().unwrap().push(calls.to_vec());
        let answer = |call| self.answer(call).map(|it| to_raw_value(&it).unwrap());
        calls.iter().map(answer).collect()
    }
}

/// Calls as a user wrote them, with the code they run looked at beside them.
fn beside() -> StateQuery {
    let mut alone = vec![ContractCall::new(questions::USDC, questions::DECIMALS); 20];
    alone[1].from = Some(questions::VITALIK);
    StateQuery {
        alone,
        hints: Hints {
            codes: vec![questions::USDC; 5],
            ..Hints::default()
        },
        ..StateQuery::default()
    }
}

/// Checks that all of an answer is of the block of its head, and that a call
/// has the caller it was written with.
fn is_of_its_head(answer: &StateAnswer) {
    let block = u8::try_from(answer.head.number).unwrap();
    assert_eq!(answer.head.hash, block_hash(answer.head.number));
    for (at, said) in answer.alone.iter().enumerate() {
        let word = B256::from_slice(returned(said.as_ref().unwrap()));
        assert_eq!(word[0], block, "call {at}");
        let somebody = [Address::ZERO, questions::VITALIK][usize::from(at == 1)];
        assert_eq!(Address::from_word(word), somebody);
    }
    for code in &answer.hinted_codes {
        assert_eq!(code.as_ref().unwrap()[..], [block; 2]);
    }
}

/// Nothing is asked at a name that can stand for two blocks, so the order in
/// which a node runs a batch makes no difference.
#[test]
fn a_batch_that_runs_out_of_order_is_of_one_block() {
    let node = Arc::new(OutOfOrder::default());
    let rpc = Rpc::new(node.clone(), None);
    for round_trips in [2, 4] {
        let answer = rpc.read(BlockRef::Latest, &beside()).unwrap();
        is_of_its_head(&answer);
        assert_eq!(rpc.round_trips(), round_trips);
    }
    // A block with a hash needs no look at the head before.
    let at = BlockRef::At(Pinned {
        number: 0,
        hash: block_hash(0),
    });
    is_of_its_head(&rpc.read(at, &beside()).unwrap());
    assert_eq!(rpc.round_trips(), 5);
    let asked = node.asked.lock().unwrap();
    let mut of_state = asked.iter().flatten();
    assert!(of_state.all(|it| it.params[1] != json!("latest")));
}

/// A number can stand for another block after a reorg, so what a node from
/// before EIP-1898 says is held to the hash after it was said.
#[test]
fn a_node_that_takes_no_hash_is_asked_by_the_number() {
    let node = OutOfOrder {
        takes_no_hash: true,
        ..OutOfOrder::default()
    };
    let rpc = Rpc::new(Arc::new(node), None);
    let answer = rpc.read(BlockRef::Latest, &beside()).unwrap();
    is_of_its_head(&answer);
    // The head, the refusal, the number, the answers and the hash again.
    assert_eq!(rpc.round_trips(), 5);
    // The refusal is remembered.
    is_of_its_head(&rpc.read(BlockRef::Latest, &beside()).unwrap());
    assert_eq!(rpc.round_trips(), 9);

    let node = OutOfOrder {
        takes_no_hash: true,
        is_replaced: true,
        ..OutOfOrder::default()
    };
    let rpc = Rpc::new(Arc::new(node), None);
    let at = BlockRef::Hash(block_hash(1));
    let answer = rpc.read(at, &beside()).unwrap();
    let mut failures = answer.alone.iter().map(|it| it.as_ref().unwrap_err());
    assert!(failures.all(|it| matches!(it.failure, Failure::Refused(_))));
}

/// Calls in many blocks go out together, and the answers of each are of it, for
/// a node that takes no hash too.
#[test]
fn calls_in_many_blocks_are_one_round_trip() {
    let pinned = |number| Pinned {
        number,
        hash: block_hash(number),
    };
    let mut call = ContractCall::new(questions::USDC, questions::DECIMALS);
    call.from = Some(questions::VITALIK);
    let asked = [
        (CallBlock::At(pinned(1)), vec![call.clone()]),
        (CallBlock::At(pinned(0)), vec![call.clone(), call.clone()]),
        (CallBlock::Before(pinned(1)), vec![call]),
    ];
    for takes_no_hash in [false, true] {
        let node = OutOfOrder {
            takes_no_hash,
            ..OutOfOrder::default()
        };
        let rpc = Rpc::new(Arc::new(node), None);
        for _ in 0..2 {
            let said = rpc.call_in_blocks(&asked);
            let block = |it: &Result<Called, RpcFailure>| returned(it.as_ref().unwrap())[0];
            let blocks = said.iter().map(|of| of.iter().map(block).collect());
            let blocks: Vec<Vec<u8>> = blocks.collect();
            assert_eq!(blocks, [vec![1], vec![0, 0], vec![0]], "{takes_no_hash}");
        }
        if !takes_no_hash {
            assert_eq!(rpc.round_trips(), 2);
        }
    }
}

/// Each receipt is read as that of the transaction at its place, so receipts
/// in another order, or of other transactions, are none.
#[test]
fn receipts_are_those_of_their_transactions() {
    let (_, replay, _) = rpc("hoodi-show");
    let whole = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut recording = replay.recording().clone();
        for it in &mut recording.exchanges {
            if it.method == "eth_getBlockReceipts"
                && let Some(result) = &mut it.result
            {
                let mut said = serde_json::from_str(result.get()).unwrap();
                change(&mut said);
                *result = to_raw_value(&said).unwrap();
            }
        }
        let rpc = Rpc::new(Arc::new(ReplayRpc::new(recording)), None);
        rpc.whole_block(BlockRef::Latest).unwrap().receipts
    };
    assert!(whole(&|_| {}).is_ok());
    assert!(whole(&|all| all.as_array_mut().unwrap().swap(0, 1)).is_err());
    assert!(whole(&|all| all[0]["transactionHash"] = json!(B256::ZERO)).is_err());
    assert!(whole(&|all| all[0]["transactionIndex"] = json!("0x1")).is_err());
}

/// The head, the transactions, the receipts and how far the chain is final.
#[test]
fn a_whole_block_is_one_question() {
    let (rpc, replay, at) = rpc("hoodi-show");
    let whole = rpc.whole_block(BlockRef::Latest).unwrap();
    assert_eq!(rpc.round_trips(), 1);
    assert_eq!(replay.asked()[0].len(), 3);
    assert_eq!((whole.block.number, whole.block.hash), (at.number, at.hash));
    assert_eq!(whole.is_final, Some(false));
    let receipts = whole.receipts.unwrap();
    assert_eq!(receipts.len(), whole.block.transactions.len());
}

#[test]
fn a_transaction_comes_with_its_receipt() {
    let (rpc, replay, _) = rpc("mainnet-commands");
    let mut asked = replay.recording().exchanges.iter();
    let asked = asked.find(|it| it.method == "eth_getTransactionByHash");
    let hash: B256 = asked.unwrap().params[0].as_str().unwrap().parse().unwrap();
    let sent = rpc.transaction(hash).unwrap();
    assert_eq!(rpc.round_trips(), 1);
    assert_eq!(sent.transaction.hash, hash);
    let receipt = sent.receipt.unwrap();
    assert_eq!(receipt.transaction_hash, hash);
    assert_eq!(receipt.from, sent.transaction.from);
}

/// Whatever is asked, a node that is held to a time hears nothing after it, and
/// what holds it to a later one does not give it more.
#[test]
fn nothing_is_sent_once_the_time_is_over() {
    let (rpc, node, at) = rpc("mainnet-calls");
    let over = rpc.until(Some(Instant::now()));
    let later = Some(Instant::now() + Duration::from_secs(60));
    let asked = || node.asked().len();
    let one = BlockRange {
        from: at.number,
        to: at.number,
    };
    for late in [over.until(None), over.until(later), over] {
        let why = late.head(BlockRef::Latest).unwrap_err();
        assert!(matches!(why.failure, Failure::Unreachable(_)), "{why}");
        assert!(late.code(MULTICALL3, at).is_err());
        assert!(late.logs(&LogFilter::default(), one).is_err());
        assert_eq!((asked(), late.round_trips()), (0, 0));
    }
    // It is only those questions that have no time, and not the node.
    let _ = rpc.head(BlockRef::Latest);
    assert_eq!((asked(), rpc.round_trips()), (1, 1));
}
