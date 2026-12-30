//! Views over a recorded chain and a branch of it.
//!
//! P8: following a View and running it only where a block touched it gives
//! what a run at every block gives. P9: the steps of a change join up from
//! the old value to the new one, and each is a run of its own at that point.
//!
//! The recording is seven whole Hoodi blocks. In three of them a token
//! balance moves, in five the balance of the fee account does.

mod common;

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_rlp::Decodable;
use ethm_core::{FactStream, Header, HintSet, LayoutSet, ValueGrade, prepare};
use ethm_state::{
    BackendError, Block, BlockId, Capabilities, FixtureBackend, Network, ProofBudget, RpcUntrusted,
    ServedBlock, State, StateBackend, StatePoint,
};
use ethm_views::{
    BlockEnv, Cause, CauseStep, EnvReads, Outcome, Staleness, Value, ViewCall, ViewDelta,
    ViewError, ViewEval, advance, eval, eval_at, follow, staleness,
};
use serde_json::json;

use common::{call, recording, state, trusted};

const TOKEN: &str = "0x79a6e25e15181f8593b6f0c77e63665429d39312";
const HOLDER: &str = "0x1b4b1811f172ef5c313228a1046f0264bc361c8c";
const OTHER: &str = "0x7d041b3ba23b101afca78d7782d4db221d17b038";
const FEES: &str = "0xc4e4d47058471b307105451671afc559111ae204";
const MULTICALL: &str = "0xca11bde05977b3631167028862be2a173976ca11";

const FIRST: u64 = 4_320_589;
/// Where the branch leaves the recorded chain.
const FORK: u64 = 4_320_592;

/// What the node's own `eth_call` answered at the end of each block: the
/// holder's tokens, the balance of the fee account, and the block's time.
const ANSWERS: [(u64, u128, u128, u64); 8] = [
    (
        4_320_589,
        478_581_622_435_859,
        324_644_397_162_239_729_644,
        1_798_667_256,
    ),
    (
        4_320_590,
        546_616_679_280_768,
        324_644_605_174_917_917_339,
        1_798_667_268,
    ),
    (
        4_320_591,
        546_616_679_280_768,
        324_653_850_506_150_040_619,
        1_798_667_280,
    ),
    (
        4_320_592,
        546_616_679_280_768,
        324_654_237_330_272_520_929,
        1_798_667_292,
    ),
    (
        4_320_593,
        546_616_679_280_768,
        324_666_028_602_703_809_249,
        1_798_667_304,
    ),
    (
        4_320_594,
        68_035_056_844_909,
        324_666_028_602_703_809_249,
        1_798_667_316,
    ),
    (
        4_320_595,
        68_035_056_844_909,
        324_681_017_614_371_948_099,
        1_798_667_328,
    ),
    (
        4_320_596,
        136_035_798_765_384,
        324_681_017_614_371_948_099,
        1_798_667_340,
    ),
];

fn tokens() -> ViewCall {
    call(TOKEN, "balanceOf(address)(uint256)", &[HOLDER])
}

fn fees() -> ViewCall {
    call(MULTICALL, "getEthBalance(address)(uint256)", &[FEES])
}

fn time() -> ViewCall {
    call(MULTICALL, "getCurrentBlockTimestamp()(uint256)", &[])
}

/// The clock, two token balances and the fee account in one run.
fn everything() -> ViewCall {
    let calls = [&time(), &tokens(), &fees()]
        .map(|call| format!("({},true,{})", call.spec.target, call.spec.call));
    call(
        MULTICALL,
        "aggregate3((address,bool,bytes)[])((bool,bytes)[])",
        &[&format!("[{}]", calls.join(","))],
    )
}

/// Views that read storage, a balance, the block, an account that is not
/// there, all of it, or nothing.
fn views() -> Vec<(&'static str, ViewCall)> {
    let ask = |signature| call(MULTICALL, signature, &[]);
    vec![
        ("tokens", tokens()),
        (
            "tokens of another",
            call(TOKEN, "balanceOf(address)(uint256)", &[OTHER]),
        ),
        ("fees", fees()),
        ("time", time()),
        ("everything", everything()),
        ("number", ask("getBlockNumber()(uint256)")),
        ("base fee", ask("getBasefee()(uint256)")),
        ("fee recipient", ask("getCurrentBlockCoinbase()(address)")),
        ("randomness", ask("getCurrentBlockDifficulty()(uint256)")),
        ("last hash", ask("getLastBlockHash()(bytes32)")),
        ("chain id", ask("getChainId()(uint256)")),
        ("no such function", ask("nothing()(uint256)")),
    ]
}

// --- The chain and its branch ---

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let from = entry.unwrap().path();
        let to = to.join(from.file_name().unwrap());
        if from.is_dir() {
            copy(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

/// One storage slot of the token as a Change List has it.
fn slot(slot: U256, changes: &[(u32, u64)]) -> serde_json::Value {
    let changes: Vec<_> = changes
        .iter()
        .map(|(idx, value)| {
            json!({ "blockAccessIndex": format!("{idx:#x}"), "postValue": format!("{value:#x}") })
        })
        .collect();
    json!({ "slot": format!("{slot:#x}"), "slotChanges": changes })
}

fn account(address: &str, slots: &[serde_json::Value], balance: Option<u64>) -> serde_json::Value {
    let balance: Vec<_> = balance
        .iter()
        .map(|value| json!({ "blockAccessIndex": "0x0", "postBalance": format!("{value:#x}") }))
        .collect();
    json!({
        "address": address, "storageChanges": slots, "storageReads": [],
        "balanceChanges": balance, "nonceChanges": [], "codeChanges": [],
    })
}

/// The recorded chain, and a branch of it that it is replaced by.
struct Chains {
    state: State,
    backend: Arc<FixtureBackend>,
    /// Each chain's headers, from the same first block on.
    recorded: Vec<Header>,
    branch: Vec<Header>,
    _dir: Dir,
}

impl Chains {
    /// Makes one of the two the chain everybody is on, and gives its blocks
    /// after the first.
    fn switch(&self, to: &[Header]) -> Vec<Arc<Block>> {
        let (latest, finalized) = (to.last().unwrap(), &to[0]);
        self.backend.set_heads(latest.hash(), finalized.hash());
        assert_eq!(self.state.head().unwrap().latest.hash(), latest.hash());
        self.state.blocks(&to[1..]).unwrap()
    }
}

/// The recording, with its blocks read: what they wrote is known from then
/// on, and only what they did not write needs a proof.
fn recorded() -> State {
    let state = trusted(&recording("hoodi-views"), Network::Hoodi);
    let last = state.find(BlockId::Latest).unwrap();
    let headers = state.range(FIRST + 1, &last).unwrap();
    state.blocks(&headers).unwrap();
    state
}

fn chains(test: &str) -> Chains {
    let to = std::env::temp_dir().join(format!("ethm-views-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&to);
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/chains/hoodi-views");
    copy(&from, &to);
    let dir = Dir(to);
    let backend = Arc::new(FixtureBackend::open(&dir.0, Network::Hoodi).unwrap());
    let before = recorded();

    let at = |number| before.find(BlockId::Number(number)).unwrap();
    let read = eval_at(&before, &at(FORK), &tokens().spec).unwrap();
    let (_, held) = *read.reads.slots.first().unwrap();
    let grow = |parent, accounts: serde_json::Value, tag: &str| {
        let list = serde_json::to_vec(&accounts).unwrap();
        backend.add_child(parent, &list, tag).unwrap()
    };
    // The balance moves twice in one block.
    let one = grow(
        at(FORK).hash(),
        json!([account(
            TOKEN,
            &[slot(held, &[(0, 1_000), (1, 2_000)])],
            None
        )]),
        "one",
    );
    // It moves and comes back, so the block as a whole changed nothing.
    let two = grow(
        one,
        json!([account(TOKEN, &[slot(held, &[(0, 5), (1, 2_000)])], None)]),
        "two",
    );
    // Something nobody here reads.
    let three = grow(
        two,
        json!([account(TOKEN, &[slot(U256::MAX, &[(0, 7)])], None)]),
        "three",
    );
    let four = grow(three, json!([account(FEES, &[], Some(9))]), "four");

    let state = trusted(&backend, Network::Hoodi);
    let recorded: Vec<Header> = (FIRST..=4_320_596).map(at).collect();
    let mut branch: Vec<Header> = (FIRST..=FORK).map(at).collect();
    branch.extend([one, two, three, four].map(|hash| state.header(hash).unwrap()));
    Chains {
        state,
        backend,
        recorded,
        branch,
        _dir: dir,
    }
}

fn facts(
    state: &State,
    block: &Block,
    accounts: &BTreeSet<Address>,
) -> Result<FactStream, ViewError> {
    let (layouts, hints) = (LayoutSet::default(), HintSet::default());
    let asked: Vec<Address> = accounts.iter().copied().collect();
    let prepared = prepare(&block.input, &layouts, &hints);
    let prestate = state.prestate(block, &prepared.needs(), &asked, ProofBudget::ASKED)?;
    Ok(prepared.decode(&prestate))
}

fn number(outcome: &Outcome) -> U256 {
    match outcome {
        Outcome::Returned(bytes) => U256::from_be_slice(bytes),
        other => panic!("{other:?}"),
    }
}

/// The steps join up from the old value to the new one.
fn telescopes(delta: &ViewDelta) {
    let mut now = &delta.old;
    for step in delta.steps.as_ref().unwrap() {
        assert_eq!(&step.before, now);
        assert_ne!(step.before, step.after, "a step that moves nothing");
        now = &step.after;
    }
    assert_eq!(now, &delta.new);
}

// --- Each run ---

#[test]
fn a_run_at_the_end_of_a_block_gives_what_the_node_answers() {
    let state = recorded();
    for (block, tokens_then, fees_then, time_then) in ANSWERS {
        let header = state.find(BlockId::Number(block)).unwrap();
        let run = |call: &ViewCall| eval_at(&state, &header, &call.spec).unwrap();
        let (held, paid, clock) = (run(&tokens()), run(&fees()), run(&time()));
        assert_eq!(number(&held.outcome), U256::from(tokens_then), "{block}");
        assert_eq!(number(&paid.outcome), U256::from(fees_then), "{block}");
        assert_eq!(number(&clock.outcome), U256::from(time_then), "{block}");

        let last = run(&call(MULTICALL, "getLastBlockHash()(bytes32)", &[]));
        let parent = Bytes::copy_from_slice(header.parent_hash().as_slice());
        assert_eq!(last.outcome, Outcome::Returned(parent), "{block}");

        let everything = everything();
        let outputs = everything.outputs(&run(&everything).outcome).unwrap();
        let Value::List(calls) = &outputs[0].value else {
            panic!("{outputs:?}");
        };
        assert_eq!(calls.len(), 3);
    }
}

#[test]
fn a_run_records_what_it_read() {
    let state = recorded();
    let header = state.find(BlockId::Number(FIRST + 1)).unwrap();
    let run = |call: ViewCall| eval_at(&state, &header, &call.spec).unwrap().reads;
    let (token, multicall): (Address, Address) =
        (TOKEN.parse().unwrap(), MULTICALL.parse().unwrap());
    let account = |address| BTreeSet::from([address]);

    let held = run(tokens());
    assert_eq!(held.slots.len(), 1);
    assert_eq!((held.codes, held.balances.len()), (account(token), 0));
    assert_eq!((held.absent.len(), held.env), (0, EnvReads::default()));

    let paid = run(fees());
    assert_eq!(paid.balances, account(FEES.parse().unwrap()));
    assert_eq!((paid.slots.len(), paid.codes), (0, account(multicall)));

    let everything = run(everything());
    assert_eq!(everything.env, EnvReads::TIMESTAMP);
    assert_eq!((everything.slots.len(), everything.balances.len()), (1, 1));
    assert_eq!(everything.codes, BTreeSet::from([token, multicall]));

    let ask = |signature| run(call(MULTICALL, signature, &[])).env;
    assert_eq!(ask("getBlockNumber()"), EnvReads::NUMBER);
    assert_eq!(ask("getBasefee()"), EnvReads::BASEFEE);
    assert_eq!(ask("getCurrentBlockCoinbase()"), EnvReads::COINBASE);
    assert_eq!(ask("getCurrentBlockDifficulty()"), EnvReads::PREVRANDAO);
    assert_eq!(ask("getCurrentBlockGasLimit()"), EnvReads::GASLIMIT);
    assert_eq!(
        ask("getLastBlockHash()"),
        EnvReads::BLOCKHASH.with(EnvReads::NUMBER)
    );
    assert_eq!(ask("getChainId()"), EnvReads::default());
}

#[test]
fn only_trusted_headers_make_a_view_checked() {
    let chain = recording("hoodi-views");
    let trusted = trusted(&chain, Network::Hoodi);
    let untrusted = state(
        &chain,
        Network::Hoodi,
        chain.clone(),
        Arc::new(RpcUntrusted),
    );
    for (name, view) in views() {
        let run = |state: &State| {
            let header = state.find(BlockId::Number(FIRST + 1)).unwrap();
            state.blocks(std::slice::from_ref(&header)).unwrap();
            eval_at(state, &header, &view.spec).unwrap()
        };
        let (checked, unchecked) = (run(&trusted), run(&untrusted));
        assert_eq!(checked.inputs, ValueGrade::Chain, "{name}");
        assert_eq!(unchecked.inputs, ValueGrade::Unverified, "{name}");
        assert_eq!(checked.outcome, unchecked.outcome, "{name}");
    }
}

// --- P8 ---

#[test]
fn p8_skipping_untouched_blocks_gives_what_a_run_at_every_block_gives() {
    let chains = chains("p8");
    let state = &chains.state;
    let mut skipped = 0;
    for headers in [&chains.recorded, &chains.branch, &chains.recorded] {
        let blocks = chains.switch(headers);
        for (name, view) in views() {
            let every: Vec<ViewEval> = headers
                .iter()
                .map(|header| eval_at(state, header, &view.spec).unwrap())
                .collect();
            for from in 0..blocks.len() {
                for to in from + 1..=blocks.len() {
                    let followed = follow(
                        state,
                        &view.spec,
                        every[from].clone(),
                        &blocks[from..to],
                        |block, accounts| facts(state, block, accounts),
                    )
                    .unwrap();
                    let what = format!("{name} from {from} to {to}");
                    assert_eq!(followed.last, every[to], "{what}");
                    skipped += followed.skipped;

                    // Each block that moved it is told, with both values.
                    let told: Vec<(StatePoint, &Outcome, &Outcome)> = followed
                        .deltas
                        .iter()
                        .filter(|delta| delta.old != delta.new)
                        .map(|delta| (delta.to, &delta.old, &delta.new))
                        .collect();
                    let moved: Vec<(StatePoint, &Outcome, &Outcome)> = every[from..=to]
                        .windows(2)
                        .filter(|pair| pair[0].outcome != pair[1].outcome)
                        .map(|pair| (pair[1].at, &pair[0].outcome, &pair[1].outcome))
                        .collect();
                    assert_eq!(told, moved, "{what}");
                }
            }
        }
    }
    // Every ordered pair of blocks, for the Views that read no clock.
    assert!(skipped > 100, "only {skipped} blocks were skipped");
}

#[test]
fn a_block_makes_a_view_stale_only_by_what_it_read() {
    let state = recorded();
    let block = |number| {
        let header = state.find(BlockId::Number(number)).unwrap();
        state.block(header.hash()).unwrap()
    };
    let reads = |view: ViewCall| {
        let header = state.find(BlockId::Number(4_320_592)).unwrap();
        eval_at(&state, &header, &view.spec).unwrap().reads
    };
    assert_eq!(
        staleness(&reads(tokens()), &block(4_320_593)),
        Staleness::Fresh
    );
    assert_eq!(
        staleness(&reads(tokens()), &block(4_320_594)),
        Staleness::Touched
    );
    assert_eq!(
        staleness(&reads(fees()), &block(4_320_593)),
        Staleness::Touched
    );
    assert_eq!(
        staleness(&reads(fees()), &block(4_320_594)),
        Staleness::Fresh
    );
    assert_eq!(
        staleness(&reads(time()), &block(4_320_593)),
        Staleness::Volatile
    );
}

// --- P9 ---

#[test]
fn p9_steps_join_up_and_each_is_a_run_at_its_own_point() {
    let chains = chains("p9");
    let (mut clock, mut writes) = (0, 0);
    for headers in [&chains.recorded, &chains.branch] {
        let blocks = chains.switch(headers);
        for (parent, block) in headers.iter().zip(&blocks) {
            for (name, view) in views() {
                let what = format!("{name} at {}", block.header.number());
                for step in joined_steps(&chains.state, parent, block, &view, &what) {
                    match step.cause {
                        Cause::Env(_) => clock += 1,
                        Cause::Writes { .. } => writes += 1,
                    }
                }
            }
        }
    }
    assert!(clock > 40 && writes > 20, "{clock} and {writes}");
}

/// Takes a View over one block, and compares its steps with a run at every
/// index of the block that asks nobody what it touched.
fn joined_steps(
    state: &State,
    parent: &Header,
    block: &Block,
    view: &ViewCall,
    what: &str,
) -> Vec<CauseStep> {
    let spec = &view.spec;
    let env = BlockEnv::of(state, &block.header).unwrap();
    let before = state.at(StatePoint::end(parent.hash())).unwrap();
    let inside = state.at(StatePoint::end(block.header.hash())).unwrap();
    let prev = eval_at(state, parent, spec).unwrap();
    let (last, delta) = advance(state, spec, &prev, block, |accounts| {
        facts(state, block, accounts)
    })
    .unwrap();
    assert_eq!(last, eval_at(state, &block.header, spec).unwrap(), "{what}");
    assert_eq!((&delta.old, &delta.new), (&prev.outcome, &last.outcome));
    telescopes(&delta);
    let steps = delta.steps.unwrap();

    let begin = eval(before, &env, spec).unwrap();
    let mut now = begin.outcome.clone();
    let mut expected = Vec::new();
    if now != prev.outcome {
        expected.push((None, now.clone()));
    }
    for idx in 0..=block.transactions.len() as u32 + 1 {
        let next = eval(inside.after(idx), &env, spec).unwrap().outcome;
        if next != now {
            expected.push((Some(idx), next.clone()));
        }
        now = next;
    }
    let told: Vec<(Option<u32>, Outcome)> = steps
        .iter()
        .map(|step| match &step.cause {
            Cause::Env(_) => (None, step.after.clone()),
            Cause::Writes { idx, .. } => (Some(*idx), step.after.clone()),
        })
        .collect();
    assert_eq!(told, expected, "{what}");

    // Each cause names something that the View reads: of the block, or a
    // Fact at that index. What these Views read is the same all through.
    let list = block.input.change_list().accounts();
    let changed = |one: &Address| list.iter().any(|account| account.address == *one);
    let accounts = begin.reads.accounts().into_iter().filter(changed).collect();
    let stream = facts(state, block, &accounts).unwrap();
    for step in &steps {
        match &step.cause {
            Cause::Env(reads) => assert!(!reads.is_empty(), "{what}"),
            Cause::Writes { idx, facts } => {
                let expected: Vec<B256> = stream
                    .facts
                    .iter()
                    .filter(|fact| fact.at.idx == *idx && begin.reads.holds(fact))
                    .map(|fact| fact.id())
                    .collect();
                assert!(!facts.is_empty(), "{what}");
                assert_eq!(facts, &expected, "{what}");
            }
        }
    }
    steps
}

#[test]
fn a_value_that_moves_and_comes_back_in_one_block_is_told() {
    let chains = chains("round-trip");
    let state = &chains.state;
    chains.switch(&chains.branch);
    let (one, two) = (&chains.branch[4], &chains.branch[5]);
    let view = tokens();
    let prev = eval_at(state, one, &view.spec).unwrap();
    let block = state.block(two.hash()).unwrap();
    let followed = follow(state, &view.spec, prev, &[block], |block, accounts| {
        facts(state, block, accounts)
    })
    .unwrap();
    let [delta] = followed.deltas.as_slice() else {
        panic!("{:?}", followed.deltas);
    };
    let steps = delta.steps.as_ref().unwrap();
    let values: Vec<U256> = steps.iter().map(|step| number(&step.after)).collect();
    assert_eq!(values, [U256::from(5), U256::from(2_000)]);
    assert_eq!(delta.old, delta.new);
}

// --- Lists nobody commits to ---

/// A mainnet block with one more after it, from before Change Lists are part
/// of a header: whatever list is served with it, nothing proves it. The block
/// changed nothing, so its state is that of its parent.
struct Unproven {
    chain: Arc<FixtureBackend>,
    parent: B256,
    hash: B256,
    header: Bytes,
    list: Vec<u8>,
}

impl Unproven {
    fn new(list: serde_json::Value) -> Self {
        let chain = recording("mainnet-legacy");
        let rlp = chain.header(BlockId::Latest).unwrap();
        let parent = alloy_consensus::Header::decode(&mut rlp.as_ref()).unwrap();
        let empty = alloy_consensus::constants::EMPTY_ROOT_HASH;
        let header = alloy_consensus::Header {
            parent_hash: parent.hash_slow(),
            number: parent.number + 1,
            timestamp: parent.timestamp + 12,
            transactions_root: empty,
            receipts_root: empty,
            ..parent
        };
        Self {
            parent: header.parent_hash,
            hash: header.hash_slow(),
            header: alloy_rlp::encode(&header).into(),
            list: serde_json::to_vec(&list).unwrap(),
            chain,
        }
    }

    fn real(&self, at: B256) -> B256 {
        if at == self.hash { self.parent } else { at }
    }
}

type Answer<T> = Result<T, BackendError>;

impl StateBackend for Unproven {
    fn capabilities(&self) -> Capabilities {
        self.chain.capabilities()
    }

    fn head(&self) -> Answer<B256> {
        Ok(self.hash)
    }

    fn header(&self, id: BlockId) -> Answer<Bytes> {
        match id {
            BlockId::Latest => Ok(self.header.clone()),
            BlockId::Hash(hash) if hash == self.hash => Ok(self.header.clone()),
            other => self.chain.header(other),
        }
    }

    fn block(&self, hash: B256) -> Answer<ServedBlock> {
        if hash != self.hash {
            return self.chain.block(hash);
        }
        Ok(ServedBlock {
            header_rlp: self.header.clone(),
            change_list: self.list.clone(),
            transactions: b"[]".into(),
            receipts: b"[]".into(),
        })
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Answer<Vec<u8>> {
        self.chain.proof(account, slots, self.real(at))
    }

    fn code(&self, hash: B256, holder: Address, at: B256) -> Answer<Bytes> {
        self.chain.code(hash, holder, self.real(at))
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Answer<Bytes> {
        self.chain.call(to, data, self.real(at))
    }

    fn block_of(&self, transaction: B256) -> Answer<Option<B256>> {
        self.chain.block_of(transaction)
    }

    fn subscribe(&self, _: B256, _: std::time::Duration) -> Answer<B256> {
        self.head()
    }
}

const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";
const WHALE: &str = "0xf977814e90da44bfa03b6295a0616a897441acec";
/// What the node answered for the whale's USDT.
const HELD: u64 = 15_163_048_323_842_982;

/// Follows a USDT balance from `old` over a block whose list nothing proves.
fn over(list: serde_json::Value, old: u64) -> (Vec<ViewDelta>, ViewEval) {
    let backend = Unproven::new(list);
    let (chain, hash) = (backend.chain.clone(), backend.hash);
    let trust = Arc::new(RpcUntrusted);
    let state = state(&chain, Network::Mainnet, Arc::new(backend), trust);
    let block = state.block(hash).unwrap();
    assert!(!block.committed);
    let parent = state.header(block.header.parent_hash()).unwrap();
    let view = call(USDT, "balanceOf(address)(uint256)", &[WHALE]);
    let mut prev = eval_at(&state, &parent, &view.spec).unwrap();
    prev.outcome = Outcome::Returned(U256::from(old).to_be_bytes::<32>().into());
    let followed = follow(&state, &view.spec, prev, &[block], |block, accounts| {
        facts(&state, block, accounts)
    })
    .unwrap();
    assert_eq!(number(&followed.last.outcome), U256::from(HELD));
    (followed.deltas, followed.last)
}

#[test]
fn a_change_that_an_unproven_list_leaves_out_has_no_cause() {
    let (deltas, last) = over(json!([]), 1);
    let [delta] = deltas.as_slice() else {
        panic!("{deltas:?}");
    };
    assert_eq!(delta.steps, None);
    assert_eq!(number(&delta.old), U256::from(1));
    assert_eq!(delta.new, last.outcome);
}

#[test]
fn a_change_that_only_an_unproven_list_has_is_not_believed() {
    let mut words = [0; 64];
    words[12..32].copy_from_slice(WHALE.parse::<Address>().unwrap().as_slice());
    words[63] = 2;
    let held = keccak256(words).into();
    let list = json!([account(USDT, &[slot(held, &[(0, 1)])], None)]);
    let (deltas, _) = over(list, HELD);
    assert!(
        deltas.iter().all(|delta| delta.steps.is_none()),
        "{deltas:?}"
    );
}
