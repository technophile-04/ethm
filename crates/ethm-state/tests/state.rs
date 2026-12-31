//! `State` on recorded chains, and on backends that lie.
//!
//! The addresses expected here are what an explorer, `implementation()` on
//! the live beacon and the Safe deployment list say.

use std::{
    collections::BTreeSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use alloy_consensus::Header as FullHeader;
use alloy_primitives::{Address, B256, Bytes, U256, address, b256, keccak256};
use alloy_rlp::Decodable;
use ethm_core::{HintSet, LayoutSet, NeedSet, ValueGrade, prepare};
use ethm_state::{
    Anchor, BackendError, BlockId, Capabilities, Chain, CodeIdentity, Delegate, DelegationRules,
    FixtureBackend, HeadTrust, HeaderFrom, ProofBudget, ProxyPattern, RecordedBlock, RecordedHead,
    RpcUntrusted, ServedBlock, SourceRepo, State, StateBackend, StateError, StatePoint, Store,
    TrustError, TrustedHead, Want,
};
use serde_json::Value;

fn rules() -> DelegationRules {
    DelegationRules::default()
}

const PROXY: Address = address!("d5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d");
const FIRST: Address = address!("98cbc62f99ee1eac611b314712f4f80798451437");
const SECOND: Address = address!("33bea512f3cecd1327fbfdc95e1b96449cbaac66");
/// A token of the other Hoodi recording.
const TOKEN: Address = address!("79a6e25e15181f8593b6f0c77e63665429d39312");
/// Two accounts of that recording: one with no code, and one that delegates.
const NO_CODE: Address = address!("c4e4d47058471b307105451671afc559111ae204");
const DELEGATED: Address = address!("1b4b1811f172ef5c313228a1046f0264bc361c8c");
/// The block that both are recorded at.
const DELEGATED_AT: B256 =
    b256!("0ef6ceecd4f7578a4fb0e89b420b8293e1a9f0808d4c71a44d75492615639bac");
const UPGRADE: B256 = b256!("7da8d4842e295897609c9565d1c01620bc8bd68049719b064736e9e0145e5d82");
/// `keccak256("eip1967.proxy.implementation") - 1`.
const IMPLEMENTATION: B256 =
    b256!("360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc");

/// The chain a recording is of.
fn chain(name: &str) -> Chain {
    name.split('-').next().unwrap().parse().unwrap()
}

fn recording(name: &str) -> Arc<FixtureBackend> {
    let dir = format!(
        "{}/../../fixtures/chains/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    Arc::new(FixtureBackend::open(dir, chain(name)).unwrap())
}

/// A copy of a recording that a test may add blocks to.
fn copy(name: &str, test: &str) -> Arc<FixtureBackend> {
    let from = format!(
        "{}/../../fixtures/chains/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let to = std::env::temp_dir().join(format!("ethm-state-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&to);
    let mut dirs = vec![(from.into(), to.clone())];
    while let Some((from, to)) = dirs.pop() {
        let from: std::path::PathBuf = from;
        std::fs::create_dir_all(&to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let to = to.join(entry.file_name());
            if entry.path().is_dir() {
                dirs.push((entry.path(), to));
            } else {
                std::fs::copy(entry.path(), to).unwrap();
            }
        }
    }
    Arc::new(FixtureBackend::open(to, chain(name)).unwrap())
}

fn state(of: Chain, backend: Arc<dyn StateBackend>, chain: &Arc<FixtureBackend>) -> State {
    over(of, backend, chain, Arc::new(RecordedHead(chain.clone())))
}

fn over(
    of: Chain,
    backend: Arc<dyn StateBackend>,
    chain: &Arc<FixtureBackend>,
    trust: Arc<dyn TrustedHead>,
) -> State {
    // A recording is not live, so nothing is written here.
    State::new(of, backend, trust, chain.clone(), Store::new("/nowhere"))
}

fn hoodi() -> State {
    let chain = recording("hoodi-upgrade");
    state(Chain::Hoodi, chain.clone(), &chain)
}

/// The end of a block, as a point.
fn end(state: &State, number: u64) -> StatePoint {
    StatePoint::end(state.find(BlockId::Number(number)).unwrap().hash())
}

fn behind(identity: &CodeIdentity) -> (ProxyPattern, Address) {
    match identity.delegate {
        Delegate::To(target) => (target.pattern, target.address),
        other => panic!("{other:?}"),
    }
}

// --- A backend that lies ---

/// One wrong answer.
#[derive(Clone, Copy, Debug)]
enum Lie {
    HeaderByte,
    AnotherHeader,
    AnotherNumber,
    ChangedValue,
    NoTransactions,
    NoReceipts,
    ProofBalance,
    ProofValue,
    ProofOfAnother,
    ProofWithoutSlots,
    CodeByte,
    BlockOfAnother,
    /// The receipts of the upgrade, and the block before it is not there.
    NoReceiptsAfterAHole,
}

struct Liar {
    honest: Arc<FixtureBackend>,
    lie: Lie,
}

/// JSON with each string changed that `change` changes.
fn changed(json: &[u8], change: impl Fn(&mut Value)) -> Vec<u8> {
    let mut value: Value = serde_json::from_slice(json).unwrap();
    change(&mut value);
    serde_json::to_vec(&value).unwrap()
}

fn flip_last(bytes: &Bytes) -> Bytes {
    let mut bytes = bytes.to_vec();
    *bytes.last_mut().unwrap() ^= 1;
    bytes.into()
}

type Answer<T> = Result<T, BackendError>;

impl StateBackend for Liar {
    fn capabilities(&self) -> Capabilities {
        self.honest.capabilities()
    }

    fn head(&self) -> Answer<B256> {
        self.honest.head()
    }

    fn header(&self, id: BlockId) -> Answer<Bytes> {
        let rlp = self.honest.header(id)?;
        match (self.lie, id) {
            (Lie::HeaderByte, BlockId::Hash(_)) => Ok(flip_last(&rlp)),
            (Lie::AnotherHeader, BlockId::Hash(_)) | (Lie::AnotherNumber, BlockId::Number(_)) => {
                let header = FullHeader::decode(&mut rlp.as_ref()).unwrap();
                self.honest.header(BlockId::Hash(header.parent_hash))
            }
            _ => Ok(rlp),
        }
    }

    fn block(&self, hash: B256) -> Answer<ServedBlock> {
        let mut block = self.honest.block(hash)?;
        match self.lie {
            Lie::ChangedValue => {
                // The new implementation, as if the upgrade went elsewhere.
                let list = String::from_utf8(block.change_list).unwrap();
                let wrong = list.replace(
                    "33bea512f3cecd1327fbfdc95e1b96449cbaac66",
                    "33bea512f3cecd1327fbfdc95e1b96449cbaac67",
                );
                assert_ne!(list, wrong);
                block.change_list = wrong.into_bytes();
            }
            Lie::NoTransactions => block.transactions = b"[]".into(),
            Lie::NoReceipts => block.receipts = b"[]".into(),
            Lie::NoReceiptsAfterAHole => {
                let header = FullHeader::decode(&mut block.header_rlp.as_ref()).unwrap();
                match header.number {
                    4_317_228 => return Err(BackendError::NotFound("that block".into())),
                    4_317_229 => block.receipts = b"[]".into(),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(block)
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Answer<Vec<u8>> {
        let served = self.honest.proof(account, slots, at)?;
        Ok(match self.lie {
            Lie::ProofBalance => changed(&served, |proof| proof["balance"] = "0x1".into()),
            Lie::ProofValue => changed(&served, |proof| {
                for slot in proof["storageProof"].as_array_mut().unwrap() {
                    slot["value"] = "0x1234".into();
                }
            }),
            Lie::ProofOfAnother => changed(&served, |proof| {
                proof["address"] = FIRST.to_string().into();
            }),
            Lie::ProofWithoutSlots => changed(&served, |proof| {
                proof["storageProof"] = Value::Array(Vec::new());
            }),
            _ => served,
        })
    }

    fn code(&self, hash: B256, holder: Address, at: B256) -> Answer<Bytes> {
        let code = self.honest.code(hash, holder, at)?;
        Ok(match self.lie {
            Lie::CodeByte => flip_last(&code),
            _ => code,
        })
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Answer<Bytes> {
        self.honest.call(to, data, at)
    }

    fn block_of(&self, transaction: B256) -> Answer<Option<B256>> {
        match self.lie {
            Lie::BlockOfAnother => self.honest.head().map(Some),
            _ => self.honest.block_of(transaction),
        }
    }

    fn subscribe(&self, after: B256, wait: Duration) -> Answer<B256> {
        self.honest.subscribe(after, wait)
    }
}

/// Reads everything about the proxy that a card and a diff read.
fn read_all(state: &State) -> Result<(), StateError> {
    let (block, index) = state.transaction(UPGRADE)?.unwrap();
    assert_eq!((block.header.number(), index), (4_317_229, 41));
    state.find(BlockId::Number(4_317_226))?;
    // The proof of the block before the upgrade, and the code behind it.
    let before = StatePoint::end(block.header.parent_hash());
    state.slots(PROXY, &[IMPLEMENTATION.into()], before)?;
    state.balance(PROXY, before)?;
    state.code(PROXY, before)?;
    Ok(())
}

/// Nothing a backend says is used before it is checked. The checks are
/// proven by what gets through without them: an honest backend passes, and
/// each lie ends in a failed check and never in "not available".
#[test]
fn no_lie_of_a_backend_is_believed() {
    let honest = recording("hoodi-upgrade");
    read_all(&state(Chain::Hoodi, honest.clone(), &honest)).unwrap();
    for lie in [
        Lie::HeaderByte,
        Lie::AnotherHeader,
        Lie::AnotherNumber,
        Lie::ChangedValue,
        Lie::NoTransactions,
        Lie::NoReceipts,
        Lie::ProofBalance,
        Lie::ProofValue,
        Lie::ProofOfAnother,
        Lie::ProofWithoutSlots,
        Lie::CodeByte,
        Lie::BlockOfAnother,
    ] {
        let liar = Arc::new(Liar {
            honest: honest.clone(),
            lie,
        });
        let error = read_all(&state(Chain::Hoodi, liar, &honest)).expect_err(&format!("{lie:?}"));
        println!("{lie:?}: {error}");
        assert!(!error.is_missing(), "{lie:?}: {error}");
    }
}

/// A Change List is also read without its block, by itself and in a batch.
/// The header has its hash, so a wrong one is refused there too.
#[test]
fn a_wrong_change_list_alone_is_refused() {
    let honest = recording("hoodi-upgrade");
    let lying = |lie| {
        let liar = Liar {
            honest: honest.clone(),
            lie,
        };
        state(Chain::Hoodi, Arc::new(liar), &honest)
    };
    // One that lies about something else, so what is refused is the list.
    let other = lying(Lie::BlockOfAnother);
    let upgrade = other.find(BlockId::Number(4_317_229)).unwrap();
    let hash = upgrade.hash();
    assert!(other.listed(hash).unwrap().committed);

    let alone = lying(Lie::ChangedValue).listed(hash);
    let batch = lying(Lie::ChangedValue).lists(&[upgrade]);
    for error in [alone.unwrap_err(), batch.unwrap_err()] {
        let StateError::Block { block, .. } = &error else {
            panic!("{error}");
        };
        assert_eq!(*block, hash);
        assert!(!error.is_missing(), "{error}");
    }
}

/// What was emitted is read without the Change List, and the header has the
/// hash of the receipts and of the transactions too.
#[test]
fn receipts_that_a_header_does_not_commit_to_are_refused() {
    let honest = recording("hoodi-upgrade");
    let emitted = |lie| {
        let liar = Arc::new(Liar {
            honest: honest.clone(),
            lie,
        });
        let state = state(Chain::Hoodi, liar, &honest);
        let upgrade = state.find(BlockId::Number(4_317_229)).unwrap();
        state.emitted(&[upgrade])
    };
    // One that lies only about the Change List says what was emitted.
    let blocks = emitted(Lie::ChangedValue).unwrap();
    let (hash, receipt) = blocks[0].each().nth(41).unwrap();
    assert_eq!(hash, UPGRADE);
    assert!(receipt.logs.iter().any(|it| it.address == PROXY));
    for lie in [Lie::NoReceipts, Lie::NoTransactions] {
        let error = emitted(lie).map(|_| ()).unwrap_err();
        assert!(
            matches!(error, StateError::Block { .. }),
            "{lie:?}: {error}"
        );
        assert!(!error.is_missing(), "{lie:?}: {error}");
    }
}

/// Of some blocks that are read together, one that is not there says nothing of
/// one that does not hold.
#[test]
fn a_failed_check_comes_before_a_missing_block() {
    let honest = recording("hoodi-upgrade");
    let liar = Arc::new(Liar {
        honest: honest.clone(),
        lie: Lie::NoReceiptsAfterAHole,
    });
    let state = state(Chain::Hoodi, liar, &honest);
    let last = state.find(BlockId::Number(4_317_230)).unwrap();
    let headers = state.range(4_317_227, &last).unwrap();
    let missing = state.emitted(&headers[..2]).map(|_| ()).unwrap_err();
    assert!(missing.is_missing(), "{missing}");
    for error in [
        state.emitted(&headers).map(|_| ()).unwrap_err(),
        state.blocks(&headers).unwrap_err(),
    ] {
        assert!(!error.is_missing(), "{error}");
        assert!(matches!(error, StateError::Block { .. }), "{error}");
    }
}

// --- What a backend is asked for ---

/// An honest backend that remembers what it was asked for.
struct Asked {
    honest: Arc<FixtureBackend>,
    /// Whether it passes for a node.
    live: bool,
    /// The blocks whose state was asked for.
    state_at: Mutex<Vec<B256>>,
    /// How many slots each proof was asked for.
    slots: Mutex<Vec<usize>>,
    /// The blocks that were read whole.
    whole: Mutex<Vec<B256>>,
}

impl Asked {
    fn of(honest: &Arc<FixtureBackend>, live: bool) -> Arc<Self> {
        Arc::new(Self {
            honest: honest.clone(),
            live,
            state_at: Mutex::default(),
            slots: Mutex::default(),
            whole: Mutex::default(),
        })
    }
}

impl StateBackend for Asked {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            live: self.live,
            ..self.honest.capabilities()
        }
    }

    fn head(&self) -> Answer<B256> {
        self.honest.head()
    }

    fn header(&self, id: BlockId) -> Answer<Bytes> {
        self.honest.header(id)
    }

    fn block(&self, hash: B256) -> Answer<ServedBlock> {
        self.whole.lock().unwrap().push(hash);
        self.honest.block(hash)
    }

    fn change_list(&self, hash: B256) -> Answer<Vec<u8>> {
        self.honest.change_list(hash)
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Answer<Vec<u8>> {
        self.state_at.lock().unwrap().push(at);
        self.slots.lock().unwrap().push(slots.len());
        self.honest.proof(account, slots, at)
    }

    fn code(&self, hash: B256, holder: Address, at: B256) -> Answer<Bytes> {
        self.state_at.lock().unwrap().push(at);
        self.honest.code(hash, holder, at)
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Answer<Bytes> {
        self.honest.call(to, data, at)
    }

    fn block_of(&self, transaction: B256) -> Answer<Option<B256>> {
        self.honest.block_of(transaction)
    }

    fn subscribe(&self, after: B256, wait: Duration) -> Answer<B256> {
        self.honest.subscribe(after, wait)
    }
}

/// What a card does. The Change Lists say that nothing in the last blocks
/// changed what a contract runs, so what is proven at the head held before
/// them too. To ask a node for state from before them costs a request that
/// is refused by one that keeps no old state.
#[test]
fn what_is_proven_at_the_head_is_not_asked_for_again_some_blocks_before() {
    let chain = recording("hoodi-views");
    let asked = Asked::of(&chain, false);
    let state = state(Chain::Hoodi, asked.clone(), &chain);
    let head = state.find(BlockId::Latest).unwrap();
    let identity = state
        .code_identity(TOKEN, StatePoint::end(head.hash()), &rules())
        .unwrap();
    let at_head = asked.state_at.lock().unwrap().len();
    assert!(at_head > 0);

    let recent = state.recent(&head, 4).unwrap();
    assert_eq!(recent.len(), 4);
    for listed in &recent {
        let timeline = state.code_timeline(TOKEN, listed, &rules()).unwrap();
        assert_eq!(timeline, [(0, identity)]);
    }
    assert_eq!(asked.state_at.lock().unwrap().len(), at_head);
    // And no block was read whole to find that out.
    assert_eq!(asked.whole.lock().unwrap().len(), 0);
}

/// Nodes refuse a proof of too many slots, so what is read ahead is asked
/// for in as many proofs as when it is read.
#[test]
fn what_is_read_ahead_is_asked_for_in_proofs_a_node_gives() {
    let chain = recording("hoodi-upgrade");
    let asked = Asked::of(&chain, false);
    let state = state(Chain::Hoodi, asked.clone(), &chain);
    let places = (0..201).map(|slot| (PROXY, U256::from(slot))).collect();
    let reader = state.at(end(&state, 4_317_230)).unwrap();
    let read = reader.fetch_ahead(&places, &BTreeSet::from([FIRST]));
    read.unwrap();
    let mut sizes = asked.slots.lock().unwrap().clone();
    sizes.sort_unstable();
    assert_eq!(sizes, [0, 1, 100, 100]);
}

/// A Change List is read without the rest of its block, and says the same.
#[test]
fn a_change_list_alone_is_the_one_of_the_whole_block() {
    let chain = recording("hoodi-upgrade");
    let state = state(Chain::Hoodi, chain.clone(), &chain);
    let head = state.find(BlockId::Latest).unwrap();
    for listed in state.recent(&head, 4).unwrap() {
        let block = state.block(listed.header.hash()).unwrap();
        assert_eq!(listed.change_list.hash(), block.input.change_list().hash());
        assert_eq!(
            (listed.committed, listed.trusted, &listed.header),
            (block.committed, block.trusted, &block.header)
        );
        // Whoever changed or logged something may be told more of by the
        // whole block. A filter can say so of others too, but not of most.
        let logs = block.input.txs().iter().flat_map(|tx| &tx.logs);
        assert!(logs.into_iter().all(|log| listed.may_concern(log.address)));
        let accounts = listed.change_list.accounts().iter();
        let changed = accounts.filter(|changed| !changed.storage_changes.is_empty());
        assert!(changed.into_iter().all(|it| listed.may_concern(it.address)));
        let nobody = (0..100u8).map(Address::repeat_byte);
        assert!(
            nobody
                .filter(|account| listed.may_concern(*account))
                .count()
                < 50
        );
    }
}

// --- Trust ---

/// The bytes match the header all the same. Without a trusted head that says
/// nothing about the chain, so no value may be graded `chain`.
#[test]
fn nothing_is_graded_chain_under_a_header_nobody_vouches_for() {
    let chain = recording("hoodi-upgrade");
    let hash = chain.head().unwrap();
    let trusted = state(Chain::Hoodi, chain.clone(), &chain)
        .block(hash)
        .unwrap();
    assert!(trusted.trusted && trusted.committed);
    assert_eq!(trusted.input.value(), ValueGrade::Chain);

    let state = over(Chain::Hoodi, chain.clone(), &chain, Arc::new(RpcUntrusted));
    assert!(!state.head().unwrap().trusted);
    let block = state.block(hash).unwrap();
    assert!(!block.trusted && block.committed);
    assert_ne!(block.input.value(), ValueGrade::Chain);
}

/// Who vouches for the hash of a recorded block decides what its values are
/// worth. A word this build does not know is not taken for a good one.
#[test]
fn an_unknown_word_for_who_vouches_is_refused() {
    let file = include_bytes!("../../../fixtures/blocks/hoodi-4318120-geth.json");
    let read = |word: Value| {
        let file = changed(file, |block| block["header_from"] = word.clone());
        let block = RecordedBlock::read(&file).map_err(|error| error.to_string())?;
        Ok::<_, String>((block.header_from, block.check().unwrap().0.value()))
    };
    assert_eq!(
        read("light client".into()),
        Ok((HeaderFrom::LightClient, ValueGrade::Chain))
    );
    assert_eq!(
        read("rpc".into()),
        Ok((HeaderFrom::Rpc, ValueGrade::Unverified))
    );
    for word in [
        "typo".into(),
        "RPC".into(),
        "".into(),
        Value::Null,
        1.into(),
    ] {
        assert!(
            read(word.clone()).unwrap_err().contains("header_from"),
            "{word}"
        );
    }
}

/// The fork-time rule: a header from after the fork always has the
/// commitment, so one without it is a failed check and not an old block.
#[test]
fn a_header_after_the_fork_without_the_commitment_is_refused() {
    struct Without(Arc<FixtureBackend>, u64);
    impl StateBackend for Without {
        fn header(&self, id: BlockId) -> Answer<Bytes> {
            let rlp = self.0.header(id)?;
            let header = FullHeader::decode(&mut rlp.as_ref()).unwrap();
            // The fields after the commitment go too: it is a header from
            // before the fork in all but its time.
            Ok(alloy_rlp::encode(FullHeader {
                timestamp: self.1,
                block_access_list_hash: None,
                slot_number: None,
                ..header
            })
            .into())
        }
        fn capabilities(&self) -> Capabilities {
            self.0.capabilities()
        }
        fn head(&self) -> Answer<B256> {
            self.0.head()
        }
        fn block(&self, hash: B256) -> Answer<ServedBlock> {
            self.0.block(hash)
        }
        fn proof(&self, account: Address, slots: &[U256], at: B256) -> Answer<Vec<u8>> {
            self.0.proof(account, slots, at)
        }
        fn code(&self, hash: B256, holder: Address, at: B256) -> Answer<Bytes> {
            self.0.code(hash, holder, at)
        }
        fn call(&self, to: Address, data: &[u8], at: B256) -> Answer<Bytes> {
            self.0.call(to, data, at)
        }
        fn block_of(&self, transaction: B256) -> Answer<Option<B256>> {
            self.0.block_of(transaction)
        }
        fn subscribe(&self, after: B256, wait: Duration) -> Answer<B256> {
            self.0.subscribe(after, wait)
        }
    }
    let chain = recording("hoodi-upgrade");
    // Mainnet's fork: epoch 505,600 of 384 seconds after genesis.
    let fork = 1_606_824_023 + 505_600 * 384;
    for (of, at, taken) in [
        (Chain::Mainnet, fork - 1, true),
        (Chain::Mainnet, fork, false),
        (Chain::Hoodi, 1_797_361_944, false),
        (Chain::Sepolia, 1_791_294_816, false),
    ] {
        let backend = Arc::new(Without(chain.clone(), at));
        let state = over(of, backend, &chain, Arc::new(RpcUntrusted));
        let header = state.find(BlockId::Latest);
        assert_eq!(header.is_ok(), taken, "{of} at {at}");
        if let Err(error) = header {
            assert!(matches!(error, StateError::NoCommitment { .. }), "{error}");
        }
    }
}

/// A backend owes one answer for each thing it is asked in a batch. When it
/// gives fewer, what it left out is a failed request: no other answer takes
/// its place, and nothing follows about the chain.
#[test]
fn an_answer_left_out_of_a_batch_is_a_failed_request() {
    struct Short(Arc<FixtureBackend>, usize);
    impl StateBackend for Short {
        fn fetch_batch(&self, wants: &[Want], patience: Option<Duration>) -> Vec<Answer<Bytes>> {
            let mut answers = self.0.fetch_batch(wants, patience);
            answers.truncate(self.1);
            answers
        }
        fn capabilities(&self) -> Capabilities {
            self.0.capabilities()
        }
        fn head(&self) -> Answer<B256> {
            self.0.head()
        }
        fn header(&self, id: BlockId) -> Answer<Bytes> {
            self.0.header(id)
        }
        fn block(&self, hash: B256) -> Answer<ServedBlock> {
            self.0.block(hash)
        }
        fn proof(&self, account: Address, slots: &[U256], at: B256) -> Answer<Vec<u8>> {
            self.0.proof(account, slots, at)
        }
        fn code(&self, hash: B256, holder: Address, at: B256) -> Answer<Bytes> {
            self.0.code(hash, holder, at)
        }
        fn call(&self, to: Address, data: &[u8], at: B256) -> Answer<Bytes> {
            self.0.call(to, data, at)
        }
        fn block_of(&self, transaction: B256) -> Answer<Option<B256>> {
            self.0.block_of(transaction)
        }
        fn subscribe(&self, after: B256, wait: Duration) -> Answer<B256> {
            self.0.subscribe(after, wait)
        }
    }
    let left_out = |error: StateError| {
        let is_it = matches!(&error, StateError::Backend(BackendError::Unreachable { problem, .. })
            if problem == "left out an answer of a batch");
        assert!(is_it, "{error}");
    };
    let chain = recording("hoodi-upgrade");
    let at = end(&hoodi(), 4_317_230);
    for gives in 0..2 {
        // Two headers are asked for, whoever says which.
        let trusts: [Arc<dyn TrustedHead>; 2] = [
            Arc::new(RpcUntrusted),
            Arc::new(RecordedHead(chain.clone())),
        ];
        for trust in trusts {
            let backend = Arc::new(Short(chain.clone(), gives));
            let state = over(Chain::Hoodi, backend, &chain, trust);
            left_out(state.head().unwrap_err());
        }
    }
    // The proof of an account, and its code.
    let state = state(Chain::Hoodi, Arc::new(Short(chain.clone(), 0)), &chain);
    left_out(state.code_identity(PROXY, at, &rules()).unwrap_err());
}

// --- Code identity ---

/// The proxy is created in 4,317,225 and upgraded in transaction 41 of
/// 4,317,229, so the code it runs depends on the block and on the index.
#[test]
fn a_proxy_is_followed_at_the_exact_block_and_index() {
    let state = hoodi();
    let at = |point| state.code_identity(PROXY, point, &rules()).unwrap();
    assert!(!at(end(&state, 4_317_224)).has_code());
    let first = (ProxyPattern::Erc1967, FIRST);
    let second = (ProxyPattern::Erc1967, SECOND);
    for number in 4_317_225..=4_317_228 {
        assert_eq!(behind(&at(end(&state, number))), first, "{number}");
    }
    let upgrade = end(&state, 4_317_229);
    assert_eq!(behind(&at(upgrade)), second);
    // Transaction 41 has block access index 42.
    let after = |after| StatePoint { after, ..upgrade };
    assert_eq!(behind(&at(after(41))), first);
    assert_eq!(behind(&at(after(42))), second);

    let block = state.block(upgrade.block).unwrap();
    let steps: Vec<_> = state
        .code_timeline(PROXY, &block, &rules())
        .unwrap()
        .iter()
        .map(|(idx, identity)| (*idx, behind(identity)))
        .collect();
    assert_eq!(steps, [(0, first), (42, second)]);
}

/// This beacon is verified, and its source has one address named
/// `_implementation`. That is a name and not a proof of what
/// `implementation()` returns, so it is not used.
#[test]
fn a_safe_is_followed_and_a_beacon_is_not_guessed_at() {
    let chain = recording("sepolia-proxies");
    let state = state(Chain::Sepolia, chain.clone(), &chain);
    let at = StatePoint::end(chain.head().unwrap());
    let beacon = state
        .code_identity(
            address!("aece9b65ee4355b942c61ebfdb3ba45e9a34849b"),
            at,
            &rules(),
        )
        .unwrap();
    assert_eq!(
        beacon.delegate,
        Delegate::Unresolved {
            pattern: ProxyPattern::Beacon,
            ask: address!("138cabe184d6f519f61fe47aca8b275e2809e7ac"),
        }
    );
    assert_eq!(beacon.running(), None);

    let safe = state
        .code_identity(
            address!("341d185ab88f56e45ad59f0cb4ceeed0f1fb6582"),
            at,
            &rules(),
        )
        .unwrap();
    // SafeL2 1.4.1.
    let singleton = address!("29fcB43b46531BcA003ddC8FCB67FFE91900C762");
    assert_eq!(behind(&safe), (ProxyPattern::Safe, singleton));

    // Another reader of the same chain, whose rules do not have it. What
    // one is told says nothing to the other.
    let none = DelegationRules::parse(br#"{"delegation":1,"rules":[]}"#).unwrap();
    let account = safe.account;
    let other = state.code_identity(account, at, &none).unwrap();
    assert_eq!(other.delegate, Delegate::None);
    assert_eq!(state.code_identity(account, at, &rules()).unwrap(), safe);
}

// --- Values ---

/// Before the upgrade, inside its block and after it.
#[test]
fn a_slot_is_read_at_a_point_inside_a_block() {
    let state = hoodi();
    let upgrade = end(&state, 4_317_229);
    let read = |after| {
        let point = StatePoint { after, ..upgrade };
        let values = state.slots(PROXY, &[IMPLEMENTATION.into()], point);
        Address::from_word(values.unwrap()[0].into())
    };
    assert_eq!(read(41), FIRST);
    assert_eq!(read(42), SECOND);
    assert_eq!(read(u32::MAX), read(42));
}

/// The values of an older block are asked for after a newer one was read,
/// which is what a daemon does all day.
#[test]
fn a_warm_reader_gives_no_value_from_later_in_the_same_block() {
    let state = hoodi();
    let upgrade = end(&state, 4_317_229);
    let first = StatePoint {
        after: 1,
        ..upgrade
    };
    // The block after the upgrade, and a proof at the end of the upgrade's
    // block. Transaction 41 comes later than index 1.
    state.block(end(&state, 4_317_230).block).unwrap();
    assert_eq!(
        behind(&state.code_identity(PROXY, upgrade, &rules()).unwrap()),
        (ProxyPattern::Erc1967, SECOND)
    );
    assert_eq!(
        behind(&state.code_identity(PROXY, first, &rules()).unwrap()),
        (ProxyPattern::Erc1967, FIRST)
    );
}

/// What a budget buys is counted from what is needed. If it were counted
/// from what is fetched, a warm reader would answer more than a cold one.
#[test]
fn a_budget_buys_the_same_values_warm_and_cold() {
    let read = |state: &State, budget| {
        let block = state.block(end(state, 4_317_229).block).unwrap();
        let (layouts, hints) = (LayoutSet::empty(), HintSet::new(Vec::new()));
        let prepared = prepare(&block.input, &layouts, &hints);
        let prestate = state
            .prestate(&block, &prepared.needs(), &[], budget)
            .unwrap();
        prepared.decode(&prestate).encode()
    };
    let small = ProofBudget {
        accounts: 1,
        slots: 1,
    };
    let cold = read(&hoodi(), small);
    let warm = hoodi();
    let all = read(&warm, ProofBudget::TAIL);
    assert_ne!(cold, all, "the small budget bought everything");
    assert_eq!(read(&warm, small), cold);
}

#[test]
fn an_ens_name_is_resolved_at_the_block_being_read() {
    let chain = recording("mainnet-ens");
    let state = state(Chain::Mainnet, chain.clone(), &chain);
    let at = chain.head().unwrap();
    // The ENS DAO's wallet, as the ENS app shows it.
    let wallet = address!("FE89cc7aBB2C4183683ab71653C4cdc9B02D44b7");
    assert_eq!(state.resolve_name("ens.eth", at).unwrap(), Some(wallet));
}

/// Every bit of a Hoodi recording holds under the name of another chain,
/// so only the recording can say that it is not of that one.
#[test]
fn a_recording_opens_only_as_the_network_it_is_of() {
    let dir = format!(
        "{}/../../fixtures/chains/hoodi-upgrade",
        env!("CARGO_MANIFEST_DIR")
    );
    let error = FixtureBackend::open(dir, Chain::Mainnet).err().unwrap();
    assert!(error.to_string().contains("hoodi"), "{error}");

    copy("hoodi-upgrade", "unnamed");
    let dir = std::env::temp_dir().join(format!("ethm-state-unnamed-{}", std::process::id()));
    std::fs::remove_file(dir.join("recording.json")).unwrap();
    assert!(FixtureBackend::open(dir, Chain::Hoodi).is_err());
}

/// Two accounts have the same code, and only the second is verified.
#[test]
fn no_source_for_one_account_says_nothing_about_another() {
    struct Second(Arc<FixtureBackend>);
    impl SourceRepo for Second {
        fn fetch(&self, id: u64, at: Address, hash: B256) -> Answer<Option<Vec<u8>>> {
            if at == PROXY {
                self.0.fetch(id, at, hash)
            } else {
                Ok(None)
            }
        }
    }
    let chain = recording("hoodi-upgrade");
    let state = State::new(
        Chain::Hoodi,
        chain.clone(),
        Arc::new(RecordedHead(chain.clone())),
        Arc::new(Second(chain.clone())),
        Store::new("/nowhere"),
    );
    let code = state.code_hash(PROXY, end(&state, 4_317_230)).unwrap();
    assert!(state.source(FIRST, code).unwrap().is_none());
    assert!(state.source(PROXY, code).unwrap().is_some());
}

/// Source is asked for by address while the code hash is still being proven.
/// That answer is the only one asked for, and it is worth nothing when it is
/// for other code.
#[test]
fn source_that_was_fetched_ahead_is_held_against_the_code_that_is_there() {
    struct Ahead {
        chain: Arc<FixtureBackend>,
        /// The code whose source it has.
        of: B256,
        asked: Mutex<Vec<&'static str>>,
    }
    impl SourceRepo for Ahead {
        fn fetch(&self, id: u64, at: Address, hash: B256) -> Answer<Option<Vec<u8>>> {
            self.asked.lock().unwrap().push("with the hash");
            self.chain.fetch(id, at, hash)
        }

        fn fetch_ahead(&self, id: u64, at: Address) -> Option<Answer<Option<Vec<u8>>>> {
            self.asked.lock().unwrap().push("ahead");
            Some(self.chain.fetch(id, at, self.of))
        }
    }
    let chain = recording("hoodi-upgrade");
    let recorded = state(Chain::Hoodi, chain.clone(), &chain);
    let at = end(&recorded, 4_317_230);
    let hash = |account| recorded.code_hash(account, at).unwrap();
    for (of, found) in [(hash(PROXY), true), (hash(SECOND), false)] {
        assert!(chain.fetch(0, PROXY, of).unwrap().is_some());
        let sources = Arc::new(Ahead {
            chain: chain.clone(),
            of,
            asked: Mutex::default(),
        });
        let dir = format!("ethm-state-ahead-{found}-{}", std::process::id());
        let dir = std::env::temp_dir().join(dir);
        let _ = std::fs::remove_dir_all(&dir);
        let state = State::new(
            Chain::Hoodi,
            Asked::of(&chain, true),
            Arc::new(RecordedHead(chain.clone())),
            sources.clone(),
            Store::new(&dir),
        );
        state.source_ahead(PROXY);
        let source = state.source(PROXY, hash(PROXY)).unwrap();
        assert_eq!(source.is_some(), found);
        assert_eq!(*sources.asked.lock().unwrap(), ["ahead"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A node that keeps no old state refuses the proof. What the Change List of
/// the block before says is known all the same, and only the rest is missing.
#[test]
fn a_refused_proof_takes_no_known_value_out_of_the_prestate() {
    let chain = recording("hoodi-upgrade");
    let node = Flaky::of(&chain);
    let state = state(Chain::Hoodi, node.clone(), &chain);
    let upgrade = end(&state, 4_317_229).block;
    let next = state.listed(end(&state, 4_317_230).block).unwrap();
    let (known, unknown) = (IMPLEMENTATION.into(), U256::from(0x1234));
    let needs = NeedSet {
        slots: vec![(PROXY, known), (PROXY, unknown)],
        codes: Vec::new(),
    };
    let read = || {
        let budget = ProofBudget::TAIL;
        let prestate = state.prestate(&next, &needs, &[PROXY], budget).unwrap();
        [known, unknown].map(|slot| prestate.slot(PROXY, slot))
    };
    node.pruned.store(true, Ordering::Relaxed);
    assert_eq!(read(), [None, None]);
    state.listed(upgrade).unwrap();
    assert_eq!(read(), [Some(SECOND.into_word().into()), None]);
}

/// A running node that proves the state of recent blocks and not of old
/// ones: it refuses, or it takes longer than anyone waits.
struct Forgets {
    honest: Arc<FixtureBackend>,
    refuses: bool,
    asked: AtomicUsize,
}

const PATIENCE: Duration = Duration::from_millis(40);

impl StateBackend for Forgets {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            live: true,
            name: "the node".into(),
        }
    }
    fn head(&self) -> Answer<B256> {
        self.honest.head()
    }
    fn header(&self, id: BlockId) -> Answer<Bytes> {
        self.honest.header(id)
    }
    fn block(&self, hash: B256) -> Answer<ServedBlock> {
        self.honest.block(hash)
    }
    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Answer<Vec<u8>> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        if self.refuses {
            return Err(BackendError::TooOld("the node refused eth_getProof".into()));
        }
        self.honest.proof(account, slots, at)
    }
    fn code(&self, hash: B256, holder: Address, at: B256) -> Answer<Bytes> {
        self.honest.code(hash, holder, at)
    }
    fn call(&self, to: Address, data: &[u8], at: B256) -> Answer<Bytes> {
        self.honest.call(to, data, at)
    }
    fn block_of(&self, transaction: B256) -> Answer<Option<B256>> {
        self.honest.block_of(transaction)
    }
    fn subscribe(&self, after: B256, wait: Duration) -> Answer<B256> {
        self.honest.subscribe(after, wait)
    }
    fn patience(&self) -> Option<Duration> {
        Some(PATIENCE)
    }
    fn fetch_batch(&self, wants: &[Want], patience: Option<Duration>) -> Vec<Answer<Bytes>> {
        match patience {
            // It works on the proof, and whoever asked hangs up.
            Some(patience) if !self.refuses => {
                self.asked.fetch_add(1, Ordering::Relaxed);
                assert_eq!(patience, PATIENCE);
                let late = BackendError::TooOld("the node gave no proof of it".into());
                vec![Err(late); wants.len()]
            }
            _ => wants
                .iter()
                .map(|want| match want {
                    Want::Header(id) => self.header(*id),
                    Want::Proof { account, slots, at } => {
                        self.proof(*account, slots, *at).map(Bytes::from)
                    }
                    other => panic!("{other:?}"),
                })
                .collect(),
        }
    }
}

/// State from too long ago is refused once and for all of it. A command asks
/// for one block's state many times over, and used to wait for each.
#[test]
fn old_state_that_a_node_does_not_have_is_asked_for_once() {
    for refuses in [true, false] {
        let chain = copy("hoodi-upgrade", &format!("forgets-{refuses}"));
        let mut head = chain.head().unwrap();
        let read = end(&hoodi(), 4_317_230);
        assert_eq!(read.block, head);
        let node = Arc::new(Forgets {
            honest: chain.clone(),
            refuses,
            asked: AtomicUsize::new(0),
        });
        // A command can name a block by its hash, and then nobody has asked
        // for the head yet.
        let slots = |knows_head: bool| {
            let state = over(
                Chain::Hoodi,
                node.clone(),
                &chain,
                Arc::new(RecordedHead(chain.clone())),
            );
            if knows_head {
                state.find(BlockId::Latest).unwrap();
            }
            let one = || state.slots(PROXY, &[IMPLEMENTATION.into()], read);
            [one(), one()].map(|it| it.map_err(|error| (error.is_too_old(), error)))
        };
        for behind in 1..=41 {
            head = chain.add_child(head, b"[]", &format!("{behind}")).unwrap();
            // The newest blocks are at hand everywhere, so a node that refuses
            // them is wrong. Those of a `tail` are waited for as long as it
            // takes, and older ones are not.
            let (is_there, is_too_old) = match behind {
                8 => (!refuses, false),
                9 | 40 => (!refuses, true),
                41 => (false, true),
                _ => continue,
            };
            chain.set_heads(head, read.block);
            for knows_head in [true, false] {
                let before = node.asked.load(Ordering::Relaxed);
                for answer in slots(knows_head) {
                    if is_there {
                        let values = answer.unwrap();
                        assert_eq!(Address::from_word(values[0].into()), SECOND);
                        continue;
                    }
                    let (said_too_old, error) = answer.unwrap_err();
                    assert!(error.is_missing(), "{behind}: {error}");
                    assert_eq!(said_too_old, is_too_old, "{behind}: {error}");
                    let text = error.to_string();
                    let says = format!(
                        "the state at block 4317230, {behind} blocks behind the head: the node "
                    );
                    assert_eq!(text.starts_with(&says), is_too_old, "{text}");
                }
                if is_too_old && !is_there {
                    assert_eq!(node.asked.load(Ordering::Relaxed), before + 1);
                }
            }
        }
    }
}

/// Code that is known can decide what an account runs: no code is nothing,
/// and an account that delegates (EIP-7702) names the other one in it. The
/// slots of a proxy are not needed then, so nobody is asked for them.
#[test]
fn known_code_that_decides_needs_no_node() {
    let chain = recording("hoodi-views");
    let node = Flaky::of(&chain);
    let state = state(Chain::Hoodi, node.clone(), &chain);
    let at = StatePoint::end(DELEGATED_AT);
    let target = Address::from_slice(&state.code(DELEGATED, at).unwrap()[3..]);
    state.code_hash(target, at).unwrap();
    state.code_hash(NO_CODE, at).unwrap();
    state.code(TOKEN, at).unwrap();

    node.away.store(true, Ordering::Relaxed);
    let identity = |account| state.code_identity(account, at, &rules());
    assert_eq!(identity(NO_CODE).unwrap().delegate, Delegate::None);
    assert_eq!(
        behind(&identity(DELEGATED).unwrap()),
        (ProxyPattern::Delegation, target)
    );
    // Code that does not decide is no answer without the slots.
    let error = identity(TOKEN).unwrap_err();
    assert!(error.is_missing(), "{error}");
}

// --- A source of trust that has trouble ---

fn away(endpoint: &str) -> BackendError {
    BackendError::Unreachable {
        endpoint: endpoint.into(),
        problem: "HTTP 429".into(),
    }
}

/// Says what a test tells it to.
struct Says(Mutex<Result<Option<Anchor>, TrustError>>);

impl TrustedHead for Says {
    fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
        self.0.lock().unwrap().clone()
    }

    fn at_hand(&self) -> Option<Anchor> {
        None
    }

    fn trust(&self) -> HeadTrust {
        HeadTrust::Unchecked
    }
}

/// Has this at hand, and nobody may ask it for more.
struct Holds(Option<Anchor>);

impl TrustedHead for Holds {
    fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
        panic!("it was asked for a head")
    }

    fn at_hand(&self) -> Option<Anchor> {
        self.0
    }

    fn trust(&self) -> HeadTrust {
        HeadTrust::Recorded
    }
}

/// Who does not wait for a trusted head uses the one that is there. It can be
/// some blocks behind the block that is asked about, and then nothing vouches
/// for that one.
#[test]
fn only_a_head_that_is_at_hand_is_used_beside_an_answer() {
    let chain = recording("hoodi-upgrade");
    let (latest, finalized) = chain.heads().unwrap();
    let with = |held| {
        let state = over(Chain::Hoodi, chain.clone(), &chain, Arc::new(Holds(held)));
        state.at_hand()
    };
    let trusts = |state: &State, hash| {
        let header = state.header(hash).unwrap();
        let lists = state.lists(std::slice::from_ref(&header)).unwrap();
        assert_eq!(lists[0].trusted, state.is_trusted(&header).unwrap());
        lists[0].trusted
    };
    let held = with(Some(Anchor { latest, finalized }));
    assert!(trusts(&held, latest) && trusts(&held, finalized));
    let behind = with(Some(Anchor {
        latest: finalized,
        finalized,
    }));
    assert!(trusts(&behind, finalized) && !trusts(&behind, latest));
    assert!(!trusts(&with(None), latest));
}

/// Nobody to ask is one thing. Something forged is another, and an answer
/// "unverified" would hide it.
#[test]
fn a_refused_head_is_a_failed_check_and_an_unreachable_one_is_not() {
    let chain = recording("hoodi-upgrade");
    let says = Arc::new(Says(Mutex::new(Err(TrustError::Refused {
        what: "a head update",
        why: "invalid signature".into(),
    }))));
    let state = over(Chain::Hoodi, chain.clone(), &chain, says.clone());
    let error = state.head().unwrap_err();
    assert!(!error.is_missing(), "{error}");
    assert!(error.to_string().contains("invalid signature"), "{error}");
    assert!(state.block(chain.head().unwrap()).is_err());

    *says.0.lock().unwrap() = Err(away("the beacon node").into());
    let head = state.head().unwrap();
    assert!(!head.trusted);
    assert!(head.problem.unwrap().contains("the beacon node"));
}

/// The committees go on and the node serves none of their blocks. The last
/// one it had is a fine head for a moment, and not for good.
#[test]
fn an_old_head_stands_in_for_a_missing_one_only_for_a_while() {
    let chain = recording("hoodi-upgrade");
    let (latest, finalized) = chain.heads().unwrap();
    let anchor = |latest, finalized| Ok(Some(Anchor { latest, finalized }));
    let says = Arc::new(Says(Mutex::new(anchor(latest, finalized))));
    let state = over(Chain::Hoodi, chain.clone(), &chain, says.clone());
    let sign = |latest, finalized| {
        *says.0.lock().unwrap() = anchor(latest, finalized);
        state.head().unwrap()
    };
    let unknown = |of: u8| B256::repeat_byte(of);
    assert_eq!(state.head().unwrap().latest.number(), 4_317_230);

    let head = sign(unknown(1), finalized);
    assert_eq!((head.latest.hash(), head.problem), (latest, None));
    let head = sign(unknown(2), finalized);
    assert_eq!(head.latest.hash(), latest);
    assert!(head.problem.unwrap().contains("last 2 signed blocks"));
    for of in 3..=20 {
        sign(unknown(of), finalized);
    }
    let head = sign(unknown(21), finalized);
    assert_eq!(head.latest.hash(), finalized);
    assert!(head.trusted && head.problem.is_some());

    // A head that is served ends it.
    assert_eq!(sign(latest, finalized).problem, None);
    // Another block is final, so the old head is at least an epoch old.
    let next = state.find(BlockId::Number(4_317_227)).unwrap().hash();
    let head = sign(unknown(1), next);
    assert_eq!(head.latest.hash(), next);
    assert!(head.problem.is_some());
}

// --- Reorgs ---

/// An answer that fails now and then, as public nodes do.
struct Flaky {
    honest: Arc<FixtureBackend>,
    away: AtomicBool,
    /// Whether it keeps no state to prove.
    pruned: AtomicBool,
}

impl Flaky {
    fn of(honest: &Arc<FixtureBackend>) -> Arc<Self> {
        Arc::new(Self {
            honest: honest.clone(),
            away: AtomicBool::new(false),
            pruned: AtomicBool::new(false),
        })
    }

    fn ask<T>(&self, answer: Answer<T>) -> Answer<T> {
        if self.away.load(Ordering::Relaxed) {
            return Err(away("the node"));
        }
        answer
    }
}

impl StateBackend for Flaky {
    fn capabilities(&self) -> Capabilities {
        self.honest.capabilities()
    }
    fn head(&self) -> Answer<B256> {
        self.ask(self.honest.head())
    }
    fn header(&self, id: BlockId) -> Answer<Bytes> {
        self.ask(self.honest.header(id))
    }
    fn block(&self, hash: B256) -> Answer<ServedBlock> {
        self.ask(self.honest.block(hash))
    }
    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Answer<Vec<u8>> {
        if self.pruned.load(Ordering::Relaxed) {
            return Err(BackendError::NotFound("that state".into()));
        }
        self.ask(self.honest.proof(account, slots, at))
    }
    fn code(&self, hash: B256, holder: Address, at: B256) -> Answer<Bytes> {
        self.ask(self.honest.code(hash, holder, at))
    }
    fn call(&self, to: Address, data: &[u8], at: B256) -> Answer<Bytes> {
        self.ask(self.honest.call(to, data, at))
    }
    fn block_of(&self, transaction: B256) -> Answer<Option<B256>> {
        self.ask(self.honest.block_of(transaction))
    }
    fn subscribe(&self, after: B256, wait: Duration) -> Answer<B256> {
        self.ask(self.honest.subscribe(after, wait))
    }
}

/// `is_canonical` answers "no" only when another block is there.
#[test]
fn a_node_that_does_not_answer_is_no_reorg() {
    let chain = copy("hoodi-upgrade", "flaky");
    let (latest, finalized) = chain.heads().unwrap();
    let node = Flaky::of(&chain);
    // Its own head is all there is, so each question goes to it.
    let state = over(Chain::Hoodi, node.clone(), &chain, Arc::new(RpcUntrusted));
    let old = end(&state, 4_317_228).block;
    node.away.store(true, Ordering::Relaxed);
    let error = state.is_canonical(4_317_228, old).unwrap_err();
    assert!(error.is_missing(), "{error}");
    node.away.store(false, Ordering::Relaxed);
    assert!(state.is_canonical(4_317_228, old).unwrap());

    // A node behind a balancer that is a block behind the last one asked.
    let parent = state.header(latest).unwrap().parent_hash();
    chain.set_heads(parent, finalized);
    assert_eq!(state.head().unwrap().latest.number(), 4_317_229);
    assert!(state.is_canonical(4_317_230, latest).unwrap());
    // And one where the block is really gone.
    let other = chain.add_child(old, b"[]", "other").unwrap();
    chain.set_heads(other, finalized);
    assert!(!state.is_canonical(4_317_230, latest).unwrap());
    assert!(!state.is_canonical(4_317_229, parent).unwrap());
}

/// Both blocks were the head for some time. When one of them is final, the
/// other was never on the chain.
#[test]
fn a_block_that_lost_to_its_sibling_is_no_longer_trusted() {
    let chain = copy("hoodi-upgrade", "sibling");
    let (latest, finalized) = chain.heads().unwrap();
    let one = chain.add_child(latest, b"[]", "one").unwrap();
    let other = chain.add_child(latest, b"[]", "other").unwrap();
    let next = chain.add_child(other, b"[]", "next").unwrap();
    let state = state(Chain::Hoodi, chain.clone(), &chain);
    let number = 4_317_231;

    chain.set_heads(one, finalized);
    let orphan = state.header(one).unwrap();
    assert!(state.block(one).unwrap().trusted);
    assert!(state.is_canonical(number, one).unwrap());

    // At once and after it is final.
    for (head, last) in [(other, finalized), (next, finalized), (next, other)] {
        chain.set_heads(head, last);
        assert!(state.block(other).unwrap().trusted);
        assert!(!state.is_canonical(number, one).unwrap());
        let error = state.is_trusted(&orphan).unwrap_err();
        assert!(matches!(error, StateError::NotCanonical { .. }), "{error}");
        assert!(state.block(one).is_err());
        // What is before both of them stays.
        assert!(state.is_canonical(number - 1, latest).unwrap());
    }
}

/// A head that moves to another branch takes its blocks off the chain, and
/// what was read from them is not an answer about the new one.
#[test]
fn a_reorg_takes_blocks_off_the_chain() {
    let chain = copy("hoodi-upgrade", "reorg");
    let (latest, finalized) = chain.heads().unwrap();
    let slot = U256::from(51);
    let list = |value: u8| {
        serde_json::to_vec(&serde_json::json!([{
            "address": PROXY,
            "storageChanges": [{
                "slot": format!("{slot:#x}"),
                "slotChanges": [{ "blockAccessIndex": "0x0", "postValue": format!("{value:#x}") }],
            }],
            "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
        }]))
        .unwrap()
    };
    let one = chain.add_child(latest, &list(1), "one").unwrap();
    let other = chain.add_child(latest, &list(2), "other").unwrap();
    let state = state(Chain::Hoodi, chain.clone(), &chain);
    let owner = |block| state.slots(PROXY, &[slot], StatePoint::end(block)).unwrap()[0];

    chain.set_heads(one, finalized);
    state.block(one).unwrap();
    assert_eq!(owner(one), U256::from(1));
    let number = state.head().unwrap().latest.number();
    assert!(state.is_canonical(number, one).unwrap());

    chain.set_heads(other, finalized);
    state.block(other).unwrap();
    assert_eq!(owner(other), U256::from(2));
    assert!(state.is_canonical(number, other).unwrap());
    assert!(!state.is_canonical(number, one).unwrap());
    // A block of neither branch has no place next to the head.
    let error = state
        .is_trusted(
            &state
                .header(chain.add_child(latest, &list(3), "third").unwrap())
                .unwrap(),
        )
        .unwrap_err();
    assert!(matches!(error, StateError::NotCanonical { .. }), "{error}");
    assert_eq!(
        keccak256(chain.header(BlockId::Hash(other)).unwrap()),
        other
    );
}

/// The senders are what the node says in `from`, which nothing in a block
/// proves: they are recovered from the signatures. Both kinds of transaction
/// in this block are here, with blobs and without.
#[test]
fn who_sent_a_transaction_is_read_from_its_signature() {
    let chain = recording("hoodi-views");
    let state = state(Chain::Hoodi, chain.clone(), &chain);
    let header = state.find(BlockId::Number(4_320_590)).unwrap();
    let block = state.block(header.hash()).unwrap();
    let expected = [
        address!("d2b06c6630e5efba0147e603ae72752d361193af"),
        address!("d661f9d6d758e797e6c6a99c2f120aa9bd17b000"),
        address!("63ee5128f16e849b3862719a80ffdbc211149915"),
        address!("fa68c0f1883de8d9920abf5c4cd2a1abf2ff6447"),
        address!("7d8ed4ebcbacaacc11d293ee77a3f62108050b64"),
        address!("40b4658b3f110aa5894ec3a71c0783db75caf568"),
        address!("37316fbbba315e917c3f8900c7400d08edced97b"),
        address!("ad3b1402b3ec6a23c3913258d3811f132e7e35e0"),
    ];
    assert_eq!(block.transactions.len(), expected.len());
    for (index, sender) in (0..).zip(expected) {
        assert_eq!(state.sender(&block, index).unwrap(), sender, "{index}");
    }
    assert!(state.sender(&block, 8).is_err());
}
