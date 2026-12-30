//! `State` on recorded chains, and on backends that lie.
//!
//! The addresses expected here are what an explorer, `implementation()` on
//! the live beacon and the Safe deployment list say.

use std::{sync::Arc, time::Duration};

use alloy_consensus::Header as FullHeader;
use alloy_primitives::{Address, B256, Bytes, U256, address, b256, keccak256};
use alloy_rlp::Decodable;
use ethm_core::{HintSet, LayoutSet, ValueGrade, prepare};
use ethm_state::{
    BackendError, BlockId, Capabilities, CodeIdentity, Delegate, FixtureBackend, Network,
    ProofBudget, ProxyPattern, RecordedHead, RpcUntrusted, ServedBlock, State, StateBackend,
    StateError, StatePoint, Store, TrustedHead,
};
use serde_json::Value;

const PROXY: Address = address!("d5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d");
const FIRST: Address = address!("98cbc62f99ee1eac611b314712f4f80798451437");
const SECOND: Address = address!("33bea512f3cecd1327fbfdc95e1b96449cbaac66");
const UPGRADE: B256 = b256!("7da8d4842e295897609c9565d1c01620bc8bd68049719b064736e9e0145e5d82");
/// `keccak256("eip1967.proxy.implementation") - 1`.
const IMPLEMENTATION: B256 =
    b256!("360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc");

fn recording(name: &str) -> Arc<FixtureBackend> {
    let dir = format!(
        "{}/../../fixtures/chains/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    Arc::new(FixtureBackend::open(dir).unwrap())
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
    Arc::new(FixtureBackend::open(to).unwrap())
}

fn state(network: Network, backend: Arc<dyn StateBackend>, chain: &Arc<FixtureBackend>) -> State {
    over(
        network,
        backend,
        chain,
        Arc::new(RecordedHead(chain.clone())),
    )
}

fn over(
    network: Network,
    backend: Arc<dyn StateBackend>,
    chain: &Arc<FixtureBackend>,
    trust: Arc<dyn TrustedHead>,
) -> State {
    // A recording is not live, so nothing is written here.
    State::new(
        network,
        backend,
        trust,
        chain.clone(),
        Store::new("/nowhere"),
    )
}

fn hoodi() -> State {
    let chain = recording("hoodi-upgrade");
    state(Network::Hoodi, chain.clone(), &chain)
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

    fn block_of(&self, transaction: B256) -> Answer<B256> {
        match self.lie {
            Lie::BlockOfAnother => self.honest.head(),
            _ => self.honest.block_of(transaction),
        }
    }

    fn subscribe(&self, after: B256, wait: Duration) -> Answer<B256> {
        self.honest.subscribe(after, wait)
    }
}

/// Reads everything about the proxy that a card and a diff read.
fn read_all(state: &State) -> Result<(), StateError> {
    let (block, index) = state.transaction(UPGRADE)?;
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
    read_all(&state(Network::Hoodi, honest.clone(), &honest)).unwrap();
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
        let error = read_all(&state(Network::Hoodi, liar, &honest)).expect_err(&format!("{lie:?}"));
        println!("{lie:?}: {error}");
        assert!(!error.is_missing(), "{lie:?}: {error}");
    }
}

// --- Trust ---

/// The bytes match the header all the same. Without a trusted head that says
/// nothing about the chain, so no value may be graded `chain`.
#[test]
fn nothing_is_graded_chain_under_a_header_nobody_vouches_for() {
    let chain = recording("hoodi-upgrade");
    let hash = chain.head().unwrap();
    let trusted = state(Network::Hoodi, chain.clone(), &chain)
        .block(hash)
        .unwrap();
    assert!(trusted.trusted && trusted.committed);
    assert_eq!(trusted.input.value(), ValueGrade::Chain);

    let state = over(
        Network::Hoodi,
        chain.clone(),
        &chain,
        Arc::new(RpcUntrusted),
    );
    assert!(!state.head().unwrap().trusted);
    let block = state.block(hash).unwrap();
    assert!(!block.trusted && block.committed);
    assert_ne!(block.input.value(), ValueGrade::Chain);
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
        fn block_of(&self, transaction: B256) -> Answer<B256> {
            self.0.block_of(transaction)
        }
        fn subscribe(&self, after: B256, wait: Duration) -> Answer<B256> {
            self.0.subscribe(after, wait)
        }
    }
    let chain = recording("hoodi-upgrade");
    // Mainnet's fork: epoch 505,600 of 384 seconds after genesis.
    let fork = 1_606_824_023 + 505_600 * 384;
    for (network, at, taken) in [
        (Network::Mainnet, fork - 1, true),
        (Network::Mainnet, fork, false),
        (Network::Hoodi, 1_797_361_944, false),
        (Network::Sepolia, 1_791_294_816, false),
    ] {
        let backend = Arc::new(Without(chain.clone(), at));
        let state = over(network, backend, &chain, Arc::new(RpcUntrusted));
        let header = state.find(BlockId::Latest);
        assert_eq!(header.is_ok(), taken, "{network} at {at}");
        if let Err(error) = header {
            assert!(matches!(error, StateError::NoCommitment { .. }), "{error}");
        }
    }
}

// --- Code identity ---

/// The proxy is created in 4,317,225 and upgraded in transaction 41 of
/// 4,317,229, so the code it runs depends on the block and on the index.
#[test]
fn a_proxy_is_followed_at_the_exact_block_and_index() {
    let state = hoodi();
    let at = |point| state.code_identity(PROXY, point).unwrap();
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
        .code_timeline(PROXY, &block)
        .unwrap()
        .iter()
        .map(|(idx, identity)| (*idx, behind(identity)))
        .collect();
    assert_eq!(steps, [(0, first), (42, second)]);
}

#[test]
fn a_beacon_proxy_and_a_safe_are_followed() {
    let chain = recording("sepolia-proxies");
    let state = state(Network::Sepolia, chain.clone(), &chain);
    let at = StatePoint::end(chain.head().unwrap());
    let beacon = state
        .code_identity(address!("aece9b65ee4355b942c61ebfdb3ba45e9a34849b"), at)
        .unwrap();
    let Delegate::To(target) = beacon.delegate else {
        panic!("{beacon:?}");
    };
    assert_eq!(target.pattern, ProxyPattern::Beacon);
    assert_eq!(
        target.beacon,
        Some(address!("138cabe184d6f519f61fe47aca8b275e2809e7ac"))
    );
    assert_eq!(
        target.address,
        address!("e413425421a406770e329786306462ea4af988a7")
    );

    let safe = state
        .code_identity(address!("341d185ab88f56e45ad59f0cb4ceeed0f1fb6582"), at)
        .unwrap();
    // SafeL2 1.4.1.
    let singleton = address!("29fcB43b46531BcA003ddC8FCB67FFE91900C762");
    assert_eq!(behind(&safe), (ProxyPattern::Safe, singleton));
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
    let state = state(Network::Mainnet, chain.clone(), &chain);
    let at = chain.head().unwrap();
    // The ENS DAO's wallet, as the ENS app shows it.
    let wallet = address!("FE89cc7aBB2C4183683ab71653C4cdc9B02D44b7");
    assert_eq!(state.resolve_name("ens.eth", at).unwrap(), Some(wallet));
}

// --- Reorgs ---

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
    let state = state(Network::Hoodi, chain.clone(), &chain);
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
