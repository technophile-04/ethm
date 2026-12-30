//! Shared helpers: the EIP's own example files and a small base layout.
#![allow(dead_code)]

use std::{fs, path::Path};

use alloy_primitives::U256;
use ethm_eip8317::Layout;
use serde_json::{Value, json};

/// One of the example files of EIP-8317 at `ethereum/EIPs@b02c5f5`, verbatim.
pub(crate) fn example(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/layouts/eip-8317")
        .join(name);
    fs::read(path).unwrap()
}

pub(crate) fn parse(file: &Value) -> Layout {
    Layout::parse(&serde_json::to_vec(file).unwrap()).unwrap()
}

pub(crate) fn slot(hex: &str) -> U256 {
    hex.parse().unwrap()
}

/// The scalar types most tests use.
pub(crate) fn scalars() -> Value {
    json!({
        "t_address": { "encoding": "inplace", "decodeAs": "address", "label": "address", "numberOfBytes": "20" },
        "t_bool": { "encoding": "inplace", "decodeAs": "bool", "label": "bool", "numberOfBytes": "1" },
        "t_uint8": { "encoding": "inplace", "decodeAs": "uint", "label": "uint8", "numberOfBytes": "1" },
        "t_uint16": { "encoding": "inplace", "decodeAs": "uint", "label": "uint16", "numberOfBytes": "2" },
        "t_uint128": { "encoding": "inplace", "decodeAs": "uint", "label": "uint128", "numberOfBytes": "16" },
        "t_uint256": { "encoding": "inplace", "decodeAs": "uint", "label": "uint256", "numberOfBytes": "32" },
        "t_int24": { "encoding": "inplace", "decodeAs": "int", "label": "int24", "numberOfBytes": "3" },
        "t_int256": { "encoding": "inplace", "decodeAs": "int", "label": "int256", "numberOfBytes": "32" },
        "t_bytes4": { "encoding": "inplace", "decodeAs": "bytes", "label": "bytes4", "numberOfBytes": "4" },
        "t_bytes32": { "encoding": "inplace", "decodeAs": "bytes", "label": "bytes32", "numberOfBytes": "32" },
        "t_string": { "encoding": "bytes", "decodeAs": "string", "label": "string", "numberOfBytes": "32" }
    })
}

/// A layout file for `language` with the given entries, and `types` added to
/// [`scalars`].
pub(crate) fn file(language: &str, version: &str, storage: Value, types: Value) -> Value {
    let mut all = scalars();
    if language == "manual" {
        all.as_object_mut().unwrap().remove("t_string");
    }
    for (name, ty) in types.as_object().unwrap() {
        all[name] = ty.clone();
    }
    let mut compiler = json!({ "language": language });
    if language != "manual" {
        compiler["version"] = json!(version);
    }
    json!({
        "compiler": compiler,
        "context": { "codeHashes": ["0x00000000000000000000000000000000000000000000000000000000000000aa"] },
        "storage": storage,
        "types": all,
    })
}

pub(crate) fn solidity(storage: Value, types: Value) -> Value {
    file("Solidity", "0.8.24", storage, types)
}

/// A deterministic generator, so a failing case can be replayed from its
/// seed.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    pub(crate) fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    pub(crate) fn word(&mut self) -> U256 {
        U256::from_limbs([self.next(), self.next(), self.next(), self.next()])
    }
}
