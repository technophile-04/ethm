//! What crosses into JavaScript and back: each type here twice, as Rust reads
//! it and as TypeScript declares it. A member nobody knows is refused, so a
//! misspelled one is never taken for one that was left out.

use std::collections::BTreeMap;

use alloy_primitives::{Address, B256, Bytes, U256};
use ethm_core::{NeedSet, Prestate, TxView, json::word, verify};
use ethm_eip8317::EntryPath;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = include_str!("types.d.ts");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Block {
    pub(crate) chain_id: u64,
    pub(crate) block_hash: B256,
    pub(crate) trusted: bool,
    pub(crate) header: Box<RawValue>,
    pub(crate) change_list: Box<RawValue>,
    pub(crate) transactions: Box<RawValue>,
    pub(crate) receipts: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Simulated {
    pub(crate) chain_id: u64,
    pub(crate) change_list: Box<RawValue>,
    pub(crate) transactions: Vec<Transaction>,
}

/// A transaction as a wallet holds it. What it has beside these members, such
/// as its gas, shows nothing to the key search.
#[derive(Deserialize)]
pub(crate) struct Transaction {
    #[serde(default)]
    to: Option<Address>,
    #[serde(default, alias = "data")]
    input: Bytes,
    #[serde(default)]
    logs: Vec<Log>,
}

#[derive(Deserialize)]
struct Log {
    address: Address,
    topics: Vec<B256>,
    data: Bytes,
}

impl From<Transaction> for TxView {
    fn from(tx: Transaction) -> Self {
        Self {
            to: tx.to,
            input: tx.input,
            logs: tx
                .logs
                .into_iter()
                .map(|log| verify::Log {
                    address: log.address,
                    topics: log.topics,
                    data: log.data,
                })
                .collect(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Given {
    pub(crate) layouts: Vec<LayoutFor>,
    pub(crate) preimages: Vec<Bytes>,
    pub(crate) prestate: Prior,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayoutFor {
    pub(crate) account: Address,
    #[serde(default)]
    pub(crate) from_idx: u32,
    pub(crate) file: Box<RawValue>,
    #[serde(default)]
    pub(crate) envelope: Option<Box<RawValue>>,
    #[serde(default)]
    pub(crate) code_hash: Option<B256>,
    #[serde(default)]
    pub(crate) factory: Option<Address>,
}

/// Names a value of a layout, from the outside in.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Name {
    labels: Vec<String>,
    #[serde(default)]
    keys: Vec<Bytes>,
    #[serde(default)]
    indices: Vec<U256>,
}

impl From<Name> for EntryPath {
    fn from(name: Name) -> Self {
        Self {
            labels: name.labels,
            keys: name.keys,
            indices: name.indices,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Prior {
    pub(crate) slots: BTreeMap<Address, BTreeMap<U256, U256>>,
    pub(crate) codes: BTreeMap<Address, Bytes>,
}

/// The prior values that would sharpen an answer and were not given, in the
/// shape of the prestate they belong in.
pub(crate) fn needs(needs: &NeedSet, given: &Prestate) -> Value {
    let mut slots: BTreeMap<Address, Vec<Value>> = BTreeMap::new();
    for (account, slot) in &needs.slots {
        if given.slot(*account, *slot).is_none() {
            slots.entry(*account).or_default().push(word(*slot));
        }
    }
    let codes: Vec<&Address> = needs
        .codes
        .iter()
        .filter(|account| given.code(**account).is_none())
        .collect();
    let slots: serde_json::Map<String, Value> = slots
        .into_iter()
        .map(|(account, slots)| (format!("{account:#x}"), slots.into()))
        .collect();
    json!({ "slots": slots, "codes": codes })
}
