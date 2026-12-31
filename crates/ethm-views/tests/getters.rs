//! Which public functions earn a name for a slot.
//!
//! The recording is four mainnet tokens from before compilers gave storage
//! layouts, all at one block. The slots expected here are the ones their
//! verified sources declare.

mod common;

use alloy_primitives::{Address, U256, address, hex, keccak256};
use ethm_eip8317::{NameGrade, NameGrades};
use ethm_state::{BlockId, DelegationRules, Network, State, StatePoint};
use ethm_views::{
    BlockEnv, GetterProbe, LeftOut, NotGetter, Outcome, ProbeError, ProbedLayout, ViewCall,
    ViewError, eval_at, probe_getter, probe_layout,
};

use common::{BEACON, Deployed, IMPLEMENTATION, call, deploy, recording, trusted};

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

fn layout(state: &State, calls: &[ViewCall]) -> Result<ProbedLayout, ProbeError> {
    let header = state.find(BlockId::Latest).unwrap();
    let env = BlockEnv::of(state, &header).unwrap();
    let at = state.at(StatePoint::end(header.hash())).unwrap();
    let target = calls.first().ok_or(ProbeError::Unbound)?.spec.target;
    let rules = DelegationRules::default();
    let identity = state.code_identity(target, at.point(), &rules).unwrap();
    probe_layout(at, &env, &identity, calls)
}

/// Runs `fixtures/contracts/getters.sol` with storage of its own.
const CASES: Address = address!("00000000000000000000000000000000000ca5e5");

fn code() -> Vec<u8> {
    let file = "../../fixtures/contracts/getters.hex";
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
    hex::decode(std::fs::read_to_string(file).unwrap()).unwrap()
}

/// The contract with these values in slots 0 to 11, and with `shares` of the
/// holder.
fn cases(test: &str, values: [U256; 12], shares: U256) -> Deployed {
    let mut storage: Vec<(U256, U256)> = (0..).map(U256::from).zip(values).collect();
    storage.push((in_mapping(HOLDER, U256::from(7)), shares));
    // The second one of three rounds.
    let rounds: U256 = keccak256(U256::from(10).to_be_bytes::<32>()).into();
    storage.push((rounds + U256::from(1), shares));
    deploy(test, &[(CASES, &code(), &storage)])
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
    let probed = layout(&state, &calls).unwrap();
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
    // `sharesOf` does return one slot. The code behind stETH is looked up by
    // a whole word in another slot, and no other word finds any.
    let probed = layout(&state, &[balance_of(STETH), shares]).unwrap();
    let computed = NotGetter::Computed {
        slots: 8,
        accounts: 4,
    };
    assert_eq!(
        probed.left_out,
        [
            ("balanceOf".into(), LeftOut::View(computed)),
            ("sharesOf".into(), LeftOut::View(NotGetter::Unsettled))
        ]
    );
    assert_eq!(probed.layout.scalar_slots(), Vec::<U256>::new());
}

// --- Functions that return a slot unchanged until another one moves ---

/// State in which each function returns its slot for every value but some:
/// nothing is locked, no cap or floor binds, and a share is worth one asset.
fn at_rest(assets: U256) -> [U256; 12] {
    let mut values = [U256::ZERO; 12];
    values[2] = U256::MAX;
    values[4] = assets;
    values[5] = assets;
    values[6] = U256::from(1);
    values[8] = HOLDER.into_word().into();
    values[9] = U256::from(77);
    values[10] = U256::from(3);
    values[11] = U256::from(1);
    values
}

fn ask(signature: &str) -> ViewCall {
    let holder = HOLDER.to_string();
    let args: &[&str] = match signature.contains("(address)(") {
        true => &[&holder],
        false => &[],
    };
    call(&CASES.to_string(), signature, args)
}

#[test]
fn arithmetic_that_changes_nothing_right_now_is_no_getter() {
    let ether = U256::from(10).pow(U256::from(18));
    for (test, assets, held) in [
        // An empty vault, and an address that holds nothing.
        ("empty", U256::ZERO, U256::ZERO),
        (
            "holding",
            U256::from(1_000_000) * ether,
            U256::from(5) * ether,
        ),
    ] {
        let mut values = at_rest(assets);
        values[0] = held;
        let deployed = cases(test, values, held);
        for (signature, slots) in [
            ("available()(uint256)", 2),
            ("capped()(uint256)", 2),
            ("floored()(uint256)", 2),
            ("assetsOf(address)(uint256)", 3),
            ("rebased(address)(uint256)", 2),
            ("latest()(uint256)", 3),
        ] {
            let probe = probe(&deployed.state, &ask(signature));
            // Today the answer is the slot, so only the probe can tell.
            let answer = held.to_be_bytes::<32>();
            assert_eq!(probe.eval.outcome, Outcome::Returned(answer.into()));
            let computed = NotGetter::Computed { slots, accounts: 1 };
            assert_eq!(probe.getter, Err(computed), "{test}: {signature}");
        }
    }
}

#[test]
fn a_value_that_stands_for_another_is_no_getter() {
    let mut values = at_rest(U256::ZERO);
    values[0] = U256::from(5);
    let deployed = cases("defaulted", values, U256::ZERO);
    let probe = probe(&deployed.state, &ask("defaulted()(uint256)"));
    let computed = NotGetter::Computed {
        slots: 1,
        accounts: 1,
    };
    assert_eq!(probe.getter, Err(computed));
}

#[test]
fn a_refusal_proves_nothing_about_another_slot() {
    let deployed = cases("guarded", at_rest(U256::ZERO), U256::ZERO);
    // Setting the flag makes it refuse. Changing the address beside the flag
    // does not, and then the answer is still the slot.
    let guarded = probe(&deployed.state, &ask("guarded()(uint256)"));
    assert_eq!(guarded.getter.unwrap().slot, U256::ZERO);
    // Here every change is refused, so nothing shows that the slot is all
    // there is to the answer.
    let keyed = probe(&deployed.state, &ask("keyed()(uint256)"));
    assert_eq!(keyed.getter, Err(NotGetter::Unsettled));
}

// --- What a layout is bound to ---

const PROXY: Address = address!("0000000000000000000000000000000000009a0e");

/// A proxy that runs the code of the address in a slot.
fn proxy(slot: U256) -> Vec<u8> {
    let before = hex!("363d3d373d3d3d363d7f");
    // `SLOAD`, the call, and what it returned or refused with.
    let after = hex!("545af43d82803e903d91603857fd5bf3");
    [&before[..], &slot.to_be_bytes::<32>(), &after].concat()
}

/// The contract behind a proxy that finds it in `slot`.
fn behind(test: &str, slot: U256) -> Deployed {
    let mut storage: Vec<(U256, U256)> = (0..).map(U256::from).zip(at_rest(U256::ZERO)).collect();
    storage.push((slot, CASES.into_word().into()));
    deploy(
        test,
        &[(CASES, &code(), &[]), (PROXY, &proxy(slot), &storage)],
    )
}

fn guarded(target: Address) -> [ViewCall; 1] {
    [call(&target.to_string(), "guarded()(uint256)", &[])]
}

fn part(probed: &ProbedLayout) -> String {
    let envelope = probed.envelope.to_json();
    let envelope: serde_json::Value = serde_json::from_slice(&envelope).unwrap();
    envelope["part"].as_str().unwrap().into()
}

#[test]
fn a_layout_is_bound_to_the_code_that_runs() {
    let known = behind("implementation", IMPLEMENTATION);
    let probed = layout(&known.state, &guarded(PROXY)).unwrap();
    assert_eq!(probed.left_out, []);
    assert_eq!(probed.layout.code_hashes(), Some(&[keccak256(code())][..]));
    assert_eq!(part(&probed), "implementation");

    // Asked itself, a contract is an account with its own code.
    let own = cases("account", at_rest(U256::ZERO), U256::ZERO);
    let probed = layout(&own.state, &guarded(CASES)).unwrap();
    assert_eq!(probed.layout.code_hashes(), Some(&[keccak256(code())][..]));
    assert_eq!(part(&probed), "account");

    // In a slot of its own no one can know what it is, though the function
    // is a getter all the same.
    let unknown = behind("unknown", U256::from(12));
    assert!(probe(&unknown.state, &guarded(PROXY)[0]).getter.is_ok());
    let probed = layout(&unknown.state, &guarded(PROXY)).unwrap();
    assert_eq!(probed.left_out, [("guarded".into(), LeftOut::Code)]);
}

#[test]
fn with_no_code_that_is_known_there_is_no_layout() {
    let unbound = |state: &State, calls: &[ViewCall]| {
        let refused = layout(state, calls);
        assert!(matches!(refused, Err(ProbeError::Unbound)), "{refused:?}");
    };
    // Only the beacon's own code knows what a beacon proxy runs.
    let beacon = behind("beacon", BEACON);
    unbound(&beacon.state, &guarded(PROXY));
    // A proxy of an account with no code, and no contract at all.
    let empty = deploy(
        "empty-code",
        &[
            (CASES, &[], &[]),
            (
                PROXY,
                &proxy(IMPLEMENTATION),
                &[(IMPLEMENTATION, CASES.into_word().into())],
            ),
        ],
    );
    unbound(&empty.state, &guarded(PROXY));
    unbound(&empty.state, &guarded(CASES));
    unbound(&empty.state, &[]);
}

#[test]
fn code_that_no_rule_allows_is_an_error_and_no_panic() {
    // The first bytes of an EIP-7702 designator, with no address after them.
    let deployed = deploy("malformed", &[(CASES, &hex!("ef0100aabb"), &[])]);
    let header = deployed.state.find(BlockId::Latest).unwrap();
    let ran = eval_at(&deployed.state, &header, &ask("guarded()(uint256)").spec);
    assert!(matches!(ran, Err(ViewError::Code { .. })), "{ran:?}");
}
