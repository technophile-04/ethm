//! Recorded chains, for each test here.

#![allow(dead_code, reason = "each test file uses a part of this")]

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use alloy_primitives::{Address, U256, hex, keccak256, uint};
use ethm_state::{FixtureBackend, Network, RecordedHead, State, StateBackend, Store, TrustedHead};
use ethm_views::{ViewCall, function};
use serde_json::json;

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/chains")
        .join(name)
}

fn network(name: &str) -> Network {
    name.split('-').next().unwrap().parse().unwrap()
}

/// A recording, which a test only reads.
pub(crate) fn recording(name: &str) -> Arc<FixtureBackend> {
    Arc::new(FixtureBackend::open(dir(name), network(name)).unwrap())
}

/// The state of a recording, from any backend, trusting any source.
pub(crate) fn state(
    chain: &Arc<FixtureBackend>,
    network: Network,
    backend: Arc<dyn StateBackend>,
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

/// The state of a recording that is trusted.
pub(crate) fn trusted(chain: &Arc<FixtureBackend>, network: Network) -> State {
    let head = Arc::new(RecordedHead(chain.clone()));
    state(chain, network, chain.clone(), head)
}

/// A call, written as `cast` takes it.
pub(crate) fn call(target: &str, signature: &str, args: &[&str]) -> ViewCall {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let function = function(signature, args.len(), None).unwrap();
    ViewCall::new(target.parse().unwrap(), function, &args).unwrap()
}

/// A directory that goes when it is dropped.
pub(crate) struct Dir(pub(crate) PathBuf);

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

/// A copy of a recording that a test may add blocks to.
pub(crate) fn scratch(name: &str, test: &str) -> (Dir, Arc<FixtureBackend>) {
    let to = std::env::temp_dir().join(format!("ethm-views-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&to);
    copy(&dir(name), &to);
    let made = Dir(to);
    let backend = FixtureBackend::open(&made.0, network(name)).unwrap();
    (made, Arc::new(backend))
}

/// A Hoodi block after the recorded ones that puts code at new addresses.
pub(crate) struct Deployed {
    pub(crate) state: State,
    _dir: Dir,
}

/// The slots that can name what a proxy runs: EIP-1967's implementation and
/// beacon, and the one of ZeppelinOS.
pub(crate) const IMPLEMENTATION: U256 =
    uint!(0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc_U256);
pub(crate) const BEACON: U256 =
    uint!(0xa3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6cb3582b35133d50_U256);
const ZEPPELINOS: U256 =
    uint!(0x7050c9e0f4ca769c69bd3a8ef740bc37934f8e2c036e5a723fd8ee048ed3f8c3_U256);

/// An account to make: its address, its code and its storage.
type Account<'a> = (Address, &'a [u8], &'a [(U256, U256)]);

/// Puts each code at its address with its storage. A slot that is not given
/// and is read is an error, except those that say what a proxy runs.
pub(crate) fn deploy(test: &str, accounts: &[Account<'_>]) -> Deployed {
    let (dir, backend) = scratch("hoodi-views", test);
    let mut accounts: Vec<_> = accounts.iter().collect();
    accounts.sort_by_key(|(address, ..)| *address);
    let list: Vec<_> = accounts
        .into_iter()
        .map(|(address, code, storage)| {
            // The block's state has no root of its own, so all that is read
            // of the account has to be in the list.
            let mut slots: BTreeMap<U256, U256> =
                [IMPLEMENTATION, BEACON, ZEPPELINOS].map(|slot| (slot, U256::ZERO)).into();
            slots.extend(storage.iter().copied());
            let slots: Vec<_> = slots
                .iter()
                .map(|(slot, value)| {
                    json!({ "slot": format!("{slot:#x}"), "slotChanges": [
                        { "blockAccessIndex": "0x0", "postValue": format!("{value:#x}") }
                    ]})
                })
                .collect();
            let file = format!("code/{}.hex", keccak256(code));
            std::fs::write(dir.0.join(file), hex::encode_prefixed(code)).unwrap();
            json!({
                "address": address, "storageChanges": slots, "storageReads": [],
                "balanceChanges": [{ "blockAccessIndex": "0x0", "postBalance": "0x0" }],
                "nonceChanges": [{ "blockAccessIndex": "0x0", "postNonce": "0x1" }],
                "codeChanges": [{ "blockAccessIndex": "0x0", "newCode": hex::encode_prefixed(code) }],
            })
        })
        .collect();
    let (latest, finalized) = backend.heads().unwrap();
    let list = serde_json::to_vec(&list).unwrap();
    let block = backend.add_child(latest, &list, "deployed").unwrap();
    backend.set_heads(block, finalized);
    let state = trusted(&backend, Network::Hoodi);
    state.block(block).unwrap();
    Deployed { state, _dir: dir }
}
