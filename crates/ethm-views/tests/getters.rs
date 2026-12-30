//! Which public functions earn a name for a slot.
//!
//! The recording is four mainnet tokens from before compilers gave storage
//! layouts, all at one block. The slots expected here are the ones their
//! verified sources declare.

mod common;

use alloy_primitives::{Address, U256, address, keccak256};
use ethm_eip8317::{NameGrade, NameGrades};
use ethm_state::{BlockId, Network, State, StatePoint};
use ethm_views::{
    BlockEnv, GetterProbe, LeftOut, NotGetter, Outcome, ProbedLayout, ViewCall, probe_getter,
    probe_layout,
};

use common::{call, recording, trusted};

const WETH: &str = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";
const DAI: &str = "0x6b175474e89094c44da98b954eedeac495271d0f";
const STETH: &str = "0xae7ab96520de3a18e5e111b5eaab095312d7fe84";
const HOLDER: Address = address!("f977814e90da44bfa03b6295a0616a897441acec");
const ROUTER: Address = address!("7a250d5630b4cf539739df2c5dacb4c659f2488d");

fn legacy() -> State {
    trusted(&recording("mainnet-legacy"), Network::Mainnet)
}

fn probe(state: &State, call: &ViewCall) -> GetterProbe {
    let header = state.find(BlockId::Latest).unwrap();
    let env = BlockEnv::of(state, &header).unwrap();
    let at = state.at(StatePoint::end(header.hash())).unwrap();
    probe_getter(at, &env, &call.spec).unwrap()
}

fn balance_of(token: &str) -> ViewCall {
    call(token, "balanceOf(address)(uint256)", &[&HOLDER.to_string()])
}

/// Where Solidity keeps the value of `key` in the mapping at `slot`.
fn in_mapping(key: Address, slot: U256) -> U256 {
    let mut words = [0; 64];
    words[12..32].copy_from_slice(key.as_slice());
    words[32..].copy_from_slice(&slot.to_be_bytes::<32>());
    keccak256(words).into()
}

fn layout(state: &State, calls: &[ViewCall]) -> ProbedLayout {
    let header = state.find(BlockId::Latest).unwrap();
    let env = BlockEnv::of(state, &header).unwrap();
    let at = state.at(StatePoint::end(header.hash())).unwrap();
    probe_layout(at, &env, calls).unwrap()
}

#[test]
fn a_balance_kept_in_one_slot_is_a_getter() {
    let state = legacy();
    // The mapping's place in each source, and what the node answers.
    for (token, mapping, balance) in [
        (WETH, 3, 0),
        (USDT, 2, 15_163_048_323_842_982_u128),
        (DAI, 2, 0),
    ] {
        let probe = probe(&state, &balance_of(token));
        let getter = probe.getter.unwrap();
        assert_eq!(
            getter.slot,
            in_mapping(HOLDER, U256::from(mapping)),
            "{token}"
        );
        assert_eq!(getter.path.eval(), getter.slot, "{token}");
        assert_eq!((getter.lo, getter.bits), (0, 256), "{token}");
        let answer = U256::from(balance).to_be_bytes::<32>();
        assert_eq!(
            probe.eval.outcome,
            Outcome::Returned(answer.into()),
            "{token}"
        );
    }
}

#[test]
fn a_balance_that_is_computed_is_only_a_view() {
    let probe = probe(&legacy(), &balance_of(STETH));
    assert_eq!(
        probe.getter,
        Err(NotGetter::Computed {
            slots: 8,
            accounts: 4
        })
    );
    // It is still a View, and right: the node answers the same.
    let answer = U256::from(430_571_551_668_172_323_u64).to_be_bytes::<32>();
    assert_eq!(probe.eval.outcome, Outcome::Returned(answer.into()));
}

#[test]
fn a_getter_names_its_key_its_place_and_its_bits() {
    let state = legacy();
    let holder = HOLDER.to_string();
    let allowed = call(
        WETH,
        "allowance(address,address)(uint256)",
        &[&holder, &ROUTER.to_string()],
    );
    let getter = probe(&state, &allowed).getter.unwrap();
    let inner = in_mapping(HOLDER, U256::from(4));
    assert_eq!(getter.slot, in_mapping(ROUTER, inner));

    for (token, signature, slot, bits) in [
        (WETH, "decimals()(uint8)", 2, 8),
        (USDT, "owner()(address)", 0, 160),
        (USDT, "totalSupply()(uint256)", 1, 256),
        (DAI, "totalSupply()(uint256)", 1, 256),
    ] {
        let getter = probe(&state, &call(token, signature, &[])).getter.unwrap();
        assert_eq!(getter.slot, U256::from(slot), "{signature}");
        assert_eq!((getter.lo, getter.bits), (0, bits), "{signature}");
    }
}

#[test]
fn what_is_no_getter_says_why() {
    let state = legacy();
    let why = |call: ViewCall| probe(&state, &call).getter.unwrap_err();
    // WETH's supply is the ether it holds.
    assert_eq!(
        why(call(WETH, "totalSupply()(uint256)", &[])),
        NotGetter::MoreThanStorage
    );
    assert_eq!(why(call(DAI, "nothing()(uint256)", &[])), NotGetter::Fails);
}

#[test]
fn an_answer_of_several_words_is_no_slot() {
    let state = trusted(&recording("hoodi-views"), Network::Hoodi);
    let none = call(
        "0xca11bde05977b3631167028862be2a173976ca11",
        "aggregate3((address,bool,bytes)[])((bool,bytes)[])",
        &["[]"],
    );
    let header = state.find(BlockId::Number(4_320_590)).unwrap();
    let env = BlockEnv::of(&state, &header).unwrap();
    let at = state.at(StatePoint::end(header.hash())).unwrap();
    let probe = probe_getter(at, &env, &none.spec).unwrap();
    assert_eq!(probe.getter, Err(NotGetter::Shape));
}

#[test]
fn getters_make_a_layout_that_names_live_slots() {
    let state = legacy();
    let calls = [
        balance_of(USDT),
        call(USDT, "totalSupply()(uint256)", &[]),
        call(USDT, "owner()(address)", &[]),
        call(USDT, "decimals()(uint256)", &[]),
        // The same mapping under another name of the same function.
        balance_of(USDT),
    ];
    let probed = layout(&state, &calls);
    assert_eq!(probed.left_out, [("balanceOf".into(), LeftOut::Taken)]);
    probed.envelope.check(&probed.layout).unwrap();
    for name in ["balanceOf", "totalSupply", "owner", "decimals"] {
        let earned = probed.envelope.name_grades(name);
        assert_eq!(earned, NameGrades::of(&[NameGrade::Getter]), "{name}");
    }
    let code = state.at(StatePoint::end(state.find(BlockId::Latest).unwrap().hash()));
    let code = code.unwrap().code_hash(calls[0].spec.target).unwrap();
    assert_eq!(probed.layout.code_hashes(), Some(&[code][..]));

    // It names the slot of a holder, and nothing it was not told of.
    let getter = probe(&state, &calls[0]).getter.unwrap();
    let located = probed.layout.locate(getter.slot, Some(&getter.path));
    let held = U256::from(15_163_048_323_842_982_u64);
    let values = probed.layout.decode(&located, held, None).values;
    assert_eq!(values.len(), 1);
    assert_eq!(
        (values[0].label.join("."), values[0].new.clone()),
        ("balanceOf".into(), held.to_be_bytes::<32>().into())
    );
    assert_eq!(probed.layout.locate(U256::from(77), None).hits.len(), 0);
}

#[test]
fn a_computed_balance_gets_no_name() {
    let shares = call(STETH, "sharesOf(address)(uint256)", &[&HOLDER.to_string()]);
    let state = legacy();
    // `sharesOf` does return one slot. The code behind stETH is reached in a
    // way no known proxy uses, so there is no code to bind its name to.
    assert!(probe(&state, &shares).getter.is_ok());
    let probed = layout(&state, &[balance_of(STETH), shares]);
    let computed = NotGetter::Computed {
        slots: 8,
        accounts: 4,
    };
    assert_eq!(
        probed.left_out,
        [
            ("balanceOf".into(), LeftOut::View(computed)),
            ("sharesOf".into(), LeftOut::Code)
        ]
    );
    assert_eq!(probed.layout.scalar_slots(), Vec::<U256>::new());
}
