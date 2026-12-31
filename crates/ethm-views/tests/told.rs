//! Transactions tried on state that a node says, over a node of two contracts.
//! One hands on what it is called with, and the other writes one place of a
//! mapping and reverts when it is called with anything.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use alloy_primitives::{Address, B256, Bytes, U256, address, bytes, hex, keccak256};
use ethm_core::{LayoutSet, ValueGrade, prepare};
use ethm_providers::{
    AccessEntry, ChainRpc, GasPrice, MAINNET, NextBlock, Pinned, Rpc, RpcCall, RpcError,
    StateOverrides, Unsent,
};
use ethm_views::{
    Basis, BlockEnv, FrameKind, NotSent, Outcome, Simulation, SlotWrite, ToldState, simulate,
};
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};

const SENDER: Address = address!("00000000000000000000000000000000000a11ce");
const OUTER: Address = address!("0000000000000000000000000000000000000a00");
const INNER: Address = address!("0000000000000000000000000000000000000b00");
const AT: Pinned = Pinned {
    number: 26_000_000,
    hash: B256::repeat_byte(7),
};

/// `balances[msg.sender] = 42; if (msg.data.length > 0) revert(0xaabbccdd);`
const WRITES: &str = "335f525f602052602a60405f205536601357005b63aabbccdd60e01b5f5260045ffd";

/// Calls `INNER` with what it is called with, and hands on a revert.
fn hands_on() -> Vec<u8> {
    let code = format!(
        "365f5f375f5f365f5f73{}5af1602a573d5f5f3e3d5ffd5b00",
        hex::encode(INNER)
    );
    hex::decode(code).unwrap()
}

/// What the node says a transaction reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hint {
    /// All of it.
    Right,
    /// Places that nothing reads, and none of those that something does.
    Wrong,
    /// It does not have the method.
    Missing,
}

struct Node {
    codes: BTreeMap<Address, Bytes>,
    slots: BTreeMap<(Address, U256), U256>,
    hint: Hint,
    asked: Mutex<Vec<Vec<RpcCall>>>,
}

impl Node {
    fn new(hint: Hint) -> Arc<Self> {
        Arc::new(Self {
            codes: [
                (OUTER, hands_on().into()),
                (INNER, hex::decode(WRITES).unwrap().into()),
            ]
            .into(),
            slots: BTreeMap::new(),
            hint,
            asked: Mutex::default(),
        })
    }

    fn answer(&self, call: &RpcCall) -> Result<Value, RpcError> {
        let account = || serde_json::from_value::<Address>(call.params[0].clone()).unwrap();
        Ok(match call.method {
            "eth_getBlockByHash" => json!({
                "number": format!("{:#x}", AT.number), "hash": AT.hash,
                "parentHash": B256::repeat_byte(6), "timestamp": "0x6a000000",
                "miner": Address::ZERO, "gasLimit": "0x1c9c380",
            }),
            "eth_getBalance" if account() == SENDER => json!("0x64"),
            "eth_getBalance" | "eth_getTransactionCount" => json!("0x0"),
            "eth_getCode" => json!(self.codes.get(&account()).cloned().unwrap_or_default()),
            "eth_getStorageAt" => {
                let slot: B256 = serde_json::from_value(call.params[1].clone()).unwrap();
                let held = self.slots.get(&(account(), slot.into()));
                json!(B256::from(held.copied().unwrap_or_default()))
            }
            "eth_createAccessList" => {
                let place = match self.hint {
                    Hint::Right => json!({ "address": INNER,
                        "storageKeys": [B256::from(place_of(OUTER)), B256::from(place_of(SENDER))] }),
                    Hint::Wrong => json!({ "address": Address::repeat_byte(9),
                        "storageKeys": [B256::repeat_byte(3)] }),
                    Hint::Missing => {
                        return Err(RpcError::Refused {
                            code: -32601,
                            message: "the method does not exist".into(),
                            data: None,
                            status: None,
                        });
                    }
                };
                json!({ "accessList": [place], "gasUsed": "0x5208" })
            }
            other => panic!("{other} is not asked here"),
        })
    }
}

impl ChainRpc for Node {
    fn name(&self) -> String {
        "https://node.example".into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.asked.lock().unwrap().push(calls.to_vec());
        let one = |call| Ok(to_raw_value(&self.answer(call)?).unwrap());
        calls.iter().map(one).collect()
    }
}

/// Where `balances` keeps what an account has.
fn place_of(account: Address) -> U256 {
    keccak256([account.into_word(), B256::ZERO].concat()).into()
}

fn send(to: Address, value: u64, data: &[u8]) -> Unsent {
    Unsent {
        from: SENDER,
        to: Some(to),
        value: U256::from(value),
        data: Bytes::copy_from_slice(data),
        gas: Some(1_000_000),
        ..Unsent::default()
    }
}

fn run(node: &Arc<Node>, overrides: &StateOverrides, all: &[Unsent]) -> Simulation {
    let state = ToldState::new(Rpc::new(node.clone(), None), AT);
    let next = NextBlock::after(AT.number, 1_778_384_896, 36_000_000, Address::ZERO);
    let env = BlockEnv::told_after(&MAINNET, AT, next).unwrap();
    simulate(Basis::Told(&state), &env, overrides, all).unwrap()
}

fn as_it_is() -> StateOverrides {
    StateOverrides::default()
}

#[test]
fn a_run_says_what_it_writes_and_where_the_place_comes_from() {
    let sent = [send(OUTER, 0, &[])];
    let ran = run(&Node::new(Hint::Right), &as_it_is(), &sent);
    assert_eq!(ran.stopped, None);
    let [one] = &ran.runs[..] else {
        panic!("{:?}", ran.runs)
    };
    assert_eq!(one.outcome, Outcome::Returned(Bytes::new()));
    let write = SlotWrite {
        account: INNER,
        slot: place_of(OUTER),
        before: U256::ZERO,
        after: U256::from(42),
    };
    assert_eq!(one.writes, [write]);
    assert!(one.path.is_empty(), "nothing failed");

    // What it hashed gives the slot a place, as it does for a block.
    let (input, hints, prestate) = ran.decodable(1, &sent);
    let layouts = LayoutSet::empty();
    let facts = prepare(&input, &layouts, &hints).decode(&prestate).facts;
    let path = facts[0].storage().unwrap().path.as_ref();
    assert!(path.is_some_and(|it| it.has_hash_step()), "{facts:?}");
}

#[test]
fn a_revert_has_the_calls_down_to_the_one_that_failed() {
    let ran = run(
        &Node::new(Hint::Right),
        &as_it_is(),
        &[send(OUTER, 0, &[1])],
    );
    let one = &ran.runs[0];
    let said = Outcome::Reverted(bytes!("aabbccdd"));
    assert_eq!(one.outcome, said);
    assert_eq!(one.writes, [], "a revert leaves nothing");
    let path: Vec<_> = one
        .path
        .iter()
        .map(|it| (it.kind, it.from, it.to, it.outcome.clone()))
        .collect();
    assert_eq!(
        path,
        [
            (FrameKind::Call, SENDER, Some(OUTER), said.clone()),
            (FrameKind::Call, OUTER, Some(INNER), said),
        ]
    );
}

/// ADR 0018. What a node expects a run to read says what to ask for first. If
/// it is wrong the run takes longer, and gives the same.
#[test]
fn a_hint_changes_how_long_it_takes_and_nothing_else() {
    let sent = [send(OUTER, 0, &[]), send(INNER, 1, &[])];
    let of = |hint| {
        let node = Node::new(hint);
        let ran = run(&node, &as_it_is(), &sent);
        let trips = node.asked.lock().unwrap().len();
        (ran.runs, trips)
    };
    let (right, few) = of(Hint::Right);
    assert_eq!(few, 2, "one for the hint, and one for all that is read");
    for hint in [Hint::Wrong, Hint::Missing] {
        let (other, more) = of(hint);
        assert_eq!(other, right);
        assert!(more > few, "{more} round trips, and {few} with a hint");
    }
}

#[test]
fn what_a_node_says_is_never_graded_as_proven() {
    let ran = run(&Node::new(Hint::Right), &as_it_is(), &[send(OUTER, 0, &[])]);
    assert_eq!(ran.grade, ValueGrade::Unverified);
}

#[test]
fn each_transaction_runs_on_what_those_before_it_left() {
    let twice = [send(OUTER, 0, &[]), send(OUTER, 0, &[])];
    let ran = run(&Node::new(Hint::Right), &as_it_is(), &twice);
    let writes: Vec<usize> = ran.runs.iter().map(|it| it.writes.len()).collect();
    assert_eq!(writes, [1, 0], "the second finds the value there");
}

#[test]
fn an_override_is_there_before_the_first_transaction() {
    let mut taken = StateOverrides::default();
    let place = (INNER, place_of(OUTER));
    taken.slots.insert(place, U256::from(42));
    let ran = run(&Node::new(Hint::Right), &taken, &[send(OUTER, 0, &[])]);
    assert_eq!(ran.runs[0].writes, [], "it holds the value already");

    // Code that returns at once, in the place of the contract.
    let mut taken = StateOverrides::default();
    taken.codes.insert(INNER, bytes!("00"));
    let ran = run(&Node::new(Hint::Right), &taken, &[send(OUTER, 0, &[1])]);
    assert_eq!(ran.runs[0].outcome, Outcome::Returned(Bytes::new()));
}

/// A contract can read what is paid for it, and what a transaction says that
/// it reads is paid for ahead.
#[test]
fn a_transaction_keeps_its_price_and_its_access_list() {
    let mut taken = StateOverrides::default();
    // `tx.gasprice` goes to slot 0.
    taken.codes.insert(INNER, bytes!("3a5f55"));
    taken.balances.insert(SENDER, U256::MAX >> 1);
    let ran = |gas_price, access_list| {
        let sent = Unsent {
            gas_price,
            access_list,
            ..send(INNER, 0, &[])
        };
        run(&Node::new(Hint::Right), &taken, &[sent]).runs.remove(0)
    };
    let paid = |price| ran(price, Vec::new()).writes.first().map(|it| it.after);
    assert_eq!(paid(None), None, "it is zero, as the slot was");
    assert_eq!(paid(Some(GasPrice::Flat(7))), Some(U256::from(7)));
    // Nothing is burned in this block, so the tip is all of it.
    let capped = GasPrice::Capped { most: 9, tip: 2 };
    assert_eq!(paid(Some(capped)), Some(U256::from(2)));

    let listed = AccessEntry {
        address: OUTER,
        storage_keys: vec![B256::ZERO, B256::repeat_byte(1)],
    };
    let price = Some(GasPrice::Flat(7));
    let more = ran(price, vec![listed]).gas_used - ran(price, Vec::new()).gas_used;
    assert_eq!(more, 2_400 + 2 * 1_900, "by EIP-2930");
}

#[test]
fn nobody_sends_more_than_there_is() {
    // The sender has 100 wei.
    let both = [send(INNER, 60, &[]), send(INNER, 60, &[])];
    let ran = run(&Node::new(Hint::Right), &as_it_is(), &both);
    assert_eq!(ran.runs.len(), 1);
    let Some(NotSent::NotEnough { has, .. }) = ran.stopped else {
        panic!("{:?}", ran.stopped)
    };
    assert_eq!(has, U256::from(40));

    let mut taken = StateOverrides::default();
    taken.balances.insert(SENDER, U256::from(1_000));
    let ran = run(&Node::new(Hint::Right), &taken, &both);
    assert_eq!((ran.runs.len(), ran.stopped), (2, None));
}
