//! Recorded live blocks from `fixtures/blocks`, as the node served them.
#![allow(dead_code)]

use std::{fs, path::Path};

use alloy_primitives::{B256, hex};
use ethm_core::{BlockInput, ChangeList, verify, wire};
use serde_json::Value;

pub(crate) const HOODI_GETH: &str = "hoodi-4318120-geth.json";
pub(crate) const HOODI_NETHERMIND: &str = "hoodi-4318120-nethermind.json";
pub(crate) const SEPOLIA_GETH: &str = "sepolia-12443005-geth.json";
pub(crate) const MAINNET_RETH: &str = "mainnet-26743249-reth.json";
pub(crate) const BLOCKS: [&str; 4] = [HOODI_GETH, HOODI_NETHERMIND, SEPOLIA_GETH, MAINNET_RETH];

pub(crate) struct Block {
    /// The block hash, standing in for what a light client would supply.
    pub(crate) hash: B256,
    pub(crate) header_rlp: Vec<u8>,
    /// The `blockAccessListHash` field as the node printed it.
    pub(crate) header_commitment: Option<B256>,
    /// The `result` of `eth_getBlockAccessList`, in the client's own shape.
    pub(crate) change_list_json: Vec<u8>,
    /// The `transactions` of the full block, as the node served them.
    pub(crate) transactions_json: Vec<u8>,
    /// The `result` of `eth_getBlockReceipts`.
    pub(crate) receipts_json: Vec<u8>,
    pub(crate) chain_id: u64,
}

impl Block {
    /// The block as `decode` takes it: checked where the header commits to
    /// the Change List, unverified where it does not.
    pub(crate) fn input(&self) -> BlockInput {
        let header = verify::header(&self.header_rlp, self.hash).unwrap();
        let transactions = verify::transactions(
            &wire::transactions_2718(&self.transactions_json).unwrap(),
            &header,
        )
        .unwrap();
        let receipts =
            verify::receipts(&wire::receipts_2718(&self.receipts_json).unwrap(), &header).unwrap();
        let rlp = wire::change_list_rlp(&self.change_list_json).unwrap();
        if header.change_list_hash().is_some() {
            let list = verify::change_list(&rlp, &header).unwrap();
            BlockInput::checked(self.chain_id, &header, list, &transactions, &receipts).unwrap()
        } else {
            let list = ChangeList::unverified(&rlp).unwrap();
            BlockInput::unverified(self.chain_id, &header, list, &transactions, &receipts).unwrap()
        }
    }
}

pub(crate) fn block(name: &str) -> Block {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/blocks")
        .join(name);
    let fixture: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let hash = |value: &Value| value.as_str().map(|text| text.parse().unwrap());
    Block {
        hash: hash(&fixture["block_hash"]).unwrap(),
        header_rlp: hex::decode(fixture["header_rlp"].as_str().unwrap()).unwrap(),
        header_commitment: hash(&fixture["header"]["blockAccessListHash"]),
        change_list_json: serde_json::to_vec(&fixture["change_list"]).unwrap(),
        transactions_json: serde_json::to_vec(&fixture["transactions"]).unwrap(),
        receipts_json: serde_json::to_vec(&fixture["receipts"]).unwrap(),
        chain_id: fixture["chain_id"].as_u64().unwrap(),
    }
}

/// A recorded `eth_getProof` answer with the header it was taken at.
pub(crate) struct Proof {
    pub(crate) hash: B256,
    pub(crate) header_rlp: Vec<u8>,
    /// The `result` of `eth_getProof`.
    pub(crate) proof_json: Vec<u8>,
}

pub(crate) fn proof(name: &str) -> Proof {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/proofs")
        .join(name);
    let fixture: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    Proof {
        hash: fixture["block_hash"].as_str().unwrap().parse().unwrap(),
        header_rlp: hex::decode(fixture["header_rlp"].as_str().unwrap()).unwrap(),
        proof_json: serde_json::to_vec(&fixture["proof"]).unwrap(),
    }
}

/// A Layout File from `fixtures/layouts` with the envelope beside it.
pub(crate) fn layout(name: &str) -> (ethm_eip8317::Layout, Option<ethm_eip8317::LayoutEnvelope>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name);
    let layout = ethm_eip8317::Layout::parse(&fs::read(&path).unwrap()).unwrap();
    let envelope = fs::read(path.with_extension("envelope.json"))
        .ok()
        .map(|bytes| ethm_eip8317::LayoutEnvelope::parse(&bytes).unwrap());
    (layout, envelope)
}

/// The layouts of `names`, each assigned to the accounts of `input` it
/// applies to.
pub(crate) fn layouts(names: &[&str], input: &BlockInput) -> ethm_core::LayoutSet {
    let mut set = ethm_core::LayoutSet::empty();
    for name in names {
        let (layout, envelope) = layout(name);
        for account in input.change_list().accounts() {
            if layout.applies(input.chain_id(), account.address, None, None) {
                set = set
                    .assign(account.address, 0, layout.clone(), envelope.clone())
                    .unwrap();
            }
        }
    }
    set
}

pub(crate) const BONDING_CURVE: &str = "layouts/sourcify/sepolia-bonding-curve.json";
pub(crate) const TEST_DOLLAR: &str = "layouts/sourcify/sepolia-kenomic-test-dollar.json";
pub(crate) const USDC: &str = "layouts/eip-8317/example-usdc-v2-2.json";
