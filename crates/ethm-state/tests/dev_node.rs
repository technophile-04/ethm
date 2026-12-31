//! Whose word is taken for state, and whose is not (ADR 0014).

#[path = "common/replay.rs"]
mod replay;

use std::sync::Arc;

use alloy_primitives::{Address, B256, U256, b256};
use ethm_core::ValueGrade;
use ethm_state::{
    BackendError, BlockId, Endpoints, Network, RpcUntrusted, State, StateError, StatePoint, Store,
};
use replay::{DEPOSITED, DevNode, SET, WETH};

/// The slot that holds WETH's decimals.
const DECIMALS: U256 = U256::from_limbs([2, 0, 0, 0]);
/// The hash of the code of WETH on mainnet.
const CODE: B256 = b256!("d0a06b12ac47863b5c7be4185c2deaad1c61557033f56c7d4ea74429cbb25e23");
/// The methods that give state with no proof.
const PLAIN: [&str; 3] = [
    "eth_getStorageAt",
    "eth_getBalance",
    "eth_getTransactionCount",
];

fn weth() -> Address {
    WETH.parse().unwrap()
}

fn endpoints(node: &DevNode, beacon: &str) -> Endpoints {
    Endpoints {
        rpc: Some(node.url().into()),
        beacon: Some(beacon.into()),
        // So that no checkpoint service is asked for one.
        checkpoint: Some(B256::repeat_byte(1)),
        ..Endpoints::default()
    }
}

fn open(node: &DevNode, beacon: &str) -> State {
    endpoints(node, beacon)
        .open(Network::Mainnet, &node.cache.0)
        .unwrap()
}

fn head(state: &State) -> StatePoint {
    StatePoint::end(state.find(BlockId::Latest).unwrap().hash())
}

fn decimals(state: &State) -> U256 {
    state.slots(weth(), &[DECIMALS], head(state)).unwrap()[0]
}

/// Asserts that a state holds this node to its proofs. The ones Anvil gives do
/// not fit the headers it made, and that is a failed check.
fn wants_proofs(state: &State, node: &DevNode, who: &str) {
    state.begin();
    let plain = || PLAIN.map(|method| node.asked(method));
    let before = plain();
    let at = head(state);
    let rules = Default::default();
    let errors = [
        state.code_identity(weth(), at, &rules).unwrap_err(),
        state.code_identity(weth(), at, &rules).unwrap_err(),
    ];
    for error in errors {
        assert!(matches!(error, StateError::Verify(_)), "{who}: {error}");
        assert!(!error.is_missing(), "{who}: {error}");
    }
    assert!(node.asked("eth_getProof") > 0, "{who}");
    assert_eq!(plain(), before, "{who}");
}

#[test]
fn a_dev_node_is_read_by_its_word_and_nothing_of_it_is_graded_chain() {
    let node = DevNode::start();
    let state = open(&node, "none");
    state.begin();
    let view = state.head().unwrap();
    assert!(!view.trusted);
    let problem = view.problem.unwrap();
    assert_eq!(
        problem,
        "anvil/v1.11.0 is a dev node, and it proves no state"
    );

    let at = head(&state);
    let identity = state
        .code_identity(weth(), at, &Default::default())
        .unwrap();
    assert_eq!(identity.code_hash, CODE);
    assert_eq!(decimals(&state), U256::from(18));
    assert!(state.balance(weth(), at).unwrap() > U256::ZERO);
    assert_eq!(state.nonce(weth(), at).unwrap(), 1);
    assert_eq!(
        alloy_primitives::keccak256(state.code(weth(), at).unwrap()),
        CODE
    );
    let reader = state.at(at).unwrap();
    assert_eq!(reader.grade(), ValueGrade::Unverified);
    assert_eq!(reader.after(0).grade(), ValueGrade::Unverified);
    assert_eq!(node.asked("eth_getProof"), 0);
}

/// Nothing a dev node said is kept for the next question: not its head, and
/// not the state under a head that is still the same.
#[test]
fn what_a_dev_node_changed_is_seen_by_the_next_question() {
    let node = DevNode::start();
    let state = open(&node, "none");
    state.begin();
    let first = head(&state);
    let held = state.balance(weth(), first).unwrap();

    node.go(DEPOSITED);
    state.begin();
    let second = head(&state);
    assert_ne!(second, first);
    let deposit = U256::from(5u128 * 10u128.pow(18));
    assert_eq!(state.balance(weth(), second).unwrap(), held + deposit);
    assert_eq!(decimals(&state), U256::from(18));

    node.go(SET);
    // One question gets one answer, however often it looks.
    assert_eq!(decimals(&state), U256::from(18));
    state.begin();
    assert_eq!(head(&state), second);
    assert_eq!(decimals(&state), U256::from(8));
}

/// The rule that must never give way: a wrong proof is a failed check, and no
/// reason to take the node's word.
#[test]
fn a_wrong_proof_of_any_other_node_is_a_failed_check() {
    for client in [
        Some("Geth/v1.17.0-stable/linux-amd64/go1.25"),
        Some("reth/v2.0.0"),
        Some("Geth/v1.17.0 anvil/v1.11.0"),
        Some("anvilized/v1.0.0"),
        Some(""),
        None,
    ] {
        let node = DevNode::start();
        node.call_itself(client);
        let state = open(&node, "none");
        wants_proofs(&state, &node, &format!("{client:?}"));
        assert_eq!(state.head().unwrap().problem, None);
    }
}

#[test]
fn a_dev_node_is_held_to_its_proofs_unless_the_reader_trusts_no_head() {
    // One that does not answer. The head is then the node's own word as well,
    // and that is not what the reader asked for.
    let node = DevNode::start();
    let state = open(&node, "http://127.0.0.1:9");
    wants_proofs(&state, &node, "a beacon node that is away");
    assert_eq!(node.asked("web3_clientVersion"), 0);

    // The jobs of a registry make evidence of what they read, so they put
    // their state together from the parts.
    let node = DevNode::start();
    let cache = &node.cache.0;
    let parts = endpoints(&node, "none")
        .parts(Network::Mainnet, cache)
        .unwrap();
    let state = State::new(
        Network::Mainnet,
        parts.backend,
        Arc::new(RpcUntrusted),
        parts.sources,
        Store::new(cache),
    );
    wants_proofs(&state, &node, "a registry job");
    assert_eq!(node.asked("web3_clientVersion"), 0);
}

/// A container stops and a real node answers at its address.
#[test]
fn a_node_that_takes_the_place_of_a_dev_node_needs_proofs() {
    let node = DevNode::start();
    let state = open(&node, "none");
    state.begin();
    // The same question as below, so the dev node's answer to it is known.
    let at = head(&state);
    state
        .code_identity(weth(), at, &Default::default())
        .unwrap();
    node.call_itself(Some("Geth/v1.17.0"));
    // What the dev node said is not taken for something that was proven.
    wants_proofs(&state, &node, "the same reader");
    assert!(!state.is_dev_node());
}

/// The same while a question to the dev node still runs. Its answer comes after
/// the next question has found the other node.
#[test]
fn an_answer_that_comes_after_the_next_question_started_is_not_kept() {
    let node = Arc::new(DevNode::start());
    let state = Arc::new(open(&node, "none"));
    state.begin();
    let at = head(&state);
    let (other, next) = (node.clone(), state.clone());
    node.then("eth_getBalance", move || {
        other.call_itself(Some("Geth/v1.17.0"));
        next.begin();
    });
    assert!(state.balance(weth(), at).is_ok());
    assert!(!state.is_dev_node());
    // The node gives no proof of it, so nobody has it now.
    assert!(state.balance(weth(), at).is_err());
    wants_proofs(&state, &node, "the next question");

    let node = Arc::new(DevNode::start());
    let state = Arc::new(open(&node, "none"));
    state.begin();
    let (other, next) = (node.clone(), state.clone());
    node.then("eth_getBlockByNumber", move || {
        other.go(DEPOSITED);
        next.begin();
    });
    let _ = head(&state);
    assert_eq!(head(&state), head(&open(&node, "none")));
}

#[test]
fn a_node_without_change_lists_is_told_from_one_that_lacks_a_block() {
    for refuses in [false, true] {
        let node = DevNode::start();
        if refuses {
            node.refuse_lists();
        }
        let state = open(&node, "none");
        state.begin();
        let latest = state.find(BlockId::Latest).unwrap();
        for error in [
            state.block(latest.hash()).unwrap_err(),
            state.listed(latest.hash()).unwrap_err(),
            state.lists(std::slice::from_ref(&latest)).unwrap_err(),
            state.recent(&latest, 4).unwrap_err(),
        ] {
            assert!(error.is_missing() && error.is_no_change_list(), "{error}");
            let said = "does not serve Change Lists (EIP-7928)";
            assert!(error.to_string().contains(said), "{error}");
        }
        // Nobody waits for the receipts of a block to learn that.
        assert_eq!(node.asked("eth_getBlockReceipts"), 0);
    }
    let gone = StateError::from(BackendError::NotFound("a block".into()));
    assert!(!gone.is_no_change_list());
}
