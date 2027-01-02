//! `logs` by the receipts that trusted headers commit to, on a recorded chain.
//! The node beside it only says what the contracts are.

mod common;
mod questions;

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use alloy_primitives::{Address, B256, Bytes, U256, address, keccak256};
use common::node::Sources as Names;
use ethm_providers::{
    AbiLookup, BlockRef, ChainId, ChainRpc, Failure, Labels, NameOrigin, Pinned, Rpc, RpcCall,
    RpcError,
};
use ethm_query::{
    Answer, Asked, BlockAt, BlocksAsked, Data, Engine, Failed, FailedKind, Found, HandleError,
    Handles, Last, LogsAsked, LogsCard, LogsForm, Meant, NamedView, NoHandles, Proofs, QueryError,
    Sources, ValueWord, proven,
};
use ethm_registry::Getters;
use ethm_state::{
    BackendError, BlockId, Capabilities, Chain, FixtureBackend, Header, RecordedHead, RpcUntrusted,
    ServedBlock, State, StateBackend, StateError, Store, TrustedHead,
};
use serde_json::{
    json,
    value::{RawValue, to_raw_value},
};

const PROXY: Address = address!("d5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d");
/// The blocks of the recording that are whole.
const FIRST: u64 = 4_317_225;
const LAST: u64 = 4_317_230;

/// A node that knows of code, and of the heads of blocks by their hash. A
/// question about logs is one that no test here lets it answer.
struct Codes {
    newest: serde_json::Value,
    /// The heads of the blocks before it.
    older: Vec<serde_json::Value>,
    /// What it says in place of an answer about state, once it is told to.
    refuses: Mutex<Option<Refusal>>,
}

/// The hash of the block that something is asked of, and the refusal.
type Refusal = fn(B256) -> Option<RpcError>;

fn refused(code: i64, message: &str) -> RpcError {
    RpcError::Refused {
        code,
        message: message.into(),
        data: None,
        status: None,
    }
}

impl ChainRpc for Codes {
    fn name(&self) -> String {
        "https://node.example".into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        let refuses = *self.refuses.lock().unwrap();
        let refusal = |call: &RpcCall| {
            let of = call.params.as_array()?.last()?.get("blockHash")?.clone();
            refuses?(serde_json::from_value(of).unwrap())
        };
        let one = |call: &RpcCall| match call.method {
            _ if refusal(call).is_some() => Err(refusal(call).unwrap()),
            "eth_getBlockByHash" if call.params[0] == self.newest["hash"] => {
                Ok(self.newest.clone())
            }
            "eth_getBlockByHash" => {
                let mut older = self.older.iter();
                let found = older.find(|it| it["hash"] == call.params[0]);
                found
                    .cloned()
                    .ok_or_else(|| refused(-32000, "block not found"))
            }
            "eth_getCode" => Ok(json!("0x60")),
            "eth_getStorageAt" => Ok(json!(B256::ZERO)),
            "eth_call" => Err(refused(3, "execution reverted")),
            other => panic!("{other} is not for a node to say here"),
        };
        let raw = |it: Result<serde_json::Value, RpcError>| Ok(to_raw_value(&it?).unwrap());
        calls.iter().map(|call| raw(one(call))).collect()
    }
}

/// The newest block as a node says it.
fn said(state: &State) -> serde_json::Value {
    said_of(&state.head().unwrap().latest)
}

fn said_of(block: &Header) -> serde_json::Value {
    json!({
        "number": format!("{:#x}", block.number()), "hash": block.hash(),
        "parentHash": block.parent_hash(), "timestamp": format!("{:#x}", block.timestamp()),
        "miner": Address::ZERO, "gasLimit": "0x1c9c380",
    })
}

/// An engine whose node says this of the newest block.
fn engine(newest: serde_json::Value) -> Engine {
    engine_of(codes(newest))
}

fn codes(newest: serde_json::Value) -> Arc<Codes> {
    let state = state(Arc::new(RpcUntrusted));
    let head = |number| said_of(&state.find(BlockId::Number(number)).unwrap());
    Arc::new(Codes {
        newest,
        older: (FIRST..LAST).map(head).collect(),
        refuses: Mutex::default(),
    })
}

fn engine_of(node: Arc<Codes>) -> Engine {
    const ABI: &str = "event Upgraded(address indexed implementation); \
        event OwnershipTransferred(address indexed previousOwner, address indexed newOwner)";
    let names = Names(vec![(vec![0x60].into(), "Proxy", ABI, NameOrigin::Exact)]);
    Engine::new(Sources {
        chain: ChainId(560_048).profile(),
        rpc: Arc::new(Rpc::new(node, None)),
        abis: Arc::new(AbiLookup::new(
            Vec::new(),
            None,
            vec![Box::new(names)],
            None,
        )),
        labels: Labels::open(560_048, None, None).unwrap(),
        ens: None,
        web: None,
    })
}

fn recording() -> Arc<FixtureBackend> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/chains/hoodi-upgrade");
    Arc::new(FixtureBackend::open(dir, Chain::Hoodi).unwrap())
}

fn state(trust: Arc<dyn TrustedHead>) -> State {
    let chain = recording();
    State::new(
        Chain::Hoodi,
        chain.clone(),
        trust,
        chain,
        Store::new("/nowhere"),
    )
}

fn number(it: u64) -> Option<BlockAt> {
    Some(BlockRef::Number(it).into())
}

fn ask(state: &State, what: &[&str], from: u64, to: u64) -> Result<Answer, QueryError> {
    let blocks = BlocksAsked {
        from: number(from),
        to: number(to),
        last: None,
    };
    ask_of(state, what, blocks, said(state))
}

/// The same, of any blocks, with what the node says of the newest one.
fn ask_of(
    state: &State,
    what: &[&str],
    blocks: BlocksAsked,
    newest: serde_json::Value,
) -> Result<Answer, QueryError> {
    let logs = LogsAsked {
        what: what.iter().map(|it| (*it).to_owned()).collect(),
        blocks,
        form: LogsForm::Events,
        ..LogsAsked::default()
    };
    let asked = questions::newest(&NoHandles);
    engine(newest).logs(&logs, Some(state), &asked)
}

fn card(answer: Answer) -> LogsCard {
    match answer.data {
        Data::Logs(card) => *card,
        other => panic!("{other:?}"),
    }
}

#[test]
fn logs_that_a_trusted_header_commits_to_are_proven() {
    let state = state(Arc::new(RecordedHead(recording())));
    let proxy = PROXY.to_string();
    let answer = ask(&state, &[&proxy, "Upgraded"], FIRST, LAST).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Proven);
    let found = card(answer);
    let Found::Events(events) = &found.found else {
        panic!("{found:?}");
    };
    // It is made in the first block, and upgraded in transaction 41 of
    // another.
    let blocks: Vec<u64> = events.iter().map(|it| it.block).collect();
    assert_eq!(blocks, [4_317_229, 4_317_225]);
    assert!(
        events
            .iter()
            .all(|it| it.topics[0] == keccak256("Upgraded(address)"))
    );
    let upgrade = events[0].transaction.to_string();
    assert_eq!(
        upgrade,
        "0x7da8d4842e295897609c9565d1c01620bc8bd68049719b064736e9e0145e5d82"
    );

    // There being none is proven as well.
    let answer = ask(&state, &[&proxy], 4_317_226, 4_317_228).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Proven);
    assert_eq!(card(answer).count, 0);
}

/// A session where `@e1` is one event.
struct OneEvent(Meant);

impl Handles for OneEvent {
    fn resolve(&self, _: &str) -> Result<Meant, HandleError> {
        Ok(self.0.clone())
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

/// The node beside the headers is not asked for the event: it panics.
#[test]
fn the_event_of_a_handle_is_proven_in_the_block_it_was_given_for() {
    let state = state(Arc::new(RecordedHead(recording())));
    let listed = card(ask(&state, &[&PROXY.to_string(), "Upgraded"], LAST - 1, LAST).unwrap());
    let Found::Events(events) = listed.found else {
        panic!()
    };
    let one = &events[0];
    let its_block = state.header(one.block_hash).unwrap();
    let inspect = |block, transaction, index| {
        let session = OneEvent(Meant::Event {
            block,
            transaction,
            index,
        });
        let asked = Asked {
            at: BlockRef::Latest.into(),
            handles: &session,
            until: None,
        };
        engine(said_of(&its_block)).event("@e1", Some(&state), &asked)
    };
    let found = inspect(one.block_hash, one.transaction, one.index).unwrap();
    assert_eq!(found.trust.values, ValueWord::Proven);
    assert_eq!(found.at.unwrap().hash, one.block_hash);
    let Data::Event(found) = found.data else {
        panic!()
    };
    assert_eq!((&found.topics, &found.data), (&one.topics, &one.data));

    // The receipts say that the block has no such event.
    for (transaction, index) in [
        (one.transaction, one.index + 1_000),
        (B256::repeat_byte(1), one.index),
    ] {
        let error = inspect(one.block_hash, transaction, index).unwrap_err();
        assert!(
            matches!(&error, QueryError::Proof(it) if !it.is_missing()),
            "{error}"
        );
    }
    // Nobody has a block that was replaced, and that is a missing proof.
    let error = inspect(B256::repeat_byte(2), one.transaction, one.index).unwrap_err();
    assert!(
        matches!(&error, QueryError::Proof(it) if it.is_missing()),
        "{error}"
    );
}

#[test]
fn a_header_that_nobody_vouches_for_proves_nothing() {
    let state = state(Arc::new(RpcUntrusted));
    let answer = ask(&state, &[&PROXY.to_string()], FIRST, LAST).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Rpc);
    assert!(
        answer.trust.notes[0].contains("nobody signed"),
        "{:?}",
        answer.trust
    );
    assert!(!answer.trust.is_strict());
    assert!(card(answer).count > 0);
}

#[test]
fn no_more_blocks_are_checked_than_a_question_has_time_for() {
    let state = state(Arc::new(RecordedHead(recording())));
    let error = ask(&state, &[&PROXY.to_string()], LAST - 64, LAST).unwrap_err();
    assert!(error.to_string().contains("at most 64 blocks"), "{error}");
}

/// The node says of the checked block that it is another one, of another time.
/// The answer is about the block that was signed for.
#[test]
fn a_node_changes_nothing_of_a_checked_block() {
    let state = state(Arc::new(RecordedHead(recording())));
    let real = state.head().unwrap().latest;
    let mut newest = said(&state);
    newest["timestamp"] = json!("0x1");
    newest["parentHash"] = json!(B256::repeat_byte(7));
    let blocks = BlocksAsked {
        from: number(FIRST),
        to: number(LAST),
        last: None,
    };
    let answer = ask_of(&state, &[&PROXY.to_string()], blocks, newest).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Proven);
    let at = answer.at.unwrap();
    assert_eq!((at.number, at.hash), (real.number(), real.hash()));
    assert_eq!(at.time, Some(real.timestamp()));
}

/// The recorded chain, with a header of a block that is not on it and, when it
/// is told so, with receipts that are not those of their blocks, a proof of the
/// proxy alone that is not one, or with the state of its newest block only.
struct Altered {
    chain: Arc<FixtureBackend>,
    orphan: Bytes,
    has_wrong_receipts: AtomicBool,
    has_wrong_proof: AtomicBool,
    has_only_newest: AtomicBool,
}

impl Altered {
    fn new() -> Arc<Self> {
        let chain = recording();
        // Another root of the state makes it another block.
        let mut orphan = chain.header(BlockId::Number(LAST)).unwrap().to_vec();
        orphan[100] ^= 1;
        Arc::new(Self {
            chain,
            orphan: orphan.into(),
            has_wrong_receipts: AtomicBool::new(false),
            has_wrong_proof: AtomicBool::new(false),
            has_only_newest: AtomicBool::new(false),
        })
    }

    fn state(self: &Arc<Self>) -> State {
        State::new(
            Chain::Hoodi,
            self.clone(),
            Arc::new(RecordedHead(self.chain.clone())),
            self.chain.clone(),
            Store::new("/nowhere"),
        )
    }
}

impl StateBackend for Altered {
    fn capabilities(&self) -> Capabilities {
        self.chain.capabilities()
    }

    fn head(&self) -> Result<B256, BackendError> {
        self.chain.head()
    }

    fn header(&self, id: BlockId) -> Result<Bytes, BackendError> {
        match id == BlockId::Hash(keccak256(&self.orphan)) {
            true => Ok(self.orphan.clone()),
            false => self.chain.header(id),
        }
    }

    fn block(&self, hash: B256) -> Result<ServedBlock, BackendError> {
        let mut block = self.chain.block(hash)?;
        if self.has_wrong_receipts.load(Ordering::Relaxed) {
            // The gas up to the first one.
            let text = String::from_utf8(block.receipts).unwrap();
            let (before, after) = text.split_once("\"cumulativeGasUsed\":\"0x").unwrap();
            block.receipts = format!("{before}\"cumulativeGasUsed\":\"0x1{after}").into_bytes();
        }
        Ok(block)
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Result<Vec<u8>, BackendError> {
        if self.has_only_newest.load(Ordering::Relaxed) && at != self.chain.head()? {
            return Err(BackendError::NotFound("missing trie node".into()));
        }
        let served = self.chain.proof(account, slots, at)?;
        let is_alone = account == PROXY && slots.is_empty();
        if !(is_alone && self.has_wrong_proof.load(Ordering::Relaxed)) {
            return Ok(served);
        }
        let mut served: serde_json::Value = serde_json::from_slice(&served).unwrap();
        served["accountProof"][1] = json!("0xc0");
        Ok(served.to_string().into_bytes())
    }

    fn code(&self, code_hash: B256, holder: Address, at: B256) -> Result<Bytes, BackendError> {
        self.chain.code(code_hash, holder, at)
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Result<Bytes, BackendError> {
        self.chain.call(to, data, at)
    }

    fn block_of(&self, transaction: B256) -> Result<Option<B256>, BackendError> {
        self.chain.block_of(transaction)
    }

    fn subscribe(&self, after: B256, wait: Duration) -> Result<B256, BackendError> {
        self.chain.subscribe(after, wait)
    }
}

fn upgrades(to: u64) -> LogsAsked {
    LogsAsked {
        what: vec![PROXY.to_string(), "Upgraded".into()],
        blocks: BlocksAsked {
            from: number(FIRST),
            to: number(to),
            last: None,
        },
        ..LogsAsked::default()
    }
}

/// An answer is about the last block that its logs were checked up to. A block
/// that is named beside a range has no part in it, and it can be one that
/// nobody vouches for.
#[test]
fn a_proven_answer_is_at_the_end_of_its_range() {
    let chain = Altered::new();
    let state = chain.state();
    let orphan = keccak256(&chain.orphan);
    assert!(matches!(
        state.is_trusted(&state.header(orphan).unwrap()),
        Err(StateError::NotCanonical { .. })
    ));
    let end = state.find(BlockId::Number(LAST - 1)).unwrap();
    for at in [BlockRef::Latest, BlockRef::Hash(orphan)] {
        let asked = Asked {
            at: at.into(),
            handles: &NoHandles,
            until: None,
        };
        let ask = |to| engine(said(&state)).logs(&upgrades(to), Some(&state), &asked);
        let answer = ask(LAST - 1).unwrap();
        assert_eq!(answer.trust.values, ValueWord::Proven);
        let found = answer.at.unwrap();
        assert_eq!((found.number, found.hash), (LAST - 1, end.hash()), "{at:?}");
        assert_eq!(found.time, Some(end.timestamp()));
        assert_eq!(found.is_final, None);
        assert_eq!(card(answer).blocks.to, LAST - 1);
    }
    let mut to_final = upgrades(LAST);
    to_final.blocks.to = Some(BlockRef::Finalized.into());
    let answer = engine(said(&state)).logs(&to_final, Some(&state), &questions::newest(&NoHandles));
    let found = answer.unwrap().at.unwrap();
    let last_final = state.head().unwrap().finalized;
    assert_eq!(
        (found.hash, found.is_final),
        (last_final.hash(), Some(true))
    );

    // With no other end it is the end, and it is on no chain.
    let mut to_orphan = upgrades(LAST);
    to_orphan.blocks.to = None;
    let asked = Asked {
        at: BlockRef::Hash(orphan).into(),
        handles: &NoHandles,
        until: None,
    };
    let engine = engine(said(&state));
    let known = engine.logs(
        &upgrades(LAST),
        Some(&state),
        &questions::newest(&NoHandles),
    );
    known.unwrap();
    let error = engine.logs(&to_orphan, Some(&state), &asked);
    assert!(matches!(&error, Err(QueryError::Proof(it)) if !it.is_missing()));
}

/// The names of an old block are those of today when the node has no older
/// ones, and its logs are proven at their own block all the same.
#[test]
fn a_block_whose_names_are_gone_is_still_proven() {
    let state = state(Arc::new(RecordedHead(recording())));
    let node = codes(said(&state));
    *node.refuses.lock().unwrap() = Some(|block| {
        let state = self::state(Arc::new(RecordedHead(recording())));
        let is_newest = block == state.head().unwrap().latest.hash();
        (!is_newest).then(|| refused(-32000, "missing trie node"))
    });
    let asked = questions::newest(&NoHandles);
    let answer = engine_of(node).logs(&upgrades(LAST - 1), Some(&state), &asked);
    let answer = answer.unwrap();
    assert_eq!(answer.trust.values, ValueWord::Proven);
    assert_eq!(answer.at.unwrap().number, LAST - 1);
    let notes = &answer.trust.notes;
    assert!(
        notes
            .iter()
            .any(|it| it.contains("names are of the newest"))
    );
    assert_eq!(card(answer).event.as_deref(), Some("Upgraded"));
}

/// While the logs are checked, the node is asked whether the names still hold.
/// It can have none of what that takes, and then an answer without proof would
/// do. Receipts that do not pass are worth more: they are what is said.
#[test]
fn a_failed_check_is_said_before_what_a_node_does_not_have() {
    let chain = Altered::new();
    let state = chain.state();
    let node = codes(said(&state));
    let engine = engine_of(node.clone());
    let asked = questions::newest(&NoHandles);
    let ask = |has_wrong_receipts| {
        let ask = || engine.logs(&upgrades(LAST), Some(&state), &asked);
        // The engine learns the contract, and then asks for both at once.
        *node.refuses.lock().unwrap() = None;
        chain.has_wrong_receipts.store(false, Ordering::Relaxed);
        assert_eq!(ask().unwrap().trust.values, ValueWord::Proven);
        *node.refuses.lock().unwrap() = Some(|_| Some(refused(-32601, "method not found")));
        let has = &chain.has_wrong_receipts;
        has.store(has_wrong_receipts, Ordering::Relaxed);
        ask().unwrap_err()
    };
    let error = ask(false);
    assert!(
        matches!(&error, QueryError::Node(it) if it.failure == Failure::Unsupported),
        "{error}"
    );
    let error = ask(true);
    assert!(
        matches!(&error, QueryError::Proof(it) if !it.is_missing()),
        "{error}"
    );
}

/// The card of a contract says what was written in the last blocks, and that it
/// has storage. A node that has lost the state of those blocks is a reason to
/// take its word. A proof of the storage that does not pass is none, so it is
/// what is said.
#[test]
fn a_wrong_proof_of_storage_is_said_before_the_state_that_is_missing() {
    let ask = |has_wrong_proof, has_only_newest| {
        let chain = Altered::new();
        chain
            .has_wrong_proof
            .store(has_wrong_proof, Ordering::Relaxed);
        chain
            .has_only_newest
            .store(has_only_newest, Ordering::Relaxed);
        let (state, getters) = (chain.state(), Getters::default());
        let proofs = Proofs {
            state: &state,
            getters: &getters,
        };
        let question = proven::Question {
            chain: Chain::Hoodi,
            layouts: Vec::new(),
            block: BlockAt::default(),
            delta: proven::Baseline::Ignore,
            verb: proven::Verb::Show {
                target: proven::Target::Account(PROXY),
                check_slots: Vec::new(),
            },
        };
        let labels = Labels::open(560_048, None, None).unwrap();
        let memory = proven::Memory::default();
        proven::answer(proofs, &NoHandles, &memory, &question, &labels, None, None)
    };
    ask(false, false).unwrap();
    let kind = |said: Result<proven::Answered, Failed>| said.unwrap_err().kind;
    assert_eq!(kind(ask(false, true)), FailedKind::Missing);
    assert_eq!(kind(ask(true, true)), FailedKind::Check);
}

/// A node that is asked for the time or the number of a block could leave out
/// events. The one here panics when it is asked, and the headers say it all.
#[test]
fn the_ends_of_a_proven_range_are_read_from_checked_headers() {
    let state = state(Arc::new(RecordedHead(recording())));
    let header = |number| state.find(BlockId::Number(number)).unwrap();
    let last = header(LAST);
    let of = |blocks| {
        let answer = ask_of(&state, &[&PROXY.to_string()], blocks, said(&state));
        let answer = answer.unwrap();
        assert_eq!(answer.trust.values, ValueWord::Proven);
        let found = card(answer);
        (found.blocks.from, found.blocks.to, found.count)
    };
    let hash = |number| Some(BlockAt::from(BlockRef::Hash(header(number).hash())));
    let all = of(BlocksAsked {
        from: number(FIRST),
        to: number(LAST),
        last: None,
    });
    assert!(all.2 > 1);

    let seconds = last.timestamp() - header(FIRST).timestamp();
    for (seconds, from) in [(seconds, FIRST), (seconds - 1, FIRST + 1), (0, LAST)] {
        let found = of(BlocksAsked {
            from: None,
            to: number(LAST),
            last: Some(Last::Seconds(seconds)),
        });
        assert_eq!((found.0, found.1), (from, LAST), "{seconds} seconds");
        assert_eq!(found.2 == all.2, from == FIRST);
    }
    let named = of(BlocksAsked {
        from: hash(FIRST),
        to: hash(LAST),
        last: None,
    });
    assert_eq!(named, all);
    let to_final = of(BlocksAsked {
        from: Some(BlockRef::Finalized.into()),
        to: Some(BlockRef::Finalized.into()),
        last: None,
    });
    assert_eq!(to_final.1, state.head().unwrap().finalized.number());
}
