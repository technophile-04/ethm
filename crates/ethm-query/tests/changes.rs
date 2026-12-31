//! What a contract says and whose code it runs can be another thing from one
//! block to the next, and a node can keep back what it knows. No answer goes
//! by what was true in another block, or by what nobody said.

mod common;
mod questions;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, U256, address, keccak256};
use common::node::{Chain, Contract, Sources as Names, hash_of};
use ethm_providers::{
    AbiLookup, AbiProvider, BlockRef, ChainId, ChainRpc, Code, Described, Labels, NameOrigin,
    Pinned, ProviderError, Rpc, RpcCall,
};
use ethm_query::{
    Answer, Asked, BlockCard, CallText, Called, Calls, Data, Engine, HandleError, Handles, Meant,
    Money, NamedView, NoHandles, OutputSelector, QueryError, Reading, Returned, Shown, Sources,
    Target, TransactionCard,
};
use ethm_state::ProxyPattern;
use ethm_views::Value;
use serde_json::json;

const TOKEN: Address = address!("00000000000000000000000000000000000000aa");
const PROXY: Address = address!("00000000000000000000000000000000000000bb");
const BEACON: Address = address!("00000000000000000000000000000000000000be");
const OLD: Address = address!("0000000000000000000000000000000000000001");
const NEW: Address = address!("0000000000000000000000000000000000000002");
const SENDER: Address = address!("00000000000000000000000000000000000000cc");
const SENT: B256 = B256::repeat_byte(0x77);

/// Code by what it stands for in a test.
const OF_TOKEN: &[u8] = b"token";
const OF_PROXY: &[u8] = b"proxy";
const OF_OLD: &[u8] = b"old";
const OF_NEW: &[u8] = b"new";

/// An engine that knows nothing yet.
fn engine(chain: &Arc<Chain>) -> Engine {
    named(chain, NameOrigin::Exact)
}

fn named(chain: &Arc<Chain>, origin: NameOrigin) -> Engine {
    const SUPPLY: &str = "function totalSupply() view returns (uint256 supply); \
        function decimals() view returns (uint8 count)";
    let names = Names(vec![
        (OF_TOKEN.into(), "Token", SUPPLY, origin),
        (
            OF_OLD.into(),
            "Old",
            "function kept() view returns (uint256 before)",
            origin,
        ),
        (
            OF_NEW.into(),
            "New",
            "function kept() view returns (uint256 since); \
                function added() view returns (uint256 count)",
            origin,
        ),
    ]);
    over(chain, vec![Box::new(names)])
}

fn over(chain: &Arc<Chain>, names: Vec<Box<dyn ethm_providers::AbiProvider>>) -> Engine {
    let rpc: Arc<dyn ChainRpc> = chain.clone();
    Engine::new(Sources {
        chain: ChainId(1).profile(),
        rpc: Arc::new(Rpc::new(rpc, None)),
        abis: Arc::new(AbiLookup::new(Vec::new(), None, names, None)),
        labels: Labels::open(1, None, None).unwrap(),
        ens: None,
        web: None,
    })
}

fn asked_at(at: BlockRef) -> Asked<'static> {
    Asked {
        at: at.into(),
        handles: &NoHandles,
        until: None,
    }
}

fn lines(text: &str) -> Calls {
    Calls {
        calls: CallText::read_all(text),
        ..Calls::default()
    }
}

fn called(answer: Answer) -> Vec<Called> {
    match answer.data {
        Data::Calls { calls, .. } => calls,
        other => panic!("{other:?}"),
    }
}

fn first(called: &Called) -> &Shown {
    match &called.returned {
        Returned::Values(values) => &values[0],
        other => panic!("{other:?}"),
    }
}

fn scaled(shown: &Shown) -> String {
    match &shown.reading {
        Some(Reading::Amount(amount)) => format!("{} {}", amount.scaled(), amount.token.symbol),
        other => panic!("{other:?}"),
    }
}

/// The supply of the token by `call` and by `show`.
fn supply(engine: &Engine, at: BlockRef) -> [String; 2] {
    let asked = asked_at(at);
    let call = lines(&format!("{TOKEN} totalSupply()(uint256)"));
    let call = called(engine.call(&call, None, &asked).unwrap());
    let show = engine.show(&Target::Account(TOKEN), &asked).unwrap();
    let Data::Contract(card) = show.data else {
        panic!("{show:?}");
    };
    let read = card.reads.iter().find(|it| it.function == "totalSupply");
    [scaled(first(&call[0])), scaled(&read.unwrap().outputs[0])]
}

/// Two sessions share what an engine keeps, whatever their Labels are.
#[test]
fn a_token_is_scaled_by_what_it_says_in_the_same_block() {
    let chain = Chain::new([(TOKEN, Contract::token(OF_TOKEN, 6))]);
    let warm = engine(&chain);
    let before = ["5000 TOK", "5000 TOK"];
    let after = ["5 TOK", "5 TOK"];
    assert_eq!(supply(&warm, BlockRef::Latest), before);

    chain.next([(TOKEN, Contract::token(OF_TOKEN, 9))]);
    let other_session = warm.with_labels(Labels::open(1, None, None).unwrap());
    for engine in [&engine(&chain), &warm, &other_session] {
        assert_eq!(supply(engine, BlockRef::Latest), after);
        // Nor does what is new speak for what was.
        assert_eq!(supply(engine, BlockRef::Hash(hash_of(0))), before);
    }
}

/// The name that the output of `kept()` has, and how many round trips that
/// took.
fn output(engine: &Engine, chain: &Chain, call: &str) -> (String, usize) {
    let before = chain.round_trips();
    let answer = engine.call(&lines(call), None, &asked_at(BlockRef::Latest));
    let called = called(answer.unwrap());
    (first(&called[0]).name.clone(), chain.round_trips() - before)
}

fn slot(name: &str) -> B256 {
    (U256::from_be_bytes(keccak256(name).0) - U256::ONE).into()
}

fn proxy(to: Address) -> Contract {
    let slot = slot("eip1967.proxy.implementation");
    Contract::new(OF_PROXY)
        .slot(slot, to)
        .gives("kept()", U256::from(7))
}

#[test]
fn a_proxy_that_was_upgraded_is_read_by_the_code_it_runs_now() {
    let chain = Chain::new([
        (PROXY, proxy(OLD)),
        (OLD, Contract::new(OF_OLD)),
        (NEW, Contract::new(OF_NEW)),
    ]);
    let warm = engine(&chain);
    for call in [format!("{PROXY} kept"), format!("{PROXY} kept()(uint256)")] {
        assert_eq!(output(&warm, &chain, &call).0, "before");
        // The head, and then all the rest at its hash.
        assert_eq!(output(&warm, &chain, &call), ("before".into(), 2));
    }
    chain.next([(PROXY, proxy(NEW))]);
    let other_session = warm.with_labels(Labels::open(1, None, None).unwrap());
    for engine in [&engine(&chain), &warm, &other_session] {
        for call in [format!("{PROXY} kept"), format!("{PROXY} kept()(uint256)")] {
            assert_eq!(output(engine, &chain, &call).0, "since", "{call}");
        }
    }
    // Other code at the same implementation is an upgrade too.
    chain.next([(NEW, Contract::new(OF_OLD))]);
    assert_eq!(output(&warm, &chain, &format!("{PROXY} kept")).0, "before");
}

/// The proxy and its beacon stay as they are, and what the beacon says is
/// another thing.
#[test]
fn a_beacon_that_was_upgraded_is_asked_again() {
    let through = Contract::new(OF_PROXY)
        .slot(slot("eip1967.proxy.beacon"), BEACON)
        .gives("kept()", U256::from(7));
    let beacon = |to: Address| Contract::new(b"beacon").gives("implementation()", to);
    let chain = Chain::new([
        (PROXY, through),
        (BEACON, beacon(OLD)),
        (OLD, Contract::new(OF_OLD)),
        (NEW, Contract::new(OF_NEW)),
    ]);
    let warm = engine(&chain);
    let call = format!("{PROXY} kept");
    assert_eq!(output(&warm, &chain, &call).0, "before");
    assert_eq!(output(&warm, &chain, &call), ("before".into(), 2));
    chain.next([(BEACON, beacon(NEW))]);
    assert_eq!(output(&warm, &chain, &call).0, "since");

    // One that reverts now leaves a proxy that nobody has the code of. It is
    // no contract without a proxy.
    let silent = Contract::new(b"beacon").tells("implementation()", |_| None);
    let nothing = Contract::new(b"beacon").gives("implementation()", Address::ZERO);
    for beacon in [silent, nothing] {
        chain.next([(BEACON, beacon)]);
        for engine in [&engine(&chain), &warm, &warm] {
            let answer = engine.show(&Target::Account(PROXY), &asked_at(BlockRef::Latest));
            let Data::Contract(card) = answer.unwrap().data else {
                panic!("a wallet");
            };
            let proxy = card.proxy.unwrap();
            assert_eq!(proxy.pattern, ProxyPattern::Beacon);
            assert_eq!(proxy.beacon.unwrap().address, BEACON);
            assert_eq!((proxy.implementation, proxy.code), (None, None));
        }
    }
}

/// The supply is the same in both blocks and its decimals are not, so a number
/// of one block with the decimals of the other is wrong a thousand times over.
#[test]
fn an_answer_is_of_one_block_in_whatever_order_a_batch_runs() {
    let chain = Chain::new([(TOKEN, Contract::token(OF_TOKEN, 6))]);
    chain.next([(
        TOKEN,
        Contract::token(b"other", 9).gives("totalSupply()", U256::from(7_000_000_000_u64)),
    )]);
    chain.is_out_of_order.store(true, Ordering::Relaxed);
    let warm = engine(&chain);
    let call = format!("{TOKEN} totalSupply()(uint256)");
    for _ in 0..6 {
        for engine in [&engine(&chain), &warm] {
            let answer = engine.call(&lines(&call), None, &asked_at(BlockRef::Latest));
            let answer = answer.unwrap();
            let at = answer.at.unwrap().number;
            let is = ["5000 TOK", "7 TOK"][usize::try_from(at).unwrap()];
            assert_eq!(scaled(first(&called(answer)[0])), is, "block {at}");

            let answer = engine.show(&Target::Account(TOKEN), &asked_at(BlockRef::Latest));
            let answer = answer.unwrap();
            let at = answer.at.unwrap().number;
            let Data::Contract(card) = answer.data else {
                panic!("a wallet");
            };
            // Only the code of block 0 has a source.
            assert_eq!(card.source.is_some(), at == 0, "block {at}");
            assert_eq!(card.reads.len(), if at == 0 { 2 } else { 0 });
        }
    }
}

/// An ABI that was kept does not say that a contract has no such function.
#[test]
fn a_function_that_an_upgrade_added_is_found() {
    let chain = Chain::new([
        (PROXY, proxy(OLD)),
        (OLD, Contract::new(OF_OLD)),
        (NEW, Contract::new(OF_NEW)),
    ]);
    let warm = engine(&chain);
    assert_eq!(output(&warm, &chain, &format!("{PROXY} kept")).0, "before");
    chain.next([(PROXY, proxy(NEW).gives("added()", U256::ONE))]);
    let other_session = warm.with_labels(Labels::open(1, None, None).unwrap());
    let alone = format!("{PROXY} added");
    assert_eq!(output(&other_session, &chain, &alone).0, "count");
    // Beside another call too, where one that fails does not stop the rest.
    let both = format!("{PROXY} added\n{PROXY} kept");
    assert_eq!(output(&warm, &chain, &both).0, "count");
    let answer = warm.call(
        &lines(&format!("{PROXY} missing")),
        None,
        &asked_at(BlockRef::Latest),
    );
    assert!(matches!(answer, Err(QueryError::Usage(_))), "{answer:?}");

    // Nor does what was a wallet stay one.
    let made = format!("{OLD} kept");
    chain.next([(OLD, Contract::default())]);
    let answer = warm.call(&lines(&made), None, &asked_at(BlockRef::Latest));
    assert!(matches!(answer, Err(QueryError::Usage(_))), "{answer:?}");
    chain.next([(OLD, Contract::new(OF_OLD).gives("kept()", U256::ONE))]);
    chain.is_out_of_order.store(true, Ordering::Relaxed);
    for _ in 0..4 {
        let answer = warm.call(&lines(&made), None, &asked_at(BlockRef::Latest));
        match answer {
            Ok(answer) => assert_eq!(answer.at.unwrap().number, 3),
            Err(error) => assert!(matches!(error, QueryError::Usage(_)), "{error}"),
        }
    }
}

/// A slot that nobody answered for may hold another address by now.
#[test]
fn a_slot_that_is_not_answered_does_not_count_as_unchanged() {
    let chain = Chain::new([(PROXY, proxy(OLD)), (OLD, Contract::new(OF_OLD))]);
    let warm = engine(&chain);
    let call = format!("{PROXY} kept");
    assert_eq!(output(&warm, &chain, &call).0, "before");
    chain.next([(PROXY, proxy(NEW)), (NEW, Contract::new(OF_NEW))]);
    *chain.silent.lock().unwrap() = Some(|call| call.method == "eth_getStorageAt");
    let answer = warm.call(&lines(&call), None, &asked_at(BlockRef::Latest));
    assert!(matches!(answer, Err(QueryError::Node(_))), "{answer:?}");
    *chain.silent.lock().unwrap() = None;
    assert_eq!(output(&warm, &chain, &call).0, "since");
}

/// A transfer of 5,000,000,000 parts of the token and 2 ETH in block 0.
fn send(chain: &Chain, status: Option<&str>) {
    let block = json!({ "blockHash": hash_of(0), "blockNumber": "0x0",
        "transactionHash": SENT, "transactionIndex": "0x0" });
    let with = |more: serde_json::Value| {
        let mut all = block.as_object().unwrap().clone();
        all.extend(more.as_object().unwrap().clone());
        serde_json::Value::from(all)
    };
    let log = with(json!({
        "address": TOKEN,
        "topics": [keccak256("Transfer(address,address,uint256)"), SENDER.into_word(), OLD.into_word()],
        "data": B256::from(U256::from(5_000_000_000_u64)),
        "logIndex": "0x0",
    }));
    let transaction = with(json!({ "hash": SENT, "from": SENDER, "to": NEW,
        "value": "0x1bc16d674ec80000", "input": "0x", "gas": "0x5208", "nonce": "0x0" }));
    let receipt = with(json!({ "from": SENDER, "to": NEW, "status": status,
        "gasUsed": "0x5208", "logs": [log] }));
    chain
        .sent
        .lock()
        .unwrap()
        .insert(SENT, (transaction, receipt));
}

fn sent(engine: &Engine) -> (TransactionCard, Vec<String>) {
    let answer = engine.show(&Target::Transaction(SENT), &asked_at(BlockRef::Latest));
    let answer = answer.unwrap();
    match answer.data {
        Data::Transaction(card) => (*card, answer.trust.notes),
        other => panic!("{other:?}"),
    }
}

/// What moved for the sender.
fn lost(card: &TransactionCard) -> Vec<String> {
    let of = card.moved.iter().find(|it| it.account.address == SENDER);
    let net = of.iter().flat_map(|it| &it.net);
    let net = net.map(|it| match it {
        Money::Amount(amount) => format!("{} {}", amount.scaled(), amount.token.symbol),
        Money::Raw { raw, .. } => format!("{raw} of something"),
        other => panic!("{other:?}"),
    });
    net.collect()
}

#[test]
fn an_old_transaction_is_read_as_its_own_block_was() {
    let chain = Chain::new([(TOKEN, Contract::token(OF_TOKEN, 6))]);
    send(&chain, Some("0x1"));
    chain.next([(TOKEN, Contract::token(OF_TOKEN, 9))]);
    let engine = engine(&chain);
    // The head was asked first, and does not speak for the older block.
    assert_eq!(supply(&engine, BlockRef::Latest)[0], "5 TOK");
    assert_eq!(lost(&sent(&engine).0), ["-2 ETH", "-5000 TOK"]);

    // A node that has lost that block says so, and nobody asks the head.
    let lost_it =
        |call: &RpcCall| matches!(call.method, "eth_call" | "eth_getCode" | "eth_getStorageAt");
    *chain.silent.lock().unwrap() = Some(lost_it);
    let (card, notes) = sent(&self::engine(&chain));
    assert_eq!(lost(&card), ["-2 ETH", "5000000000 of something"]);
    let says = "what its contracts said in that block is missing";
    assert!(notes.iter().any(|it| it.contains(says)), "{notes:?}");
}

/// What an engine keeps of a contract is what it was when it was last asked.
#[test]
fn an_old_transaction_has_no_name_that_came_later() {
    let chain = Chain::new([
        (TOKEN, Contract::token(OF_TOKEN, 6)),
        (NEW, Contract::new(OF_OLD)),
    ]);
    send(&chain, Some("0x1"));
    let now = Contract::new(OF_NEW).gives("kept()", U256::ONE);
    chain.next([(NEW, now)]);
    let warm = engine(&chain);
    assert_eq!(output(&warm, &chain, &format!("{NEW} kept")).0, "since");
    let name = |card: &TransactionCard| {
        let name = card.to.as_ref().and_then(|it| it.name.as_ref());
        name.map(|it| it.text.clone())
    };
    assert_eq!(name(&sent(&warm).0).as_deref(), Some("Old"));

    assert_eq!(output(&warm, &chain, &format!("{NEW} kept")).0, "since");
    // The state of that block, or not even its head.
    let losses: [fn(&RpcCall) -> bool; 2] = [
        |call| matches!(call.method, "eth_call" | "eth_getCode" | "eth_getStorageAt"),
        |call| call.method == "eth_getBlockByHash",
    ];
    for loss in losses {
        *chain.silent.lock().unwrap() = None;
        assert_eq!(output(&warm, &chain, &format!("{NEW} kept")).0, "since");
        *chain.silent.lock().unwrap() = Some(loss);
        let (card, notes) = sent(&warm);
        assert_eq!(name(&card), None);
        let says = "what its contracts said in that block is missing";
        assert!(notes.iter().any(|it| it.contains(says)), "{notes:?}");
    }
}

fn block(engine: &Engine) -> (BlockCard, Vec<String>) {
    let target = Target::Block(BlockRef::Hash(hash_of(0)).into());
    let answer = engine.show(&target, &asked_at(BlockRef::Latest)).unwrap();
    match answer.data {
        Data::Block(card) => (*card, answer.trust.notes),
        other => panic!("{other:?}"),
    }
}

/// Neither no receipt nor one without a status says that ETH moved.
#[test]
fn what_nobody_says_succeeded_moved_nothing() {
    let with = |status| {
        let chain = Chain::new([(TOKEN, Contract::token(OF_TOKEN, 6))]);
        send(&chain, status);
        chain
    };
    let two = U256::from(2_000_000_000_000_000_000_u64);
    let (card, _) = block(&engine(&with(Some("0x1"))));
    let whole = card.outcome.unwrap().sent.unwrap();
    assert_eq!((whole.sum, whole.senders, whole.reverted), (two, 1, 0));
    assert_eq!((whole.token_transfers, whole.tokens), (1, 1));
    let reverted = with(Some("0x0"));
    change(&reverted, |receipt| receipt["logs"] = json!([]));
    assert_eq!(sent(&engine(&reverted)).0.moved, Vec::new());
    let (card, _) = block(&engine(&reverted));
    let whole = card.outcome.unwrap().sent.unwrap();
    assert_eq!(
        (whole.sum, whole.senders, whole.reverted),
        (U256::ZERO, 0, 1)
    );

    for status in [None, Some("0x2")] {
        let chain = with(status);
        let (card, notes) = block(&engine(&chain));
        assert_eq!(card.outcome.unwrap().sent, None);
        assert!(notes[0].contains("do not say which"), "{notes:?}");
        let (card, notes) = sent(&engine(&chain));
        assert_eq!((card.succeeded, card.moved), (None, Vec::new()));
        assert_eq!(card.events.len(), 1);
        assert!(notes[0].contains("does not say whether"), "{notes:?}");
    }

    let chain = with(Some("0x1"));
    *chain.silent.lock().unwrap() = Some(|call| call.method == "eth_getBlockReceipts");
    let (card, notes) = block(&engine(&chain));
    assert_eq!((card.transactions, card.outcome), (1, None));
    assert!(notes[0].contains("what came of it is missing"), "{notes:?}");
}

fn change(chain: &Chain, with: impl Fn(&mut serde_json::Value)) {
    with(&mut chain.sent.lock().unwrap().get_mut(&SENT).unwrap().1);
}

/// Receipts of another transaction say nothing of this one, and nor do logs of
/// another one, or any of one that reverted.
#[test]
fn a_receipt_is_read_only_for_its_own_transaction() {
    let changes: [fn(&mut serde_json::Value); 4] = [
        |receipt| receipt["transactionHash"] = json!(B256::ZERO),
        |receipt| receipt["logs"][0]["transactionHash"] = json!(B256::ZERO),
        |receipt| receipt["logs"][0]["blockHash"] = json!(B256::ZERO),
        |receipt| receipt["status"] = json!("0x0"),
    ];
    for with in changes {
        let chain = Chain::new([(TOKEN, Contract::token(OF_TOKEN, 6))]);
        send(&chain, Some("0x1"));
        change(&chain, with);
        let (card, notes) = block(&engine(&chain));
        assert_eq!(card.outcome, None);
        assert!(
            notes[0].contains("not those of its transactions"),
            "{notes:?}"
        );
        let answer = engine(&chain).show(&Target::Transaction(SENT), &asked_at(BlockRef::Latest));
        assert!(matches!(answer, Err(QueryError::Node(_))), "{answer:?}");
    }
}

/// A fold would call from the address of `Multicall3`.
#[test]
fn a_call_has_the_same_caller_however_it_is_asked() {
    let mirror = Contract::new(b"mirror").tells("caller()", |from| Some(from.into_word().into()));
    let chain = Chain::new([(NEW, mirror), (TOKEN, Contract::token(OF_TOKEN, 6))]);
    let callers = |text: &str, from: Option<&str>, at: BlockRef| -> Vec<Value> {
        let calls = Calls {
            from: from.map(str::to_owned),
            ..lines(text)
        };
        let before = chain.round_trips();
        let answer = engine(&chain).call(&calls, None, &asked_at(at)).unwrap();
        if chain.folds.load(Ordering::Relaxed) {
            let is_named = matches!(at, BlockRef::Hash(_));
            assert_eq!(chain.round_trips() - before, 2 - usize::from(is_named));
        }
        let all = called(answer).into_iter();
        let all = all.filter(|it| it.contract.as_ref().unwrap().address == NEW);
        all.map(|it| first(&it).value.clone()).collect()
    };
    let one = format!("{NEW} caller()(address)");
    let batch = format!("{one}\n{TOKEN} totalSupply()(uint256)\n{NEW} caller()(address)");
    for folds in [true, false] {
        chain.folds.store(folds, Ordering::Relaxed);
        for at in [BlockRef::Latest, BlockRef::Hash(hash_of(0))] {
            assert_eq!(callers(&one, None, at), [Value::Address(Address::ZERO)]);
            assert_eq!(
                callers(&batch, None, at),
                vec![Value::Address(Address::ZERO); 2]
            );
            let sender = SENDER.to_string();
            let own = callers(&batch, Some(&sender), at);
            assert_eq!(own, vec![Value::Address(SENDER); 2]);
        }
    }
}

#[test]
fn a_line_that_is_no_call_takes_nothing_from_the_others() {
    let chain = Chain::new([(TOKEN, Contract::token(OF_TOKEN, 6))]);
    let batch = format!("{TOKEN} totalSupply\n{TOKEN} f (1,2\n{TOKEN} decimals");
    let answer = engine(&chain).call(&lines(&batch), None, &asked_at(BlockRef::Latest));
    let all = called(answer.unwrap());
    assert_eq!(scaled(first(&all[0])), "5000 TOK");
    let Returned::Failed(wrong) = &all[1].returned else {
        panic!("{:?}", all[1]);
    };
    assert!(wrong.is_usage && all[1].contract.is_none(), "{wrong:?}");
    assert_eq!(first(&all[2]).value, Value::Uint(U256::from(6)));
}

#[test]
fn an_output_is_scaled_by_the_name_or_the_place_that_was_said() {
    let chain = Chain::new([
        (TOKEN, Contract::token(OF_TOKEN, 6)),
        (OLD, Contract::token(b"other", 9)),
        (NEW, Contract::new(b"no token")),
    ]);
    let ask = |output: &str, token: Address| {
        let calls = Calls {
            units: vec![(OutputSelector::read(output), token.to_string())],
            ..lines(&format!("{TOKEN} totalSupply"))
        };
        engine(&chain).call(&calls, None, &asked_at(BlockRef::Latest))
    };
    for output in ["supply", "0"] {
        let answer = called(ask(output, OLD).unwrap());
        assert_eq!(scaled(first(&answer[0])), "5 TOK");
        // The rule would say 5000, and the user said that it is something else.
        let answer = ask(output, NEW).unwrap();
        let notes = answer.trust.notes.clone();
        assert_eq!(first(&called(answer)[0]).reading, None);
        assert!(
            notes.iter().any(|it| it.contains("no decimals")),
            "{notes:?}"
        );
    }
    for output in ["1", "suply"] {
        let error = ask(output, OLD).unwrap_err();
        assert!(
            matches!(&error, QueryError::Usage(it) if it.contains(output)),
            "{error}"
        );
    }
}

struct Saved(NamedView);

impl Handles for Saved {
    fn resolve(&self, _: &str) -> Result<Meant, HandleError> {
        Ok(Meant::View(Box::new(self.0.clone())))
    }

    fn accounts(&self) -> Vec<Address> {
        Vec::new()
    }

    fn views(&self) -> Vec<NamedView> {
        Vec::new()
    }

    fn place(&self, _: &[Address]) -> Option<Pinned> {
        None
    }
}

/// The name of its output stays, and so does the word for who gave it.
#[test]
fn a_view_that_runs_again_says_who_named_it() {
    let chain = Chain::new([(TOKEN, Contract::token(OF_TOKEN, 6))]);
    let given = named(&chain, NameOrigin::GivenAbi);
    let answer = given.call(
        &lines(&format!("{TOKEN} totalSupply")),
        None,
        &asked_at(BlockRef::Latest),
    );
    let answer = answer.unwrap();
    let word = answer.trust.names;
    assert!(word.is_some());
    let one = called(answer).remove(0);
    let saved = Saved(NamedView {
        call: one.view.unwrap(),
        names: one.names,
        resolved: Vec::new(),
    });
    let asked = Asked {
        handles: &saved,
        ..asked_at(BlockRef::Latest)
    };
    // Nobody else describes the contract now.
    let answer = over(&chain, Vec::new())
        .call(&lines("@v1"), None, &asked)
        .unwrap();
    assert_eq!(answer.trust.names, word);
    assert_eq!(first(&called(answer)[0]).name, "supply");
}

/// Names that came from code are as good as that code, and those that a user
/// gave stay as they are.
#[test]
fn a_view_that_runs_again_after_an_upgrade_is_named_by_the_new_code() {
    let chain = Chain::new([
        (PROXY, proxy(OLD)),
        (OLD, Contract::new(OF_OLD)),
        (NEW, Contract::new(OF_NEW)),
    ]);
    let run = |engine: &Engine, saved: &Saved| {
        let asked = Asked {
            handles: saved,
            ..asked_at(BlockRef::Latest)
        };
        let answer = engine.call(&lines("@v1"), None, &asked).unwrap();
        let one = called(answer).remove(0);
        (first(&one).name.clone(), one.names)
    };
    let save = |engine: &Engine| {
        let call = lines(&format!("{PROXY} kept"));
        let answer = engine
            .call(&call, None, &asked_at(BlockRef::Latest))
            .unwrap();
        let one = called(answer).remove(0);
        Saved(NamedView {
            call: one.view.unwrap(),
            names: one.names,
            resolved: Vec::new(),
        })
    };
    let warm = engine(&chain);
    let given = named(&chain, NameOrigin::GivenAbi);
    let (of_code, of_user) = (save(&warm), save(&given));
    let exact = Some(NameOrigin::Exact);
    assert_eq!(run(&warm, &of_code), ("before".into(), exact));

    chain.next([(PROXY, proxy(NEW))]);
    for engine in [&warm, &engine(&chain)] {
        assert_eq!(run(engine, &of_code), ("since".into(), exact));
        let by_user = ("before".into(), Some(NameOrigin::GivenAbi));
        assert_eq!(run(engine, &of_user), by_user);
    }
    // Nobody has the source of this one.
    chain.next([(NEW, Contract::new(b"closed"))]);
    for engine in [&warm, &engine(&chain)] {
        assert_eq!(run(engine, &of_code), (String::new(), None));
    }
}

/// Takes its time for each contract, and counts them.
struct Slow(Arc<AtomicUsize>);

impl AbiProvider for Slow {
    fn name(&self) -> &str {
        "a slow source"
    }

    fn contract(&self, _: u64, _: Address, _: &Code) -> Result<Option<Described>, ProviderError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(200));
        Ok(None)
    }
}

#[test]
fn no_lookup_begins_once_nobody_waits_for_it() {
    const ALL: u8 = 40;
    let contract = |at: u8| (Address::with_last_byte(at), Contract::token(&[at], 6));
    let chain = Chain::new((1..=ALL).map(contract));
    let calls = (1..=ALL).map(|at| format!("{} decimals()(uint8)", Address::with_last_byte(at)));
    let calls: Vec<String> = calls.collect();
    let begun = Arc::new(AtomicUsize::new(0));
    let engine = over(&chain, vec![Box::new(Slow(begun.clone()))]);
    let asked = Asked {
        // Two seconds of it are kept for the node.
        until: Some(Instant::now() + Duration::from_millis(2_300)),
        ..asked_at(BlockRef::Latest)
    };
    let answer = engine
        .call(&lines(&calls.join("\n")), None, &asked)
        .unwrap();
    let notes = answer.trust.notes.clone();
    assert!(
        notes.iter().any(|it| it.contains("not there in time")),
        "{notes:?}"
    );
    let six = U256::from(6);
    assert!(
        called(answer)
            .iter()
            .all(|it| first(it).value == Value::Uint(six))
    );
    thread::sleep(Duration::from_millis(600));
    let begun = begun.load(Ordering::Relaxed);
    // Six at a time, and each of them can begin twice in that time.
    assert!((1..=12).contains(&begun), "{begun}");
}
