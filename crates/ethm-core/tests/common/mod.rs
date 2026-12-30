//! Recorded live blocks from `fixtures/blocks`, as the node served them.

use std::{fs, path::Path};

use alloy_primitives::{B256, hex};
use serde_json::Value;

pub(crate) struct Block {
    /// The block hash, standing in for what a light client would supply.
    pub(crate) hash: B256,
    pub(crate) header_rlp: Vec<u8>,
    /// The `blockAccessListHash` field as the node printed it.
    pub(crate) header_commitment: Option<B256>,
    /// The `result` of `eth_getBlockAccessList`, in the client's own shape.
    pub(crate) change_list_json: Vec<u8>,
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
    }
}
