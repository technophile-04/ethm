//! What a contract says of itself is kept, and asked again when it could say
//! more.

mod common;

use std::{fs, sync::Arc, time::Duration};

use alloy_primitives::{Address, B256, U256, address, hex, keccak256, uint};
use common::{Scratch, copy, fixtures};
use ethm_registry::{Getters, Layouts};
use ethm_state::{FixtureBackend, Network, RecordedHead, State, StatePoint, Store};
use serde_json::{Value, json};

/// Runs `fixtures/contracts/getters.sol`. Of its functions only `guarded` is a
/// getter, of slot 0, and it fails while bit 160 of slot 8 is set.
const CASES: Address = address!("00000000000000000000000000000000000ca5e5");
/// The slots that can name what a proxy runs: EIP-1967's implementation and
/// beacon, and the one of ZeppelinOS.
const PROXY_SLOTS: [U256; 3] = [
    uint!(0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc_U256),
    uint!(0xa3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6cb3582b35133d50_U256),
    uint!(0x7050c9e0f4ca769c69bd3a8ef740bc37934f8e2c036e5a723fd8ee048ed3f8c3_U256),
];

/// The contract is made and paused in the first block, and runs again after
/// the second.
struct Cases {
    dir: Scratch,
    chain: Arc<FixtureBackend>,
    code: Vec<u8>,
    paused: B256,
    runs: B256,
}

impl Cases {
    fn new() -> Self {
        let dir = Scratch::new();
        copy(&fixtures().join("chains/hoodi-views"), &dir.0);
        let code = fs::read_to_string(fixtures().join("contracts/getters.hex")).unwrap();
        let code = hex::decode(code).unwrap();
        let file = format!("code/{}.hex", keccak256(&code));
        fs::write(dir.0.join(file), hex::encode_prefixed(&code)).unwrap();
        let chain = Arc::new(FixtureBackend::open(&dir.0, Network::Hoodi).unwrap());

        let mut slots: Vec<(U256, U256)> = (0..12)
            .map(U256::from)
            .chain(PROXY_SLOTS)
            .map(|slot| (slot, U256::ZERO))
            .collect();
        slots[0].1 = U256::from(1_234);
        slots[8].1 = U256::ONE << 160;
        slots.sort();
        let list = |slots: &[(U256, U256)], made: Value| {
            let slots = slots.iter().map(|(slot, value)| {
                json!({ "slot": slot, "slotChanges": [
                    { "blockAccessIndex": "0x0", "postValue": value }] })
            });
            let mut account = json!({
                "address": CASES, "storageChanges": slots.collect::<Vec<_>>(),
                "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
            });
            account
                .as_object_mut()
                .unwrap()
                .extend(made.as_object().unwrap().clone());
            serde_json::to_vec(&json!([account])).unwrap()
        };
        let made = json!({
            "balanceChanges": [{ "blockAccessIndex": "0x0", "postBalance": "0x0" }],
            "nonceChanges": [{ "blockAccessIndex": "0x0", "postNonce": "0x1" }],
            "codeChanges": [
                { "blockAccessIndex": "0x0", "newCode": hex::encode_prefixed(&code) }],
        });
        let (latest, finalized) = chain.heads().unwrap();
        let paused = chain
            .add_child(latest, &list(&slots, made), "paused")
            .unwrap();
        let on = [(U256::from(8), U256::ZERO)];
        let runs = chain
            .add_child(paused, &list(&on, json!({})), "runs")
            .unwrap();
        chain.set_heads(runs, finalized);
        Self {
            dir,
            chain,
            code,
            paused,
            runs,
        }
    }

    /// Somebody publishes the source, with the function in its ABI.
    fn verify(&self) {
        let source = json!({
            "match": "exact_match", "creationMatch": null, "runtimeMatch": "exact_match",
            "chainId": "560048", "address": CASES,
            "abi": [{ "type": "function", "name": "guarded", "stateMutability": "view",
                "inputs": [], "outputs": [{ "type": "uint256" }] }],
            "compilation": { "language": "Solidity", "compilerVersion": "0.8.30",
                "name": "Getters" },
            "runtimeBytecode": { "onchainBytecode": hex::encode_prefixed(&self.code) },
            "storageLayout": null, "sources": {},
        });
        let file = format!("sources/{}.json", keccak256(&self.code));
        fs::write(self.dir.0.join(file), source.to_string()).unwrap();
    }

    /// The name that `getters` have for slot 0 at a block.
    fn name(&self, getters: &Getters, at: B256) -> Option<String> {
        let state = State::new(
            Network::Hoodi,
            self.chain.clone(),
            Arc::new(RecordedHead(self.chain.clone())),
            self.chain.clone(),
            Store::new("/nowhere"),
        );
        for block in [self.paused, self.runs] {
            state.block(block).unwrap();
        }
        let layouts = Layouts::new(&state, Vec::new(), None).asking(getters);
        let identity = layouts.identity(CASES, StatePoint::end(at)).unwrap();
        let described = layouts.describe(&identity, at).unwrap()?;
        described.layout.label_at(U256::ZERO).map(str::to_owned)
    }
}

#[test]
fn a_getter_that_failed_is_tried_again() {
    let cases = Cases::new();
    cases.verify();
    let guarded = Some("guarded".to_owned());

    // Every block is not asked about: many contracts have a function that
    // fails at each.
    let getters = Getters::default();
    assert_eq!(cases.name(&getters, cases.paused), None);
    assert_eq!(cases.name(&getters, cases.runs), None);

    let getters = Getters::again_after(Duration::ZERO);
    assert_eq!(cases.name(&getters, cases.paused), None);
    assert_eq!(cases.name(&getters, cases.runs), guarded);
}

/// The source site can be down when a contract is asked about first.
#[test]
fn an_abi_that_comes_later_is_used() {
    let cases = Cases::new();
    let getters = Getters::default();
    assert_eq!(cases.name(&getters, cases.runs), None);
    cases.verify();
    assert_eq!(cases.name(&getters, cases.runs).as_deref(), Some("guarded"));
}
