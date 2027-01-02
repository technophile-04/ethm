//! What `logs` makes of what contracts emitted. On a recorded chain it is held
//! against a count of the same logs that shares no code with it, and on a small
//! one against what the test wrote down.

mod common;
mod questions;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering},
};

use alloy_primitives::{Address, B256, Bytes, U256, U512, address, hex, keccak256};
use common::{
    engine,
    node::{Chain, Contract, Sources as Names, transfer},
    round_trips,
};
use ethm_providers::{
    AbiLookup, BlockRef, ChainId, ChainRpc, Labels, NameOrigin, Pinned, ReplayRpc, Rpc, RpcCall,
    RpcError,
};
use ethm_query::{
    Answer, BlockAt, BlocksAsked, Data, DecodedEvent, Engine, Flow, Found, Group, GroupKey,
    HandleError, Handles, Last, LogsAsked, LogsCard, LogsForm, MOST_EVENTS, Meant, Money,
    NamedView, NoHandles, QueryError, Reading, Shown, Sources, TailAsked, Target, TriedCard,
};
use ethm_views::Value;
use questions::{About, FEW, by, logs, newest};
use serde_json::{
    json,
    value::{RawValue, to_raw_value},
};

const USDC: Address = address!("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
const POOL_MANAGER: Address = address!("000000000004444c5dc75cb358380d2e3de08a90");

fn card(answer: Answer) -> LogsCard {
    match answer.data {
        Data::Logs(card) => *card,
        other => panic!("{other:?}"),
    }
}

fn ask(engine: &Engine, asked: &LogsAsked) -> LogsCard {
    card(engine.logs(asked, None, &newest(&NoHandles)).unwrap())
}

fn events(card: LogsCard) -> Vec<DecodedEvent> {
    match card.found {
        Found::Events(events) => events,
        other => panic!("{other:?}"),
    }
}

fn groups(card: LogsCard) -> (Vec<Group>, usize) {
    match card.found {
        Found::Groups { groups, total, .. } => (groups, total),
        other => panic!("{other:?}"),
    }
}

fn flows(card: LogsCard) -> Vec<Flow> {
    match card.found {
        Found::Net { flows, .. } => flows,
        other => panic!("{other:?}"),
    }
}

fn amount(shown: &Shown) -> U256 {
    match &shown.reading {
        Some(Reading::Amount(amount)) => amount.raw.to(),
        other => panic!("{other:?}"),
    }
}

/// An amount with its sign.
fn signed(money: &Money) -> i128 {
    match money {
        Money::Amount(it) if it.negative => -it.raw.to::<i128>(),
        Money::Amount(it) => it.raw.to(),
        other => panic!("{other:?}"),
    }
}

// --- On a recorded chain ---

/// A transfer as the recording has it.
struct Transfer {
    block: u64,
    hash: B256,
    from: Address,
    to: Address,
    value: i128,
}

/// Every transfer of USDC in the blocks of the questions, in order.
fn transfers(replay: &ReplayRpc) -> Vec<Transfer> {
    let topic = keccak256("Transfer(address,address,uint256)");
    let first = replay.recording().block + 1 - FEW;
    let asked = json!([{ "address": [USDC], "topics": [[topic]],
        "fromBlock": format!("{first:#x}"), "toBlock": format!("{:#x}", first + FEW - 1) }]);
    let mut exchanges = replay.recording().exchanges.iter();
    let it = exchanges.find(|it| it.method == "eth_getLogs" && it.params == asked);
    let logs = it.unwrap().result.as_ref().unwrap();
    let logs: Vec<serde_json::Value> = serde_json::from_str(logs.get()).unwrap();
    let number = |it: &serde_json::Value| i128::from_str_radix(&it.as_str().unwrap()[2..], 16);
    let account = |it: &serde_json::Value| it.as_str().unwrap()[26..].parse().unwrap();
    let one = |log: &serde_json::Value| Transfer {
        block: number(&log["blockNumber"]).unwrap().try_into().unwrap(),
        hash: log["transactionHash"].as_str().unwrap().parse().unwrap(),
        from: account(&log["topics"][1]),
        to: account(&log["topics"][2]),
        value: number(&log["data"]).unwrap(),
    };
    logs.iter().map(one).collect()
}

/// The questions of the recording, in their order.
fn asked() -> Vec<LogsAsked> {
    let all = questions::logs_on_mainnet().into_iter();
    all.map(|it| match it {
        About::Logs(it) => it,
        other => panic!("{other:?}"),
    })
    .collect()
}

#[test]
fn what_each_account_gained_is_the_sum_of_what_moved() {
    let (engine, replay) = engine("mainnet-logs");
    let all = transfers(&replay);
    let mut net: BTreeMap<Address, i128> = BTreeMap::new();
    for it in &all {
        *net.entry(it.from).or_default() -= it.value;
        *net.entry(it.to).or_default() += it.value;
    }
    // Tokens that are made or burned come from nobody and go to nobody.
    net.retain(|account, net| *net != 0 && !account.is_zero());
    let answer = ask(&engine, &asked()[0]);
    let hashes: BTreeSet<B256> = all.iter().map(|it| it.hash).collect();
    assert_eq!(
        (answer.count, answer.transactions),
        (all.len(), hashes.len())
    );
    let [flow] = &flows(answer)[..] else {
        panic!("one token was asked about");
    };
    assert_eq!((flow.events, flow.accounts), (all.len(), net.len()));
    let mut sums: Vec<i128> = net.values().copied().collect();
    sums.sort_unstable();
    let of = |lines: &[ethm_query::NetLine]| -> Vec<i128> {
        lines.iter().map(|it| signed(&it.net)).collect()
    };
    assert_eq!(of(&flow.lost), sums[..5]);
    sums.reverse();
    assert_eq!(of(&flow.gained), sums[..5]);
    for line in flow.gained.iter().chain(&flow.lost) {
        let account = line.account.address;
        assert_eq!(signed(&line.net), net[&account], "{account}");
        // The largest is one of its own, and the transaction is the one of it.
        let largest = signed(&line.largest);
        let own = |it: &&Transfer| match largest < 0 {
            true => it.from == account,
            false => it.to == account,
        };
        let largest_of_all = all.iter().filter(own).map(|it| it.value).max();
        assert_eq!(Some(largest.abs()), largest_of_all, "{account}");
        let mut all = all.iter().filter(own);
        assert!(all.any(|it| it.hash == line.by && it.value == largest.abs()));
    }
}

/// So the start can be said without asking for the newest block first.
#[test]
fn blocks_can_be_named_by_how_far_back_they_are() {
    let (engine, replay) = engine("mainnet-logs");
    let asked = asked();
    let named = ask(&engine, &asked[0]);
    assert_eq!(asked[8].blocks.from, Some(BlockAt::Back(FEW - 1)));
    assert_eq!(ask(&engine, &asked[8]), named);
    let at = replay.recording().block;
    let blocks = (named.blocks.from, named.blocks.to, named.blocks.count());
    assert_eq!(blocks, (at + 1 - FEW, at, FEW));
}

#[test]
fn logs_come_the_newest_first_or_the_largest() {
    let (engine, replay) = engine("mainnet-logs");
    let all = transfers(&replay);
    let asked = asked();
    let read = |it: &DecodedEvent| {
        let fields = it.fields.as_ref().unwrap();
        (it.transaction, amount(&fields[2]).to::<i128>())
    };
    let newest: Vec<_> = events(ask(&engine, &asked[1])).iter().map(read).collect();
    let expected = all.iter().rev().take(10).map(|it| (it.hash, it.value));
    assert_eq!(newest, expected.collect::<Vec<_>>());

    let largest = events(ask(&engine, &asked[5]));
    let largest: Vec<i128> = largest.iter().map(|it| read(it).1).collect();
    let mut values: Vec<i128> = all.iter().map(|it| it.value).collect();
    values.sort_unstable();
    values.reverse();
    assert_eq!(largest, values[..3]);
}

#[test]
fn a_group_has_its_count_and_its_sum() {
    let (engine, replay) = engine("mainnet-logs");
    let all = transfers(&replay);
    let asked = asked();
    let mut by_receiver: BTreeMap<Address, (usize, i128)> = BTreeMap::new();
    for it in &all {
        let group = by_receiver.entry(it.to).or_default();
        *group = (group.0 + 1, group.1 + it.value);
    }
    let (found, total) = groups(ask(&engine, &asked[4]));
    assert_eq!(total, by_receiver.len());
    let mut sums: Vec<i128> = by_receiver.values().map(|it| it.1).collect();
    sums.sort_unstable();
    sums.reverse();
    let mut found_sums = Vec::new();
    for group in &found {
        let [
            GroupKey::Field(Shown {
                value: Value::Address(to),
                ..
            }),
        ] = &group.key[..]
        else {
            panic!("{group:?}");
        };
        let [(field, sum)] = &group.sums[..] else {
            panic!("{group:?}");
        };
        assert_eq!(field, "value");
        assert_eq!((group.count, sum.raw.to()), by_receiver[to], "{to}");
        found_sums.push(sum.raw.to::<i128>());
    }
    assert_eq!(found_sums, sums[..3]);

    // One line for each transaction, the newest first.
    let (found, total) = groups(ask(&engine, &asked[3]));
    let hashes: BTreeSet<B256> = all.iter().map(|it| it.hash).collect();
    assert_eq!(total, hashes.len());
    let newest = all.last().unwrap();
    assert_eq!(
        found[0].key,
        [GroupKey::Transaction {
            hash: newest.hash,
            block: newest.block
        }]
    );
}

/// What a node can look for is asked of it as topics, and no more logs come
/// than are wanted.
#[test]
fn a_field_that_is_indexed_is_looked_for_by_the_node() {
    let (engine, replay) = engine("mainnet-logs");
    let all = transfers(&replay);
    let asked = asked();
    let (answer, trips) = round_trips(&replay, || ask(&engine, &asked[6]));
    let to_it = all.iter().filter(|it| it.to == POOL_MANAGER);
    assert_eq!(answer.count, to_it.count());
    // One of them is what the token said of its decimals in each block.
    assert_eq!(trips, 7);
    let sent = replay.asked().concat();
    let filters = sent.iter().filter(|it| it.method == "eth_getLogs");
    let filters: Vec<_> = filters.map(|it| &it.params[0]["topics"][2]).collect();
    assert_eq!(filters, [&json!([POOL_MANAGER.into_word()])]);
    // The second time what is known of the token says what to ask for, and what
    // it said of its decimals is not asked again.
    let (_, trips) = round_trips(&replay, || ask(&engine, &asked[6]));
    assert_eq!(trips, 4);
}

#[test]
fn events_of_two_tokens_are_never_added_up() {
    let (engine, replay) = engine("mainnet-logs");
    let answer = ask(&engine, &asked()[7]);
    let flows = flows(answer);
    let symbols: Vec<_> = flows
        .iter()
        .map(|it| match &it.gained[0].net {
            Money::Amount(it) => it.token.symbol.as_str(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(symbols, ["USDC", "WETH"]);
    let all = transfers(&replay);
    let own = |it: &&Transfer| it.from == POOL_MANAGER || it.to == POOL_MANAGER;
    let own = all.iter().filter(own).filter(|it| it.from != it.to);
    assert_eq!(flows[0].events, own.count());
}

/// Every kind is counted, however little of it is shown.
#[test]
fn a_question_with_no_event_is_about_all_of_them() {
    let (engine, _) = engine("mainnet-logs");
    let answer = ask(&engine, &asked()[9]);
    assert_eq!(answer.event, None);
    let sum: usize = answer.kinds.iter().map(|(_, count)| count).sum();
    assert_eq!(sum, answer.count);
    assert!(answer.kinds.is_sorted_by(|one, other| one.1 >= other.1));
    assert_eq!(events(answer).len(), 10);
}

/// A pool has its two tokens, so the sums of a swap are in two units.
#[test]
fn a_group_of_swaps_is_in_the_tokens_of_its_pool() {
    let (engine, _) = engine("mainnet-logs");
    let (found, total) = groups(ask(&engine, &asked()[10]));
    assert_eq!(found.len(), 5);
    assert!(total > 5);
    assert!(found.is_sorted_by(|one, other| one.count >= other.count));
    for group in found {
        let fields: Vec<&str> = group.sums.iter().map(|it| it.0.as_str()).collect();
        assert_eq!(fields, ["amount0", "amount1"], "{group:?}");
        assert_ne!(group.sums[0].1.token, group.sums[1].1.token);
    }
}

// --- On a small chain ---

const ONE: Address = address!("00000000000000000000000000000000000000a1");
const TWO: Address = address!("00000000000000000000000000000000000000a2");
const THING: Address = address!("00000000000000000000000000000000000000a3");
const ALICE: Address = address!("0000000000000000000000000000000000000a11");
const BOB: Address = address!("0000000000000000000000000000000000000b0b");
const CAROL: Address = address!("0000000000000000000000000000000000000ca0");

/// Two tokens and one contract with events of its own.
fn chain(blocks: usize) -> (Arc<Chain>, Engine) {
    let chain = Chain::new([
        (ONE, Contract::token(b"one", 6)),
        (TWO, Contract::token(b"two", 18)),
        (THING, Contract::new(b"thing")),
    ]);
    for _ in 1..blocks {
        chain.next([]);
    }
    (chain.clone(), engine_over(chain))
}

fn engine_over(rpc: Arc<dyn ChainRpc>) -> Engine {
    engine_of(ChainId(1), rpc)
}

fn engine_of(id: ChainId, rpc: Arc<dyn ChainRpc>) -> Engine {
    engine_with(id, Rpc::new(rpc, None))
}

fn engine_with(id: ChainId, rpc: Rpc) -> Engine {
    const TOKEN: &str = "event Transfer(address indexed from, address indexed to, uint256 value)";
    const OTHER: &str = "function poke(uint256 times); \
        event Noted(uint256 indexed which, string note, address who); \
        event Named(string indexed name)";
    let names = Names(vec![
        (b"one"[..].into(), "One", TOKEN, NameOrigin::Exact),
        (b"two"[..].into(), "Two", TOKEN, NameOrigin::Exact),
        (b"thing"[..].into(), "Thing", OTHER, NameOrigin::Exact),
    ]);
    Engine::new(Sources {
        chain: id.profile(),
        rpc: Arc::new(rpc),
        abis: Arc::new(AbiLookup::new(
            Vec::new(),
            None,
            vec![Box::new(names)],
            None,
        )),
        labels: Labels::open(id.0, None, None).unwrap(),
        ens: None,
        web: None,
    })
}

fn emit(chain: &Chain, at: usize, logs: &[(Address, Vec<B256>, Vec<u8>)]) -> B256 {
    chain.emit(at, ALICE, THING, logs)
}

fn noted(which: u64, note: &str, who: Address) -> (Address, Vec<B256>, Vec<u8>) {
    use alloy_sol_types::SolValue;
    let topic = keccak256("Noted(uint256,string,address)");
    let data = (note.to_owned(), who).abi_encode_params();
    (THING, vec![topic, U256::from(which).into()], data)
}

fn wrong(engine: &Engine, asked: &LogsAsked) -> String {
    match engine.logs(asked, None, &newest(&NoHandles)) {
        Err(QueryError::Usage(text)) => text,
        other => panic!("{other:?}"),
    }
}

fn with(what: &[&str], fields: &[(&str, &str)]) -> LogsAsked {
    LogsAsked {
        fields: fields
            .iter()
            .map(|(field, value)| ((*field).into(), (*value).into()))
            .collect(),
        ..logs(what, 50, LogsForm::Events, 10)
    }
}

/// What came in less what went out, and what only passed through is nothing.
#[test]
fn what_an_account_only_passed_on_is_no_change() {
    let (chain, engine) = chain(3);
    let first = emit(
        &chain,
        1,
        &[
            transfer(ONE, ALICE, BOB, 700),
            transfer(ONE, BOB, CAROL, 700),
        ],
    );
    let second = emit(
        &chain,
        2,
        &[
            transfer(ONE, ALICE, CAROL, 50),
            transfer(ONE, CAROL, CAROL, 9),
        ],
    );
    let answer = ask(&engine, &logs(&[&ONE.to_string()], 3, LogsForm::Net, 10));
    let [flow] = &flows(answer)[..] else { panic!() };
    assert_eq!((flow.events, flow.accounts), (4, 2));
    let line = |it: &ethm_query::NetLine| {
        (
            it.account.address,
            signed(&it.net),
            signed(&it.largest),
            it.by,
        )
    };
    let gained: Vec<_> = flow.gained.iter().map(line).collect();
    let lost: Vec<_> = flow.lost.iter().map(line).collect();
    assert_eq!(gained, [(CAROL, 750, 700, first)]);
    assert_eq!(lost, [(ALICE, -750, -700, first)]);
    assert_ne!(first, second);
}

/// A field that is not indexed is in no topic, so the logs are looked through
/// here.
#[test]
fn a_field_is_found_whether_a_topic_has_it_or_not() {
    let (chain, engine) = chain(2);
    emit(
        &chain,
        1,
        &[noted(7, "a", BOB), noted(8, "b", BOB), noted(8, "a", CAROL)],
    );
    let name = keccak256("Named(string)");
    emit(
        &chain,
        1,
        &[(THING, vec![name, keccak256("rose")], Vec::new())],
    );
    let thing = THING.to_string();
    let bob = BOB.to_string();
    for (event, fields, count) in [
        ("Noted", &[("which", "8")][..], 2),
        ("Noted", &[("note", "a")], 2),
        ("Noted", &[("note", "a"), ("which", "8")], 1),
        ("Noted", &[("who", &bob)], 2),
        ("Noted", &[("who", &bob), ("note", "c")], 0),
        // An indexed text is there only as its hash.
        ("Named", &[("name", "rose")], 1),
        ("Named", &[("name", "tulip")], 0),
        ("noted", &[], 3),
        (
            "Noted(uint256 indexed which, string note, address who)",
            &[],
            3,
        ),
    ] {
        let answer = ask(&engine, &with(&[&thing, event], fields));
        assert_eq!(answer.count, count, "{event} {fields:?}");
    }
    let involving = LogsAsked {
        involving: Some(bob),
        ..with(&[&thing], &[])
    };
    // The address is in the data of these and in no topic.
    assert_eq!(ask(&engine, &involving).count, 0);
}

#[test]
fn an_account_is_found_wherever_an_event_names_it() {
    let (chain, engine) = chain(2);
    emit(
        &chain,
        1,
        &[
            transfer(ONE, ALICE, BOB, 1),
            transfer(TWO, BOB, CAROL, 2),
            transfer(TWO, ALICE, CAROL, 3),
            transfer(TWO, BOB, BOB, 4),
        ],
    );
    let (one, two) = (ONE.to_string(), TWO.to_string());
    let asked = LogsAsked {
        involving: Some(BOB.to_string()),
        ..with(&[&one, &two, "Transfer"], &[])
    };
    let answer = ask(&engine, &asked);
    assert_eq!(answer.count, 3, "each once");
    assert_eq!(answer.targets.len(), 2);
    let read = events(answer);
    let values: Vec<U256> = read
        .iter()
        .map(|it| match it.fields.as_ref().unwrap()[2].value {
            Value::Uint(value) => value,
            ref other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(values, [4, 2, 1].map(U256::from));
}

/// Blocks, transactions, contracts and kinds are there to group by for any
/// event, and fields can stand beside them.
#[test]
fn logs_are_grouped_by_what_they_have_in_common() {
    let (chain, engine) = chain(3);
    emit(
        &chain,
        1,
        &[transfer(ONE, ALICE, BOB, 5), noted(1, "x", BOB)],
    );
    emit(
        &chain,
        2,
        &[transfer(TWO, ALICE, BOB, 7), transfer(TWO, ALICE, CAROL, 8)],
    );
    let all = [ONE, TWO, THING].map(|it| it.to_string());
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    let count = |fields: &[&str]| -> Vec<usize> {
        let (found, total) = groups(ask(&engine, &logs(&all, 3, by(fields), 10)));
        assert_eq!(found.len(), total);
        found.iter().map(|it| it.count).collect()
    };
    assert_eq!(count(&["contract"]), [2, 1, 1]);
    assert_eq!(count(&["block"]), [2, 2]);
    assert_eq!(count(&["event"]), [3, 1]);
    assert_eq!(count(&["from", "to"]), [2, 1], "`Noted` has no such field");
    assert_eq!(count(&["contract", "to"]), [1, 1, 1]);
    // Six decimals and eighteen have no common sum.
    let (found, _) = groups(ask(&engine, &logs(&all, 3, by(&["from"]), 10)));
    let sums: Vec<_> = found[0].sums.iter().map(|it| it.1.scaled()).collect();
    assert_eq!(sums, ["0.000005", "0.000000000000000015"]);
    let compared = LogsAsked {
        by: Some("value".into()),
        ..logs(&all, 3, LogsForm::Events, 10)
    };
    assert!(wrong(&engine, &compared).contains("more than one token"));
}

#[test]
fn a_question_that_makes_no_sense_says_what_would() {
    let (chain, engine) = chain(60);
    emit(&chain, 59, &[noted(1, "x", BOB)]);
    let (thing, alice) = (THING.to_string(), ALICE.to_string());
    let blocks = |from: Option<BlockAt>, to: Option<BlockAt>, last: Option<Last>| LogsAsked {
        what: vec![thing.clone()],
        blocks: BlocksAsked { last, from, to },
        ..LogsAsked::default()
    };
    let number = |it: u64| Some(BlockAt::from(BlockRef::Number(it)));
    let to_group = |fields: &[&str]| logs(&[&thing, "Noted"], 50, by(fields), 10);
    for (asked, words) in [
        (
            with(&[&thing, "Swapped"], &[]),
            "The events are Named, Noted",
        ),
        (
            with(&[&thing, "Noted"], &[("wich", "1")]),
            "The fields are note, which, who",
        ),
        (with(&[&thing, "Noted"], &[("which", "x")]), "not a uint256"),
        (with(&[&alice], &[]), "--involving"),
        (to_group(&["wich"]), "The fields are note, which, who"),
        (
            logs(&[&thing], 50, LogsForm::Net, 5),
            "who gave how much to whom",
        ),
        (blocks(number(9), number(5), None), "after its end"),
        (blocks(number(99), None, None), "no block 99 yet"),
        (
            blocks(Some(BlockAt::Back(99)), None, None),
            "no block 99 before",
        ),
        (blocks(None, None, Some(Last::Blocks(0))), "0 blocks"),
        (logs(&[], 51, LogsForm::Events, 10), "at most 50 blocks"),
    ] {
        let said = wrong(&engine, &asked);
        assert!(said.contains(words), "{asked:?}: {said}");
    }
}

#[test]
fn without_a_contract_every_one_is_read() {
    let (chain, engine) = chain(4);
    emit(
        &chain,
        2,
        &[transfer(ONE, ALICE, BOB, 5), noted(1, "x", BOB)],
    );
    emit(&chain, 3, &[transfer(TWO, ALICE, BOB, 7)]);
    let answer = ask(&engine, &logs(&["Transfer"], 3, LogsForm::Events, 10));
    assert_eq!((answer.count, answer.targets.len()), (2, 0));
    let answer = ask(&engine, &logs(&[], 3, LogsForm::Events, 10));
    assert_eq!((answer.count, answer.transactions), (3, 2));
}

/// A node looks for a topic as it looks for a contract, so only a question
/// that has neither is held to a few blocks.
#[test]
fn a_topic_is_enough_to_look_further_back() {
    let (chain, engine) = chain(120);
    emit(&chain, 3, &[transfer(ONE, ALICE, BOB, 5)]);
    emit(&chain, 90, &[transfer(TWO, BOB, ALICE, 7)]);
    let involving = |what: &[&str]| LogsAsked {
        involving: Some(BOB.to_string()),
        ..logs(what, 119, LogsForm::Events, 10)
    };
    let to_alice = with(&["Transfer"], &[("to", &ALICE.to_string())]);
    let to_alice = LogsAsked {
        blocks: logs(&[], 119, LogsForm::Events, 10).blocks,
        ..to_alice
    };
    for (asked, count) in [
        (logs(&["Transfer"], 119, LogsForm::Events, 10), 2),
        (involving(&["Transfer"]), 2),
        (involving(&[]), 2),
        (to_alice, 1),
    ] {
        assert_eq!(ask(&engine, &asked).count, count, "{asked:?}");
    }
    let said = wrong(&engine, &logs(&[], 119, LogsForm::Events, 10));
    assert!(said.contains("at most 50 blocks"), "{said}");
}

/// Each block is 12 seconds after the one before.
#[test]
fn a_time_is_as_many_blocks_as_it_took() {
    let (_, engine) = chain(200);
    let of = |seconds, to| {
        let asked = LogsAsked {
            what: vec![ONE.to_string()],
            blocks: BlocksAsked {
                last: Some(Last::Seconds(seconds)),
                to,
                ..BlocksAsked::default()
            },
            ..LogsAsked::default()
        };
        let blocks = ask(&engine, &asked).blocks;
        (blocks.from, blocks.to, blocks.seconds)
    };
    assert_eq!(of(600, None), (149, 199, Some(600)));
    assert_eq!(of(11, None), (199, 199, Some(0)));
    assert_eq!(of(60, Some(BlockAt::Back(99))), (95, 100, Some(60)));
    assert_eq!(of(1 << 40, None), (0, 199, Some(199 * 12)));
}

/// A token of these decimals.
fn token(decimals: u8) -> Contract {
    Contract::token(b"one", decimals)
}

/// The transfers of a token between two blocks, and what is noted of them.
fn moved(engine: &Engine, from: u64, to: u64, form: LogsForm) -> (LogsCard, Vec<String>) {
    let at = |it: u64| Some(BlockAt::from(BlockRef::Number(it)));
    let asked = LogsAsked {
        what: vec![ONE.to_string(), "Transfer".into()],
        blocks: BlocksAsked {
            last: None,
            from: at(from),
            to: at(to),
        },
        form,
        ..LogsAsked::default()
    };
    let answer = engine.logs(&asked, None, &newest(&NoHandles)).unwrap();
    let notes = answer.trust.notes.clone();
    (card(answer), notes)
}

/// The value of the one transfer among some, as it is read.
fn value(card: LogsCard) -> Option<String> {
    let [event] = &events(card)[..] else {
        panic!("one event");
    };
    match &event.fields.as_ref().unwrap()[2].reading {
        Some(Reading::Amount(amount)) => Some(amount.scaled()),
        _ => None,
    }
}

/// A token can say other decimals from one block to the next. An old amount is
/// in the decimals of its own time.
#[test]
fn an_old_amount_has_the_decimals_that_its_token_had_then() {
    let (chain, engine) = chain(2);
    emit(&chain, 1, &[transfer(ONE, ALICE, BOB, 5_000_000)]);
    chain.next([(ONE, token(2))]);
    emit(&chain, 2, &[transfer(ONE, ALICE, BOB, 700)]);
    // The newest first, so that what is kept of the token is of block 2.
    for (block, scaled) in [(2, "7"), (1, "5"), (2, "7")] {
        let (card, _) = moved(&engine, block, block, LogsForm::Events);
        // Block 2 is the one that changed it, so it has no one unit.
        let expected = (block == 1).then(|| scaled.to_owned());
        assert_eq!(value(card), expected, "block {block}");
    }
    chain.next([]);
    emit(&chain, 3, &[transfer(ONE, ALICE, BOB, 800)]);
    let (card, notes) = moved(&engine, 3, 3, LogsForm::Events);
    assert_eq!((value(card).as_deref(), &notes[..]), (Some("8"), &[][..]));
}

/// What was moved before and after is no sum in either unit, and a note says so.
#[test]
fn amounts_have_no_sum_when_the_decimals_changed_among_them() {
    let (chain, engine) = chain(2);
    emit(&chain, 1, &[transfer(ONE, ALICE, BOB, 5_000_000)]);
    chain.next([(ONE, token(2))]);
    emit(&chain, 2, &[transfer(ONE, ALICE, BOB, 700)]);
    let has_note = |notes: &[String]| notes.iter().any(|it| it.contains("changed its decimals"));

    let (card, notes) = moved(&engine, 1, 2, by(&["from"]));
    let (found, _) = groups(card);
    assert_eq!((found[0].count, found[0].sums.len()), (2, 0));
    assert!(has_note(&notes), "{notes:?}");

    let (card, notes) = moved(&engine, 1, 2, LogsForm::Net);
    let Money::Raw { raw, .. } = &flows(card)[0].gained[0].net else {
        panic!("a number of no unit");
    };
    assert_eq!(raw.to::<u64>(), 5_000_700);
    assert!(has_note(&notes), "{notes:?}");
}

/// What a sum of these is, by group and as what moved. None for a number of no
/// unit.
fn sums(engine: &Engine, from: u64, to: u64) -> ([Option<String>; 2], Vec<String>) {
    let (card, mut notes) = moved(engine, from, to, by(&["event"]));
    let (found, _) = groups(card);
    let of_group = found[0].sums.first().map(|(_, sum)| sum.scaled());
    let (card, more) = moved(engine, from, to, LogsForm::Net);
    let of_net = match &flows(card)[0].gained[0].net {
        Money::Amount(amount) => Some(amount.scaled()),
        _ => None,
    };
    notes.extend(more);
    ([of_group, of_net], notes)
}

/// The two ends of a range say nothing of what is between them, and the end of
/// a block nothing of what it was before.
#[test]
fn decimals_that_changed_and_changed_back_fit_no_sum() {
    let (chain, engine) = chain(2);
    emit(&chain, 1, &[transfer(ONE, ALICE, BOB, 5_000_000)]);
    chain.next([(ONE, token(2))]);
    emit(&chain, 2, &[transfer(ONE, ALICE, BOB, 700)]);
    chain.next([(ONE, token(6))]);
    chain.next([]);
    emit(&chain, 4, &[transfer(ONE, ALICE, BOB, 2_000_000)]);
    let has_note = |notes: &[String]| notes.iter().any(|it| it.contains("changed its decimals"));
    for (from, to) in [(1, 4), (1, 3), (2, 4), (0, 4)] {
        let (sums, notes) = sums(&engine, from, to);
        assert_eq!(sums, [None, None], "{from} to {to}");
        assert!(has_note(&notes), "{notes:?}");
    }
    // One of them alone is scaled by no other decimals than its own.
    for (block, expected) in [(1, Some("5")), (2, None), (4, Some("2"))] {
        let (card, _) = moved(&engine, block, 3.max(block), LogsForm::Events);
        let read = events(card).into_iter().last().unwrap();
        let shown = match &read.fields.unwrap()[2].reading {
            Some(Reading::Amount(amount)) => Some(amount.scaled()),
            _ => None,
        };
        // From block 1 on there is the one of block 2 too.
        let expected = expected.filter(|_| block != 1);
        assert_eq!(shown.as_deref(), expected, "block {block}");
    }

    // It was another one only until the block in which this moved.
    chain.next([(ONE, token(2))]);
    chain.next([(ONE, token(6))]);
    emit(&chain, 6, &[transfer(ONE, ALICE, BOB, 700)]);
    let (sums, notes) = sums(&engine, 4, 6);
    assert_eq!(sums, [None, None]);
    assert!(has_note(&notes), "{notes:?}");
}

/// Nothing is before the first block, and it can have events as any other.
#[test]
fn the_first_block_counts_as_any_other() {
    let (chain, engine) = chain(1);
    emit(&chain, 0, &[transfer(ONE, ALICE, BOB, 5_000_000)]);
    chain.next([]);
    emit(&chain, 1, &[transfer(ONE, ALICE, BOB, 2_000_000)]);
    let seven = || Some("7".to_owned());
    assert_eq!(sums(&engine, 0, 1), ([seven(), seven()], Vec::new()));
    chain.next([(ONE, token(2))]);
    emit(&chain, 2, &[transfer(ONE, ALICE, BOB, 700)]);
    let (sums, notes) = sums(&engine, 0, 2);
    assert_eq!(sums, [None, None]);
    assert!(notes[0].contains("changed its decimals"), "{notes:?}");
}

/// The tokens of a pool are known only once it was asked for them, and they
/// are held to the blocks of its events all the same.
#[test]
fn a_token_of_a_pool_is_held_to_the_blocks_of_the_pool() {
    const POOL: Address = address!("00000000000000000000000000000000000000a4");
    let (chain, engine) = chain(1);
    let pool = Contract::new(b"pool")
        .gives("token0()", ONE)
        .gives("token1()", TWO);
    chain.next([(POOL, pool)]);
    let swap = |amount: u64| {
        use alloy_sol_types::SolValue;
        let topic = keccak256("Swap(address,address,int256,int256,uint160,uint128,int24)");
        let word = |it: u64| U256::from(it);
        let data = (word(amount), word(amount), word(1 << 40), word(1), word(1)).abi_encode();
        let topics = vec![topic, ALICE.into_word(), BOB.into_word()];
        (POOL, topics, data)
    };
    emit(&chain, 1, &[swap(5_000_000)]);
    chain.next([(ONE, token(2))]);
    emit(&chain, 2, &[swap(700)]);
    chain.next([(ONE, token(6))]);
    let at = |it: u64| Some(BlockAt::from(BlockRef::Number(it)));
    // The second time the engine knows whom to ask from the start.
    for _ in 0..2 {
        for (to, fields) in [(3, &["amount1"][..]), (1, &["amount0", "amount1"])] {
            let asked = LogsAsked {
                what: vec![POOL.to_string()],
                blocks: BlocksAsked {
                    last: None,
                    from: at(1),
                    to: at(to),
                },
                form: by(&["event"]),
                ..LogsAsked::default()
            };
            let (found, _) = groups(ask(&engine, &asked));
            let sums: Vec<&str> = found[0].sums.iter().map(|it| it.0.as_str()).collect();
            assert_eq!(sums, fields, "up to {to}");
        }
    }
}

/// A pair is a token too. What it says of itself in one event stands for none
/// of the tokens that it names in another one, in whatever order they come.
#[test]
fn a_pair_that_is_a_token_too_is_held_to_the_tokens_it_names() {
    use alloy_sol_types::SolValue;
    const PAIR: Address = address!("00000000000000000000000000000000000000a5");
    let (chain, engine) = chain(1);
    let pair = Contract::token(b"pair", 18)
        .gives("token0()", ONE)
        .gives("token1()", TWO);
    chain.next([(PAIR, pair)]);
    let swap = |amount: u64| {
        let topic = keccak256("Swap(address,uint256,uint256,uint256,uint256,address)");
        let data = [amount, 3, 0, 0].map(U256::from).abi_encode();
        (PAIR, vec![topic, ALICE.into_word(), BOB.into_word()], data)
    };
    let minted = || transfer(PAIR, ALICE, BOB, 9);
    emit(&chain, 1, &[minted(), swap(5_000_000)]);
    chain.next([(ONE, token(2))]);
    emit(&chain, 2, &[minted(), swap(700)]);
    chain.next([(ONE, token(6))]);
    emit(&chain, 3, &[swap(1_000_000), minted()]);
    let at = |it: u64| Some(BlockAt::from(BlockRef::Number(it)));
    let ask_for = |to, form| LogsAsked {
        what: vec![PAIR.to_string()],
        blocks: BlocksAsked {
            last: None,
            from: at(1),
            to: at(to),
        },
        form,
        ..LogsAsked::default()
    };
    // The second time the engine knows whom to ask from the start.
    for _ in 0..2 {
        for (to, of_one) in [(3, None), (1, Some("5"))] {
            let (found, _) = groups(ask(&engine, &ask_for(to, by(&["contract"]))));
            let sum = |name: &str| {
                let mut sums = found[0].sums.iter().filter(|it| it.0 == name);
                let sum = sums.next().map(|it| (it.1.scaled(), it.1.token.address));
                assert_eq!(sums.next().map(|it| &it.0), None);
                sum
            };
            let of_one = of_one.map(|it| (it.to_owned(), ONE));
            assert_eq!(sum("amount0In"), of_one, "up to {to}");
            // These two are in one place of their events, and are no sum.
            let (nine, three) = (9 * to, 3 * to);
            assert_eq!(sum("value"), Some((format!("0.{nine:018}"), PAIR)));
            assert_eq!(sum("amount1In"), Some((format!("0.{three:018}"), TWO)));

            let listed = events(ask(&engine, &ask_for(to, LogsForm::Events)));
            let swaps = listed
                .iter()
                .filter(|it| it.name.as_deref() == Some("Swap"));
            for swap in swaps {
                let field = &swap.fields.as_ref().unwrap()[1];
                assert_eq!(field.reading.is_some(), to == 1, "{field:?}");
            }
        }
    }
}

/// Two events can be about one token, and then they are one sum. It is held to
/// the blocks of both, though one log of it is all that is looked at.
#[test]
fn two_events_of_one_token_are_held_to_the_blocks_of_both() {
    const WETH: Address = address!("c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2");
    let (chain, engine) = chain(1);
    chain.next([(WETH, token(6))]);
    let wad = |event: &str, amount: u64| {
        let topics = vec![keccak256(event), ALICE.into_word()];
        (WETH, topics, U256::from(amount).to_be_bytes_vec())
    };
    let (put, took) = ("Deposit(address,uint256)", "Withdrawal(address,uint256)");
    emit(&chain, 1, &[wad(put, 5_000_000), wad(took, 1_000_000)]);
    chain.next([(WETH, token(2))]);
    emit(&chain, 2, &[wad(took, 700)]);
    chain.next([(WETH, token(6))]);
    emit(&chain, 3, &[wad(put, 1_000_000)]);
    let at = |it: u64| Some(BlockAt::from(BlockRef::Number(it)));
    for (to, expected) in [(1, Some("6")), (3, None)] {
        let asked = LogsAsked {
            what: vec![WETH.to_string()],
            blocks: BlocksAsked {
                last: None,
                from: at(1),
                to: at(to),
            },
            form: by(&["contract"]),
            ..LogsAsked::default()
        };
        let (found, _) = groups(ask(&engine, &asked));
        let sums = found[0].sums.iter().map(|it| it.1.scaled());
        let sums: Vec<String> = sums.collect();
        assert_eq!(sums.first().map(String::as_str), expected, "up to {to}");
    }
}

/// A block whose state is gone could have had other decimals, so nothing is
/// scaled as if it had not.
#[test]
fn a_block_that_nobody_knows_the_decimals_of_leaves_whole_numbers() {
    let (chain, engine) = chain(6);
    emit(&chain, 1, &[transfer(ONE, ALICE, BOB, 5_000_000)]);
    emit(&chain, 4, &[transfer(ONE, ALICE, BOB, 2_000_000)]);
    chain.pruned.store(3, Ordering::Relaxed);
    let (gone, notes) = sums(&engine, 1, 5);
    assert_eq!(gone, [None, None]);
    let is_it = |it: &String| it.contains("no state of some of these blocks");
    assert!(notes.iter().any(is_it), "{notes:?}");
    // What the node still has is enough for the newer ones.
    let two = || Some("2".to_owned());
    assert_eq!(sums(&engine, 2, 5), ([two(), two()], Vec::new()));
}

/// The same chain, kept by somebody who has all of its state.
struct Archive(Arc<Chain>);

impl ChainRpc for Archive {
    fn name(&self) -> String {
        "https://archive.example".into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.0.send(calls)
    }
}

/// What an archive said of a token goes into the next answer only with its
/// name. So the second time says the same as the first.
#[test]
fn decimals_that_an_archive_said_are_never_given_without_its_name() {
    let (own, _) = chain(6);
    let (whole, _) = chain(6);
    for chain in [&own, &whole] {
        emit(chain, 1, &[transfer(ONE, ALICE, BOB, 5_000_000)]);
    }
    own.pruned.store(4, Ordering::Relaxed);
    own.takes_no_hash.store(true, Ordering::Relaxed);
    let rpc = Rpc::new(own, None).with_archives(vec![Arc::new(Archive(whole))]);
    let engine = engine_with(ChainId(1), rpc);
    let at = |it: u64| Some(BlockAt::from(BlockRef::Number(it)));
    let asked = LogsAsked {
        blocks: BlocksAsked {
            last: None,
            from: at(1),
            to: at(5),
        },
        ..with(&[&ONE.to_string(), "Transfer"], &[])
    };
    for time in ["first", "second"] {
        let answer = engine.logs(&asked, None, &newest(&NoHandles)).unwrap();
        let named: Vec<(String, bool)> = (answer.trust.archives.iter())
            .map(|it| (it.node.clone(), it.answered))
            .collect();
        assert_eq!(
            named,
            [("https://archive.example".to_owned(), true)],
            "{time}"
        );
        assert_eq!(value(card(answer)).as_deref(), Some("5"), "{time}");
    }
}

/// A node whose answer about what came to an account is of another chain than
/// the one about what it sent.
struct OfTwoChains(Arc<Chain>);

impl ChainRpc for OfTwoChains {
    fn name(&self) -> String {
        self.0.name()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        let said = self.0.send(calls).into_iter().zip(calls);
        let one = |(said, call): (Result<Box<RawValue>, RpcError>, &RpcCall)| {
            let of_sender = call.params[0].get("topics").and_then(|it| it.get(1));
            if call.method != "eth_getLogs" || of_sender.is_none_or(|it| !it.is_null()) {
                return said;
            }
            let mut logs: Vec<serde_json::Value> = serde_json::from_str(said?.get()).unwrap();
            for log in &mut logs {
                log["data"] = json!(B256::with_last_byte(9));
            }
            Ok(to_raw_value(&logs).unwrap())
        };
        said.map(one).collect()
    }
}

/// Each way that an account can be named is a filter of its own. When two of
/// them find another log in one place, neither is the one to take.
#[test]
fn filters_that_contradict_each_other_are_no_answer() {
    let (chain, engine) = chain(2);
    emit(&chain, 1, &[transfer(ONE, BOB, BOB, 5)]);
    let bob = BOB.to_string();
    let asked = LogsAsked {
        involving: Some(bob.clone()),
        ..with(&[&ONE.to_string(), "Transfer"], &[])
    };
    let tail = TailAsked {
        targets: vec![bob],
        blocks: BlocksAsked {
            last: Some(Last::Blocks(2)),
            ..BlocksAsked::default()
        },
        since: None,
    };
    assert_eq!(ask(&engine, &asked).count, 1);
    engine.tail(&tail, &newest(&NoHandles)).unwrap();

    let engine = engine_over(Arc::new(OfTwoChains(chain)));
    for said in [
        engine.logs(&asked, None, &newest(&NoHandles)),
        engine.tail(&tail, &newest(&NoHandles)),
    ] {
        let why = said.unwrap_err().to_string();
        assert!(why.contains("ask again"), "{why}");
    }
}

/// A node need not have old state, and it still has what was emitted. Then no
/// amount is scaled by what the token says today.
#[test]
fn without_its_state_an_old_block_still_has_its_events() {
    let (chain, engine) = chain(6);
    emit(&chain, 1, &[transfer(ONE, ALICE, BOB, 5_000_000)]);
    chain.pruned.store(4, Ordering::Relaxed);
    let (card, notes) = moved(&engine, 1, 2, LogsForm::Events);
    assert_eq!(value(card), None);
    let is_it = |it: &String| it.contains("no state of block 2 any more");
    assert!(notes.iter().any(is_it), "{notes:?}");
}

/// A token can say that it moved more than there can be of anything, and what
/// goes there and back is nothing still.
#[test]
fn a_sum_of_the_largest_numbers_is_exact() {
    let (chain, engine) = chain(2);
    let of = |from, to, value: U256| {
        let (token, topics, _) = transfer(ONE, from, to, 0);
        (token, topics, value.to_be_bytes_vec())
    };
    let logs = [
        of(ALICE, BOB, U256::MAX),
        of(BOB, ALICE, U256::MAX),
        of(ALICE, BOB, U256::ONE),
    ];
    emit(&chain, 1, &logs);
    let flow = flows(moved(&engine, 1, 1, LogsForm::Net).0).remove(0);
    assert_eq!(flow.accounts, 2);
    assert_eq!(signed(&flow.gained[0].net), 1);
    assert_eq!(signed(&flow.lost[0].net), -1);

    // More than a number on a chain can hold, and none of it is lost.
    let (found, _) = groups(moved(&engine, 1, 1, by(&["event"])).0);
    let sum = found[0].sums[0].1.raw;
    assert_eq!(sum, (U512::ONE << 257_usize) - U512::ONE);
}

/// The oldest blocks go whole, and the answer says from where on it has all.
#[test]
fn too_many_logs_are_cut_at_a_block() {
    let (chain, engine) = chain(4);
    let many = vec![transfer(ONE, ALICE, BOB, 1); MOST_EVENTS / 2];
    emit(&chain, 1, &many[..10]);
    emit(&chain, 2, &many);
    emit(&chain, 3, &many[1..]);
    let one = ONE.to_string();
    let asked = logs(&[&one, "Transfer"], 4, LogsForm::Net, 5);
    let answer = ask(&engine, &asked);
    assert_eq!(answer.count, MOST_EVENTS - 1);
    assert_eq!((answer.blocks.from, answer.blocks.asked), (2, Some(0)));
    let gained = signed(&flows(answer)[0].gained[0].net);
    assert_eq!(gained, MOST_EVENTS as i128 - 1);
}

/// One block can have too many by itself. It is still in the range, and a note
/// says what is left out of it.
#[test]
fn a_block_with_too_many_logs_is_cut_and_says_so() {
    let (chain, engine) = chain(4);
    let many = vec![transfer(ONE, ALICE, BOB, 1); MOST_EVENTS + 7];
    emit(&chain, 1, &many[..10]);
    emit(&chain, 2, &many);
    let one = ONE.to_string();
    let asked = logs(&[&one, "Transfer"], 4, LogsForm::Net, 5);
    let answer = engine.logs(&asked, None, &newest(&NoHandles)).unwrap();
    let notes = answer.trust.notes.join("; ");
    assert!(notes.contains("block 2 alone has 7 events more"), "{notes}");
    let card = card(answer);
    assert_eq!(card.count, MOST_EVENTS);
    assert_eq!((card.blocks.from, card.blocks.to), (2, 3));
}

/// A session where `@e1` is one event.
struct OneEvent {
    block: B256,
    transaction: B256,
    index: u64,
}

impl Handles for OneEvent {
    fn resolve(&self, _: &str) -> Result<Meant, HandleError> {
        Ok(Meant::Event {
            block: self.block,
            transaction: self.transaction,
            index: self.index,
        })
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

/// The handle of an event leads back to it, however many others are around it.
#[test]
fn an_event_is_looked_at_by_its_handle() {
    let (chain, engine) = chain(2);
    emit(&chain, 1, &[noted(3, "other", CAROL)]);
    let hash = emit(
        &chain,
        1,
        &[transfer(ONE, ALICE, BOB, 5), noted(1, "x", BOB)],
    );
    let asked = with(&[&THING.to_string(), "Noted"], &[("which", "1")]);
    let one = events(ask(&engine, &asked)).remove(0);
    assert_eq!((one.transaction, one.index), (hash, 2));
    let handle = Target::read("@e1").unwrap();
    let show = |index| {
        let session = OneEvent {
            block: one.block_hash,
            transaction: hash,
            index,
        };
        engine.show(&handle, &newest(&session))
    };
    let Data::Event(found) = show(one.index).unwrap().data else {
        panic!()
    };
    assert_eq!(*found, one);
    // The log before it is of the same block and of another transaction.
    for other in [0, 7] {
        assert!(show(other).is_err(), "{other}");
    }

    // The transaction is in another block since, and its event is another one.
    chain.change(hash, |transaction, receipt| {
        let other = json!(B256::repeat_byte(9));
        transaction["blockHash"] = other.clone();
        for log in receipt["logs"].as_array_mut().unwrap() {
            log["blockHash"] = other.clone();
        }
        receipt["blockHash"] = other;
    });
    let gone = show(one.index).unwrap_err();
    assert!(
        matches!(gone, QueryError::Handle(HandleError::Gone(_))),
        "{gone}"
    );
}

/// A small chain on which Alice is a wallet that runs the code of a contract.
fn with_a_delegate(chain: &Chain) {
    let code = [&[0xef, 0x01, 0x00][..], THING.as_slice()].concat();
    chain.next([(ALICE, Contract::new(&code))]);
}

/// The code that a wallet runs emits by the address of the wallet. So the event
/// has the name that the code gives it, in a list and in its transaction.
#[test]
fn an_event_of_a_wallet_is_read_by_the_code_it_runs() {
    let (chain, engine) = chain(1);
    with_a_delegate(&chain);
    let (_, topics, data) = noted(7, "hello", BOB);
    let hash = chain.emit(1, BOB, ALICE, &[(ALICE, topics, data)]);
    let asked = with(&[&ALICE.to_string(), "Noted"], &[("which", "7")]);
    let listed = events(ask(&engine, &asked)).remove(0);
    let Data::Transaction(card) = questions::show(&engine, &hash.to_string()).unwrap().data else {
        panic!()
    };
    for event in [&listed, &card.events[0]] {
        assert_eq!(event.name.as_deref(), Some("Noted"), "{event:?}");
        assert_eq!(event.fields.as_ref().unwrap().len(), 3, "{event:?}");
    }

    // A wallet that runs nothing emits nothing.
    let refused = wrong(&engine, &with(&[&BOB.to_string(), "Noted"], &[]));
    assert!(refused.contains("there is no contract at"), "{refused}");
}

/// The code of a delegate runs in the storage of the wallet. So a proxy that
/// looks up whose code to run finds there what the wallet has, and not what the
/// proxy has of its own. One with the address in its code runs that anywhere.
#[test]
fn a_wallet_does_not_run_what_its_delegate_has_in_its_own_storage() {
    const PROXY: Address = address!("0000000000000000000000000000000000009999");
    let slot = U256::from_be_bytes(keccak256("eip1967.proxy.implementation").0) - U256::ONE;
    let by_slot = Contract::new(b"proxy").slot(slot.into(), THING);
    let minimal = [
        &hex!("363d3d373d3d3d363d73")[..],
        THING.as_slice(),
        &hex!("5af43d82803e903d91602b57fd5bf3"),
    ];
    let in_code = Contract::new(&minimal.concat());
    for (proxy, of_wallet) in [(by_slot, None), (in_code, Some("Noted"))] {
        let (chain, engine) = chain(1);
        let code = [&[0xef, 0x01, 0x00][..], PROXY.as_slice()].concat();
        chain.next([(ALICE, Contract::new(&code)), (PROXY, proxy)]);
        for (emitter, name) in [(ALICE, of_wallet), (PROXY, Some("Noted"))] {
            let (_, topics, data) = noted(7, "hello", BOB);
            let hash = chain.emit(1, BOB, emitter, &[(emitter, topics, data)]);
            let shown = questions::show(&engine, &hash.to_string()).unwrap();
            let Data::Transaction(card) = shown.data else {
                panic!()
            };
            assert_eq!(card.events[0].name.as_deref(), name, "{emitter}");
        }
    }
}

/// A question can give a wallet other code than it has. Then that is what runs,
/// and the contract it delegates to has no word in what is called.
#[test]
fn a_wallet_with_other_code_is_not_read_by_its_delegate() {
    let (chain, _) = chain(1);
    with_a_delegate(&chain);
    // A chain whose rules only its own node has, so that it alone runs this.
    let engine = engine_of(ChainId(8453), chain);
    let poke = [&keccak256("poke(uint256)")[..4], &[0; 32]].concat();
    let poke = Bytes::from(poke);
    // The first one is why the contract is known at all.
    let lines = format!("--to {THING} --data {poke}\n--to {ALICE} --data {poke}");
    let named = |overrides: &[&str]| {
        let asked = questions::sim(&lines, &BOB.to_string(), overrides);
        let answer = engine.sim(&asked, None, &newest(&NoHandles)).unwrap();
        let Data::Simulation(card) = answer.data else {
            panic!()
        };
        let [of_contract, of_wallet] = &card.transactions[..] else {
            panic!()
        };
        let name = |it: &TriedCard| {
            let function = it.call.as_ref().unwrap().function.as_ref();
            function.map(|it| it.name.clone())
        };
        (name(of_contract), name(of_wallet))
    };
    let poke = || Some("poke".to_owned());
    assert_eq!(named(&[]), (poke(), poke()));
    let other = format!("code:{ALICE}=0x00");
    assert_eq!(named(&[&other]), (poke(), None));
}

/// A made-up node that takes one block at a time. Of the logs that name an
/// account in one place it gives those of the newest blocks, and then it is
/// asked too often.
struct SoonBusy {
    chain: Arc<Chain>,
    /// In which topic.
    place: usize,
    /// The first block that it gives them of.
    from: u64,
}

impl ChainRpc for SoonBusy {
    fn name(&self) -> String {
        self.chain.name()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        let refused = |code, message: &str| {
            Err(RpcError::Refused {
                code,
                message: message.into(),
                data: None,
                status: None,
            })
        };
        let number =
            |it: &serde_json::Value| u64::from_str_radix(&it.as_str().unwrap()[2..], 16).unwrap();
        let said = self.chain.send(calls).into_iter().zip(calls);
        let one = |(said, call): (Result<Box<RawValue>, RpcError>, &RpcCall)| {
            if call.method != "eth_getLogs" {
                return said;
            }
            let filter = &call.params[0];
            let (from, to) = (number(&filter["fromBlock"]), number(&filter["toBlock"]));
            let names_it = !filter["topics"][self.place].is_null();
            match (from == to, names_it && from < self.from) {
                (false, _) => refused(-32701, "Please specify an address in your request"),
                (true, true) => refused(-32005, "Rate limit exceeded."),
                (true, false) => said,
            }
        };
        said.map(one).collect()
    }
}

/// Two filters got as far as one another: the node was asked too often for one,
/// and the other had as many as an answer holds. What stopped the first is
/// said, whichever of them was asked first.
#[test]
fn what_stopped_one_filter_is_not_lost_to_the_other() {
    for (place, from, to) in [(1, BOB, ALICE), (2, ALICE, BOB)] {
        let (chain, _) = chain(4);
        // All of them are of the filter that is never refused.
        emit(&chain, 2, &vec![transfer(ONE, from, to, 1); MOST_EVENTS]);
        emit(&chain, 3, &[transfer(ONE, from, to, 1)]);
        let engine = engine_over(Arc::new(SoonBusy {
            chain,
            place,
            from: 3,
        }));
        let asked = LogsAsked {
            involving: Some(ALICE.to_string()),
            ..logs(&["Transfer"], 4, LogsForm::Net, 5)
        };
        let card = ask(&engine, &asked);
        assert_eq!((card.blocks.from, card.count), (3, 1), "{place}");
        let stopped = card.stopped.unwrap_or_default();
        assert!(stopped.contains("too often"), "{place}: {stopped}");
    }
}

/// What is known of a contract need not have every event that it emits. So who
/// names no event is told of all that name the account.
#[test]
fn an_account_is_found_in_an_event_that_no_abi_has() {
    let (chain, engine) = chain(2);
    let topic = keccak256("Unheard(address,address)");
    let of = |topics: Vec<B256>| (THING, [vec![topic], topics].concat(), Vec::new());
    let (alice, bob, carol) = (ALICE.into_word(), BOB.into_word(), CAROL.into_word());
    let logs_of_it = [
        of(vec![alice]),
        of(vec![carol, alice]),
        of(vec![carol, bob, alice]),
        of(vec![carol, bob]),
    ];
    emit(&chain, 1, &logs_of_it);
    let asked = LogsAsked {
        involving: Some(ALICE.to_string()),
        ..logs(&[&THING.to_string()], 1, LogsForm::Events, 10)
    };
    let mut found = events(ask(&engine, &asked));
    found.sort_by_key(|it| it.index);
    let places: Vec<u64> = found.iter().map(|it| it.index).collect();
    assert_eq!(places, [0, 1, 2]);
}
