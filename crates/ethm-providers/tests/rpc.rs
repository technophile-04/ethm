//! How a node is asked, on what real nodes answered.

mod common;
mod questions;

use alloy_primitives::{Address, Bytes, U256, b256, hex};
use common::{replay, rpc};
use ethm_providers::{
    BlockRange, BlockRef, Called, ChainRpc, ContractCall, ETH, Failure, LogFilter, MULTICALL3,
    Pinned, Rpc, RpcCall, RpcError,
};
use serde_json::value::RawValue;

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
    let call = ContractCall::new(questions::USDC, questions::DECIMALS);
    let list = rpc.access_list(&call, at).unwrap();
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
    let ran = rpc.simulate(&questions::transactions(), at).unwrap();
    assert_eq!(ran.len(), 2);
    assert_eq!(ran[0].outcome, Called::Returned(Bytes::new()));
    let emitters: Vec<_> = ran[0].logs.iter().map(|log| log.address).collect();
    assert_eq!(emitters, [ETH, questions::WETH]);
    assert_eq!(U256::from_be_slice(&ran[0].logs[0].data), U256::ONE);
    assert_eq!(ran[1].outcome, Called::Reverted(Bytes::new()));
    assert!(ran[1].logs.is_empty());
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
    // All 8, 2 of 4, 4 of 2, and 8 of 1.
    let sizes = |from: usize| -> Vec<usize> { node.asked()[from..].iter().map(Vec::len).collect() };
    assert_eq!(sizes(0), [1, 2, 4, 8]);
    assert_eq!(rpc.logs(&filter, window(at)).unwrap(), halved);
    assert_eq!(sizes(4), [8], "the width is remembered");

    let mut addresses: Vec<_> = halved.iter().map(|log| log.address).collect();
    addresses.sort();
    addresses.dedup();
    let named = LogFilter {
        addresses,
        ..filter
    };
    assert_eq!(rpc.logs(&named, window(at)).unwrap(), halved);
    assert_eq!(sizes(5), [1], "a named contract has a width of its own");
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
