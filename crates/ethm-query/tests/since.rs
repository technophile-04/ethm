//! What `tail` and `diff` say happened from one block to another, on a small
//! chain that the test writes down and on the recorded ones.

mod common;
mod questions;

use std::sync::Arc;

use alloy_primitives::{Address, B256, Bytes, U256, address, keccak256};
use common::{
    engine,
    node::{Chain, Contract, Sources as Names, hash_of, transfer},
    round_trips,
};
use ethm_providers::{
    AbiLookup, BlockRef, ChainId, ChainRpc, Labels, NameOrigin, Pinned, Rpc, RpcCall,
};
use ethm_query::{
    Answer, BlockAt, BlocksAsked, CallText, Calls, Data, DiffAsked, DiffCard, Engine, HandleError,
    Handles, Meant, Money, Moved, NamedView, NoHandles, QueryError, Shown, Sources, TailAsked,
    TailBlock, TailCard, Tailed,
};
use ethm_views::Value;
use questions::{last, newest};
use serde_json::json;

const TOKEN: Address = address!("00000000000000000000000000000000000000aa");
const PROXY: Address = address!("00000000000000000000000000000000000000bb");
const OLD: Address = address!("0000000000000000000000000000000000000001");
const NEW: Address = address!("0000000000000000000000000000000000000002");
const ALICE: Address = address!("0000000000000000000000000000000000000a11");
const BOB: Address = address!("0000000000000000000000000000000000000b0b");
const CAROL: Address = address!("0000000000000000000000000000000000000ca0");

fn engine_of(chain: &Arc<Chain>) -> Engine {
    const TOKEN: &str = "event Transfer(address indexed from, address indexed to, uint256 value); \
        function totalSupply() view returns (uint256 supply); \
        function transfer(address to, uint256 value) returns (bool)";
    let names = Names(vec![
        (b"token"[..].into(), "Token", TOKEN, NameOrigin::Exact),
        (
            b"old"[..].into(),
            "Old",
            "function kept() view returns (uint256); function gone() view returns (uint256); \
                event Upgraded(address indexed implementation)",
            NameOrigin::Exact,
        ),
        (
            b"new"[..].into(),
            "New",
            "function kept() view returns (uint256); function added() view returns (uint256)",
            NameOrigin::Exact,
        ),
    ]);
    let rpc: Arc<dyn ChainRpc> = chain.clone();
    Engine::new(Sources {
        chain: ChainId(1).profile(),
        rpc: Arc::new(Rpc::new(rpc, None)),
        abis: Arc::new(AbiLookup::new(
            Vec::new(),
            None,
            vec![Box::new(names)],
            None,
        )),
        labels: Labels::open(1, None, None).unwrap(),
        ens: None,
        web: None,
    })
}

/// A token whose supply is so many parts.
fn token(supply: u64) -> Contract {
    Contract::token(b"token", 6).gives("totalSupply()", U256::from(supply))
}

fn tail_of(answer: Answer) -> TailCard {
    match answer.data {
        Data::Tail(card) => *card,
        other => panic!("{other:?}"),
    }
}

fn tail(engine: &Engine, targets: &[Address], blocks: BlocksAsked) -> TailCard {
    let asked = TailAsked {
        targets: targets.iter().map(Address::to_string).collect(),
        blocks,
        since: None,
    };
    tail_of(engine.tail(&asked, &newest(&NoHandles)).unwrap())
}

/// The same with what it goes without.
fn tail_and_notes(
    chain: &Arc<Chain>,
    targets: &[Address],
    blocks: BlocksAsked,
) -> (TailCard, String) {
    let asked = TailAsked {
        targets: targets.iter().map(Address::to_string).collect(),
        blocks,
        since: None,
    };
    let answer = engine_of(chain).tail(&asked, &newest(&NoHandles)).unwrap();
    let notes = answer.trust.notes.join("\n");
    (tail_of(answer), notes)
}

fn blocks(card: &TailCard) -> &[TailBlock] {
    match &card.found {
        Tailed::Targets(blocks) => blocks,
        other => panic!("{other:?}"),
    }
}

/// What accounts gained and lost, as text.
fn net(all: &[Moved]) -> Vec<(Address, String)> {
    let one = |it: &Moved| {
        let sums = it.net.iter().map(|it| match it {
            Money::Amount(it) => format!("{} {}", it.scaled(), it.token.symbol),
            other => panic!("{other:?}"),
        });
        (it.account.address, sums.collect::<Vec<_>>().join(", "))
    };
    all.iter().map(one).collect()
}

// --- tail ---

/// Whether a call succeeded is one thing beside many. A node that does not say
/// takes nothing else away.
#[test]
fn a_receipt_that_is_missing_takes_nothing_else_away() {
    let chain = Chain::new([(TOKEN, token(1))]);
    chain.next([]);
    let called = chain.emit(1, ALICE, TOKEN, &[]);
    chain.change(called, |sent, _| sent["value"] = json!("0x5"));
    chain.emit(1, BOB, TOKEN, &[transfer(TOKEN, ALICE, BOB, 5_000_000)]);
    *chain.silent.lock().unwrap() = Some(|call| call.method == "eth_getTransactionReceipt");
    let (card, notes) = tail_and_notes(&chain, &[TOKEN], last(1));
    assert!(notes.contains("succeeded is not known for 1 of"), "{notes}");
    let [block] = blocks(&card) else {
        panic!("{card:?}");
    };
    let came = |from: Address| {
        let mut all = block.transactions.iter();
        all.find(|it| it.from.address == from).unwrap().succeeded
    };
    assert_eq!((came(ALICE), came(BOB)), (None, Some(true)));
}

/// A receipt says what came of a transaction in the block that it names. One
/// of another block, or of another place in it, counts no ETH.
#[test]
fn a_receipt_of_another_block_counts_no_eth() {
    let receipts: [fn(&mut serde_json::Value); 4] = [
        |_| (),
        |it| it["blockHash"] = json!(hash_of(2)),
        |it| it["blockNumber"] = json!("0x2"),
        |it| it["transactionIndex"] = json!("0x1"),
    ];
    for (at, change) in receipts.into_iter().enumerate() {
        let chain = Chain::new([(TOKEN, token(1))]);
        (0..2).for_each(|_| chain.next([]));
        let called = chain.emit(1, ALICE, TOKEN, &[]);
        chain.emit(1, BOB, CAROL, &[]);
        chain.change(called, |sent, receipt| {
            sent["value"] = json!("0x5");
            change(receipt);
        });
        let (card, notes) = tail_and_notes(&chain, &[TOKEN, ALICE], last(2));
        let [block] = blocks(&card) else {
            panic!("{card:?}");
        };
        let is_its = at == 0;
        assert_eq!(block.transactions[0].succeeded, is_its.then_some(true));
        assert_eq!(block.net.is_empty(), !is_its, "{at}: {:?}", block.net);
        let said = "not known for 1 of them, and ETH that they sent is not counted: 1 with a receipt of another block";
        assert_eq!(notes.contains(said), !is_its, "{at}: {notes}");
    }
}

/// What is left out is counted, for whatever reason that is.
#[test]
fn calls_that_nobody_was_asked_about_are_counted() {
    let chain = Chain::new([(TOKEN, token(1))]);
    (0..2).for_each(|_| chain.next([]));
    for _ in 0..43 {
        chain.emit(1, ALICE, TOKEN, &[]);
    }
    let silent = chain.emit(2, ALICE, TOKEN, &[]);
    chain.change(silent, |_, receipt| {
        receipt.as_object_mut().unwrap().remove("status");
    });
    let (card, notes) = tail_and_notes(&chain, &[TOKEN], last(2));
    let all = blocks(&card).iter().flat_map(|it| &it.transactions);
    let unknown = all.filter(|it| it.succeeded.is_none()).count();
    assert_eq!(unknown, 5);
    assert!(
        notes.contains("not known for 5 of them, and ETH that they sent is not counted: 1 with a receipt that does not say it, 4 older than the newest 40"),
        "{notes}"
    );
}

#[test]
fn a_block_says_what_was_emitted_called_and_moved() {
    let chain = Chain::new([(TOKEN, token(1))]);
    for _ in 1..6 {
        chain.next([]);
    }
    // Two in one block, one of them by a call into the token.
    let called = chain.emit(2, ALICE, TOKEN, &[transfer(TOKEN, ALICE, BOB, 5_000_000)]);
    let data = [&keccak256("transfer(address,uint256)")[..4], &[0; 64]].concat();
    chain.change(called, |sent, _| {
        sent["input"] = json!(Bytes::from(data.clone()))
    });
    chain.emit(2, CAROL, BOB, &[transfer(TOKEN, BOB, CAROL, 2_000_000)]);
    let failed = chain.emit(4, CAROL, TOKEN, &[]);
    chain.change(failed, |sent, receipt| {
        sent["input"] = json!(Bytes::from(data));
        receipt["status"] = json!("0x0");
    });
    // Nothing to do with the token.
    chain.emit(3, ALICE, BOB, &[]);

    let engine = engine_of(&chain);
    let card = tail(&engine, &[TOKEN], last(5));
    assert_eq!((card.blocks.from, card.blocks.to), (1, 5));
    assert_eq!((card.last.number, card.is_reorg), (5, false));
    let [first, second] = blocks(&card) else {
        panic!("{card:?}");
    };
    assert_eq!((first.number, second.number), (2, 4));
    let kinds: Vec<_> = first
        .kinds
        .iter()
        .map(|it| (it.0.name.as_deref(), it.1))
        .collect();
    assert_eq!(kinds, [(Some("Transfer"), 2)]);
    let calls = |it: &TailBlock| -> Vec<_> {
        let calls = it.calls.iter();
        calls.map(|it| (it.0.name.clone().unwrap(), it.1)).collect()
    };
    assert_eq!(calls(first), [("transfer".into(), 1)]);
    assert_eq!(calls(second), [("transfer".into(), 1)]);
    let came =
        |it: &TailBlock| -> Vec<_> { it.transactions.iter().map(|it| it.succeeded).collect() };
    assert_eq!(came(first), [Some(true), Some(true)]);
    assert_eq!(came(second), [Some(false)]);

    // The same blocks as two accounts see them.
    let card = tail(&engine, &[ALICE, BOB], last(5));
    let of_block = |at: usize| net(&blocks(&card)[at].net);
    assert_eq!(
        of_block(0),
        [(ALICE, "-5 TOK".into()), (BOB, "3 TOK".into())]
    );
    let numbers: Vec<u64> = blocks(&card).iter().map(|it| it.number).collect();
    assert_eq!(numbers, [2, 3]);
}

/// The ends of the range say one thing and a block between them another, so
/// what the token moved in each block has no unit.
#[test]
fn a_block_between_the_ends_can_have_other_decimals() {
    let of = |decimals| Contract::token(b"token", decimals);
    let chain = Chain::new([(TOKEN, of(6))]);
    for (block, decimals) in [(1, 6), (2, 2), (3, 6)] {
        chain.next([(TOKEN, of(decimals))]);
        if block < 3 {
            chain.emit(block, ALICE, TOKEN, &[transfer(TOKEN, ALICE, BOB, 700)]);
        }
    }
    let asked = TailAsked {
        targets: vec![BOB.to_string()],
        blocks: last(3),
        since: None,
    };
    let answer = engine_of(&chain).tail(&asked, &newest(&NoHandles)).unwrap();
    let notes = answer.trust.notes.clone();
    assert!(
        notes.iter().any(|it| it.contains("changed its decimals")),
        "{notes:?}"
    );
    let card = tail_of(answer);
    assert_eq!(blocks(&card).len(), 2);
    for block in blocks(&card) {
        let is_raw = |it: &Money| matches!(it, Money::Raw { .. });
        assert!(block.net[0].net.iter().all(is_raw), "{block:?}");
    }
}

/// A session with some Views, that read up to a block.
struct Session {
    views: Vec<NamedView>,
    place: Option<Pinned>,
}

impl Handles for Session {
    fn resolve(&self, _: &str) -> Result<Meant, HandleError> {
        Err(HandleError::Wrong("no handle is asked about".into()))
    }

    fn accounts(&self) -> Vec<Address> {
        Vec::new()
    }

    fn views(&self) -> Vec<NamedView> {
        self.views.clone()
    }

    fn place(&self, _: &[Address]) -> Option<Pinned> {
        self.place
    }
}

fn session(place: Option<Pinned>) -> Session {
    let views = Vec::new();
    Session { views, place }
}

fn pinned(number: usize) -> Pinned {
    Pinned {
        number: number as u64,
        hash: hash_of(number),
    }
}

fn look(engine: &Engine, targets: &[Address], session: &Session) -> Answer {
    let asked = TailAsked {
        targets: targets.iter().map(Address::to_string).collect(),
        ..TailAsked::default()
    };
    engine.tail(&asked, &newest(session)).unwrap()
}

/// A View as a session has it, after a call.
fn view(engine: &Engine, call: &str) -> NamedView {
    let call = Calls {
        calls: CallText::read_all(call),
        ..Calls::default()
    };
    let answer = engine.call(&call, None, &newest(&NoHandles)).unwrap();
    let Data::Calls { mut calls, .. } = answer.data else {
        panic!()
    };
    let call = calls.remove(0);
    NamedView {
        call: call.view.unwrap(),
        names: call.names,
        resolved: Vec::new(),
    }
}

/// The first View has no value anywhere. What the second one did is told of the
/// second one.
#[test]
fn a_view_that_reverts_takes_no_move_from_another() {
    let held = format!("{TOKEN} balanceOf(address)(uint256) {ALICE}");
    let with_held = |supply| token(supply).gives("balanceOf(address)", U256::from(1));
    let chain = Chain::new([(TOKEN, with_held(1_000_000))]);
    let engine = engine_of(&chain);
    let views = vec![
        view(&engine, &held),
        view(&engine, &format!("{TOKEN} totalSupply")),
    ];
    // From here on nobody can ask what an account holds.
    chain.next([(TOKEN, token(2_000_000))]);
    chain.next([(TOKEN, token(3_000_000))]);
    chain.emit(2, ALICE, TOKEN, &[transfer(TOKEN, ALICE, BOB, 1)]);
    let session = Session {
        views,
        place: Some(pinned(1)),
    };
    let card = tail_of(look(&engine, &[TOKEN], &session));
    let [followed] = &card.followed[..] else {
        panic!("{:?}", card.followed);
    };
    assert!(
        followed
            .view
            .call
            .spec
            .call
            .starts_with(&keccak256("totalSupply()")[..4])
    );
    let [moved] = &blocks(&card)[0].moves[..] else {
        panic!("{card:?}");
    };
    assert_eq!(moved.view, 0, "its place among those that are followed");
    assert_eq!(
        (&moved.before, &moved.after),
        (&followed.before, &followed.after)
    );
}

/// A value of an older block is one in the decimals of its time, and nothing
/// that moved says what those were.
#[test]
fn a_followed_view_has_no_unit_when_its_token_changed() {
    let of = |decimals| Contract::token(b"token", decimals);
    let chain = Chain::new([(TOKEN, of(6))]);
    let engine = engine_of(&chain);
    let session = Session {
        views: vec![view(&engine, &format!("{TOKEN} totalSupply"))],
        place: Some(pinned(0)),
    };
    for (block, decimals) in [(1, 6), (2, 2), (3, 6)] {
        chain.next([(TOKEN, of(decimals))]);
        chain.emit(block, ALICE, TOKEN, &[]);
    }
    let card = tail_of(look(&engine, &[TOKEN], &session));
    let [followed] = &card.followed[..] else {
        panic!("{card:?}");
    };
    assert_eq!(followed.before[0].reading, None);
    assert_eq!(followed.after[0].reading, None);
}

#[test]
fn a_view_of_the_session_is_followed_block_by_block() {
    let chain = Chain::new([(TOKEN, token(1_000_000))]);
    let engine = engine_of(&chain);
    let session = Session {
        views: vec![view(&engine, &format!("{TOKEN} totalSupply"))],
        place: Some(pinned(0)),
    };
    chain.next([(TOKEN, token(3_000_000))]);
    chain.next([]);
    chain.next([(TOKEN, token(4_000_000))]);
    chain.emit(
        1,
        ALICE,
        TOKEN,
        &[transfer(TOKEN, Address::ZERO, ALICE, 2_000_000)],
    );
    chain.emit(2, ALICE, TOKEN, &[transfer(TOKEN, ALICE, BOB, 1)]);
    chain.emit(
        3,
        ALICE,
        TOKEN,
        &[transfer(TOKEN, Address::ZERO, ALICE, 1_000_000)],
    );
    let card = tail_of(look(&engine, &[TOKEN], &session));
    let value = |shown: &[Shown]| match &shown[0].reading {
        Some(ethm_query::Reading::Amount(it)) => it.scaled(),
        other => panic!("{other:?}"),
    };
    let [followed] = &card.followed[..] else {
        panic!("{card:?}");
    };
    assert_eq!(
        (value(&followed.before), value(&followed.after)),
        ("1".into(), "4".into())
    );
    let moves = blocks(&card).iter().map(|block| {
        let one = |it: &ethm_query::ViewMove| (value(&it.before), value(&it.after));
        block.moves.iter().map(one).collect::<Vec<_>>()
    });
    let expected = [
        vec![("1".into(), "3".into())],
        vec![],
        vec![("3".into(), "4".into())],
    ];
    assert_eq!(moves.collect::<Vec<_>>(), expected);
    // A View of another contract is none of its business.
    let card = tail_of(look(&engine, &[BOB], &session));
    assert_eq!(card.followed, []);
}

/// Each look goes on where the last one ended. No block is there twice, and
/// none is left out without a word.
#[test]
fn a_look_goes_on_after_the_last_one() {
    let chain = Chain::new([(TOKEN, token(1))]);
    for _ in 1..=150 {
        chain.next([]);
    }
    let engine = engine_of(&chain);
    let span = |answer: Answer| {
        let notes = answer.trust.notes.clone();
        let card = tail_of(answer);
        ((card.blocks.from, card.blocks.to), card.is_reorg, notes)
    };
    let first = span(look(&engine, &[TOKEN], &session(None)));
    assert_eq!(first, ((141, 150), false, vec![]));
    let next = span(look(&engine, &[TOKEN], &session(Some(pinned(147)))));
    assert_eq!(next, ((148, 150), false, vec![]));
    // At the head and past it there is nothing new.
    for at in [150, 152] {
        let card = tail_of(look(&engine, &[TOKEN], &session(Some(pinned(at)))));
        assert_eq!((card.blocks.count(), card.last), (0, pinned(at)));
    }
    // Too long ago to read all.
    let (blocks, _, notes) = span(look(&engine, &[TOKEN], &session(Some(pinned(20)))));
    assert_eq!(blocks, (51, 150));
    assert!(
        notes[0].contains("blocks 21 to 50 were not read"),
        "{notes:?}"
    );
    // Blocks that are named are read whatever was read before.
    let asked = TailAsked {
        targets: vec![TOKEN.to_string()],
        blocks: BlocksAsked {
            from: Some(BlockAt::Back(3)),
            to: Some(BlockAt::Back(1)),
            last: None,
        },
        since: None,
    };
    let named = engine.tail(&asked, &newest(&session(Some(pinned(149)))));
    assert_eq!(span(named.unwrap()).0, (147, 149));
}

#[test]
fn blocks_that_were_replaced_are_read_again() {
    let chain = Chain::new([(TOKEN, token(1))]);
    for _ in 1..=20 {
        chain.next([]);
    }
    let engine = engine_of(&chain);
    let replaced = Pinned {
        number: 19,
        hash: B256::repeat_byte(0x99),
    };
    let answer = look(&engine, &[TOKEN], &session(Some(replaced)));
    let notes = answer.trust.notes.clone();
    let card = tail_of(answer);
    assert!(card.is_reorg);
    assert_eq!((card.blocks.from, card.blocks.to), (11, 20));
    assert!(notes[0].contains("not on the chain any more"), "{notes:?}");

    // The same when the block that was replaced is the newest one. The next
    // look is at the end of the chain that there is.
    let replaced = Pinned {
        number: 20,
        hash: B256::repeat_byte(0x99),
    };
    let card = tail_of(look(&engine, &[TOKEN], &session(Some(replaced))));
    assert!(card.is_reorg);
    assert_eq!((card.blocks.from, card.blocks.to), (11, 20));
    assert_eq!(card.last, pinned(20));
    let next = tail_of(look(&engine, &[TOKEN], &session(Some(card.last))));
    assert_eq!((next.blocks.count(), next.is_reorg), (0, false));
}

/// A log is asked for by the number of its block. When another block has that
/// number by then, there is no answer, and none that is a log short.
#[test]
fn a_log_of_a_replaced_block_is_no_part_of_an_answer() {
    let chain = Chain::new([(TOKEN, token(1))]);
    for _ in 1..=5 {
        chain.next([]);
    }
    let hash = chain.emit(3, ALICE, TOKEN, &[transfer(TOKEN, ALICE, BOB, 7)]);
    let engine = engine_of(&chain);
    assert_eq!(blocks(&tail(&engine, &[TOKEN], last(4))).len(), 1);
    chain.change(hash, |_, receipt| {
        let other = json!(B256::repeat_byte(0x99));
        receipt["logs"][0]["blockHash"] = other.clone();
        receipt["blockHash"] = other;
    });
    let asked = TailAsked {
        targets: vec![TOKEN.to_string()],
        blocks: last(4),
        since: None,
    };
    let error = engine.tail(&asked, &newest(&NoHandles)).unwrap_err();
    assert!(error.to_string().contains("replaced"), "{error}");
}

/// One round trip for each block, and a line for each.
#[test]
fn with_no_target_every_block_has_its_line() {
    let (engine, replay) = engine("hoodi-changes");
    let about = &questions::on_hoodi()[0];
    let (answer, trips) = round_trips(&replay, || questions::happened(&engine, about));
    let card = tail_of(answer.unwrap());
    assert_eq!(trips, 6, "the head, and five blocks beside each other");
    assert!(card.has_change_lists);
    let Tailed::Blocks(lines) = &card.found else {
        panic!("{card:?}");
    };
    let numbers: Vec<u64> = lines.iter().map(|it| it.number).collect();
    let at = replay.recording().block;
    assert_eq!(numbers, (at - 4..=at).collect::<Vec<_>>());
    assert!(lines.iter().all(|it| it.block.outcome.is_some()));
}

#[test]
fn a_look_has_an_end() {
    let chain = Chain::new([(TOKEN, token(1))]);
    for _ in 1..=150 {
        chain.next([]);
    }
    let engine = engine_of(&chain);
    for (targets, most) in [(vec![TOKEN.to_string()], 100), (vec![], 50)] {
        let asked = TailAsked {
            targets,
            blocks: last(most + 1),
            since: None,
        };
        let error = engine.tail(&asked, &newest(&NoHandles)).unwrap_err();
        assert!(
            error.to_string().contains(&format!("at most {most}")),
            "{error}"
        );
    }
}

// --- diff ---

fn implementation() -> B256 {
    (U256::from_be_bytes(keccak256("eip1967.proxy.implementation").0) - U256::ONE).into()
}

fn proxy(to: Address, kept: u64) -> Contract {
    Contract::new(b"proxy")
        .slot(implementation(), to)
        .gives("kept()", U256::from(kept))
        .gives("gone()", U256::from(1))
        .gives("added()", U256::from(2))
}

/// A proxy that runs `OLD` in the first five blocks and `NEW` after.
fn upgraded() -> (Arc<Chain>, Engine, B256) {
    let chain = Chain::new([
        (PROXY, proxy(OLD, 7)),
        (OLD, Contract::new(b"old")),
        (NEW, Contract::new(b"new")),
    ]);
    for _ in 1..5 {
        chain.next([]);
    }
    chain.next([(PROXY, proxy(NEW, 7))]);
    for _ in 6..=10 {
        chain.next([]);
    }
    let topic = keccak256("Upgraded(address)");
    let by = chain.emit(
        5,
        ALICE,
        PROXY,
        &[(PROXY, vec![topic, NEW.into_word()], Vec::new())],
    );
    let engine = engine_of(&chain);
    (chain, engine, by)
}

fn diff(engine: &Engine, target: Address, after: u64, to: u64) -> Result<Answer, QueryError> {
    let at = |it| Some(BlockAt::from(BlockRef::Number(it)));
    let asked = DiffAsked {
        target: target.to_string(),
        after: at(after),
        to: at(to),
        last: None,
    };
    engine.diff(&asked, &newest(&NoHandles))
}

fn diff_of(answer: Answer) -> DiffCard {
    match answer.data {
        Data::Diff(card) => *card,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_upgrade_is_found_with_the_transaction_that_made_it() {
    let (_, engine, by) = upgraded();
    let card = diff_of(diff(&engine, PROXY, 2, 9).unwrap());
    let runs = card.runs.unwrap();
    assert_eq!(runs.before.unwrap().address, OLD);
    assert_eq!(runs.after.unwrap().address, NEW);
    assert_eq!(runs.by, Some((5, by)));
    // Each end is read by the code that it runs there.
    let changed: Vec<_> = card
        .changed
        .iter()
        .map(|it| {
            (
                it.function.as_str(),
                it.before.is_some(),
                it.after.is_some(),
            )
        })
        .collect();
    assert_eq!(changed, [("added", false, true), ("gone", true, false)]);
    assert_eq!((card.same, card.count), (1, 1));

    // The start is the end of its block, so what is in that block is before.
    let card = diff_of(diff(&engine, PROXY, 5, 9).unwrap());
    assert_eq!((card.runs, card.count), (None, 0));
    assert_eq!((card.blocks.from, card.blocks.to), (6, 9));
    let card = diff_of(diff(&engine, PROXY, 4, 5).unwrap());
    assert!(card.runs.is_some());
}

/// The address of the code is the same, and the code there is another.
#[test]
fn other_code_at_the_same_address_is_a_change_too() {
    let chain = Chain::new([(PROXY, proxy(OLD, 7)), (OLD, Contract::new(b"old"))]);
    chain.next([(OLD, Contract::new(b"new"))]);
    let card = diff_of(diff(&engine_of(&chain), PROXY, 0, 1).unwrap());
    let runs = card.runs.unwrap();
    assert_eq!(runs.before.unwrap().address, runs.after.unwrap().address);
    assert_eq!(runs.by, None);
}

#[test]
fn what_a_function_returns_is_compared_with_its_unit() {
    let chain = Chain::new([(TOKEN, token(1_500_000))]);
    chain.next([(TOKEN, token(2_500_000))]);
    chain.emit(
        1,
        ALICE,
        TOKEN,
        &[transfer(TOKEN, Address::ZERO, ALICE, 1_000_000)],
    );
    let card = diff_of(diff(&engine_of(&chain), TOKEN, 0, 1).unwrap());
    let [supply] = &card.changed[..] else {
        panic!("{:?}", card.changed);
    };
    let scaled = |it: &Option<Vec<Shown>>| match &it.as_ref().unwrap()[0].reading {
        Some(ethm_query::Reading::Amount(it)) => it.scaled(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        (scaled(&supply.before), scaled(&supply.after)),
        ("1.5".into(), "2.5".into())
    );
    assert_eq!(card.kinds.len(), 1);
    assert_eq!(card.samples.len(), 1);
}

/// A node keeps the logs for longer than the state. What it can say is there,
/// and the answer says what is not.
#[test]
fn events_are_there_without_the_old_state() {
    let (chain, engine, _) = upgraded();
    let old = |call: &RpcCall| {
        let is_state = call.method == "eth_call" || call.method == "eth_getCode";
        is_state && call.params[1]["blockHash"] == json!(hash_of(2))
    };
    *chain.silent.lock().unwrap() = Some(old);
    let answer = diff(&engine, PROXY, 2, 9).unwrap();
    let notes = answer.trust.notes.clone();
    let card = diff_of(answer);
    assert!(!card.is_compared && card.runs.is_none() && card.changed.is_empty());
    assert_eq!(card.count, 1);
    assert!(notes[0].contains("at block 2 is not compared"), "{notes:?}");
}

#[test]
fn a_contract_that_was_not_there_yet_is_no_change() {
    let chain = Chain::new([]);
    chain.next([(TOKEN, token(5))]);
    let answer = diff(&engine_of(&chain), TOKEN, 0, 1).unwrap();
    assert!(
        answer.trust.notes[0].contains("no contract at block 0"),
        "{:?}",
        answer.trust
    );
    assert!(!diff_of(answer).is_compared);
    let error = diff(&engine_of(&chain), BOB, 0, 1).unwrap_err();
    assert!(error.to_string().contains("ethm tail"), "{error}");
    let error = diff(&engine_of(&chain), TOKEN, 1, 1).unwrap_err();
    assert!(error.to_string().contains("both are block 1"), "{error}");
}

/// Both ends and the events are asked for at once.
#[test]
fn a_diff_takes_as_long_as_its_slowest_part() {
    let (engine, replay) = engine("mainnet-changes");
    let about = &questions::changes_on_mainnet()[2];
    let ask = || questions::happened(&engine, about).unwrap();
    ask();
    let (answer, trips) = round_trips(&replay, ask);
    assert_eq!(
        trips, 5,
        "the head, and beside each other two ends and the logs"
    );
    let card = diff_of(answer);
    let supply = card.changed.iter().find(|it| it.function == "totalSupply");
    let count = |it: &Option<Vec<Shown>>| match it.as_ref().unwrap()[0].value {
        Value::Uint(count) => count.to::<i128>(),
        ref other => panic!("{other:?}"),
    };
    let supply = supply.unwrap();
    assert_ne!(count(&supply.before), count(&supply.after));
    let at = replay.recording().block;
    assert_eq!((card.from.number, card.to.number), (at - 10, at));
    assert_eq!(card.blocks.count(), 10);
    let kinds: usize = card.kinds.iter().map(|it| it.1).sum();
    assert_eq!(kinds, card.count);
}
