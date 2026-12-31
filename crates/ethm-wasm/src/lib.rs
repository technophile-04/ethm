//! Browser bindings for `ethm-eip8317` and `ethm-core`, so a wallet runs the
//! same checks and the same decoder as the CLI. This crate owns the
//! JavaScript type mapping and nothing else.
//!
//! Every function takes and returns plain values, so there is nothing to
//! free. What goes in is what a node or a wallet already has, and what comes
//! out is the JSON projection of `ethm_core::json` beside the canonical
//! bytes. Anything that fails a check throws, and gives no part of an answer.

mod types;

use alloy_primitives::{B256, Bytes, hex};
use ethm_core::{
    BlockInput, ChangeList, HintSet, LayoutSet, Prestate, RawBlock, json, prepare, verify, wire,
};
use ethm_eip8317::{Layout, LayoutEnvelope, LayoutPart, PartRole};
use serde::de::DeserializeOwned;
use serde_json::{Value, json, value::RawValue};
use wasm_bindgen::prelude::*;

use crate::types::{Block, Given, LayoutFor, Name, Prior, Simulated};

type Result<T> = core::result::Result<T, JsError>;

// What is used of the language. `js-sys` declares all of it, and that made the
// built module a quarter larger.
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(catch, js_namespace = JSON)]
    fn stringify(value: &JsValue) -> core::result::Result<Option<String>, JsValue>;
    #[wasm_bindgen(js_namespace = JSON)]
    fn parse(text: &str) -> JsValue;
    #[wasm_bindgen(js_namespace = Reflect)]
    fn set(target: &JsValue, name: &str, bytes: Vec<u8>) -> bool;
}

/// Reads a JavaScript value as the JSON it stands for.
fn read<T: DeserializeOwned>(what: &str, value: &JsValue) -> Result<T> {
    let wrong = |problem: &dyn core::fmt::Display| JsError::new(&format!("{what}: {problem}"));
    let text = stringify(value)
        .ok()
        .flatten()
        .ok_or_else(|| wrong(&"not plain data; write a big number as a 0x string"))?;
    serde_json::from_str(&text).map_err(|error| wrong(&error))
}

fn written(value: &Value) -> JsValue {
    parse(&value.to_string())
}

/// A header's RLP, from its hex or from the block object a node served.
fn header_rlp(header: &RawValue) -> Result<Vec<u8>> {
    if header.get().starts_with('"') {
        let rlp: Bytes = serde_json::from_str(header.get())?;
        return Ok(rlp.into());
    }
    Ok(wire::header_rlp(header.get().as_bytes())?)
}

fn hash(what: &str, text: &str) -> Result<B256> {
    text.parse()
        .map_err(|_| JsError::new(&format!("{what} is not a 0x string of 32 bytes")))
}

fn checked_header(header: &JsValue, trusted_hash: &str) -> Result<verify::Header> {
    let trusted = hash("the trusted hash", trusted_hash)?;
    let header: Box<RawValue> = read("header", header)?;
    Ok(verify::header(&header_rlp(&header)?, trusted)?)
}

/// Checks a block header against a block hash the caller already trusts.
///
/// `header` is its RLP as hex, or the block object of `eth_getBlockByNumber`.
/// Throws when it hashes to anything else.
#[wasm_bindgen(js_name = verifyHeader, unchecked_return_type = "Header")]
pub fn verify_header(
    #[wasm_bindgen(unchecked_param_type = "Hex | object")] header: JsValue,
    #[wasm_bindgen(unchecked_param_type = "Hex")] trusted_hash: &str,
) -> Result<JsValue> {
    let header = checked_header(&header, trusted_hash)?;
    Ok(written(&json!({
        "number": header.number(),
        "hash": header.hash(),
        "parent_hash": header.parent_hash(),
        "timestamp": header.timestamp(),
        "state_root": header.state_root(),
        "change_list_hash": header.change_list_hash(),
    })))
}

/// Checks a block's Change List against its header, and returns the hash the
/// header commits to.
///
/// `change_list` is the `result` of `eth_getBlockAccessList` in any client's
/// shape. Throws when any check fails, and when the header commits to no
/// Change List.
#[wasm_bindgen(js_name = verifyChangeList, unchecked_return_type = "Hex")]
pub fn verify_change_list(
    #[wasm_bindgen(unchecked_param_type = "object[]")] change_list: JsValue,
    #[wasm_bindgen(unchecked_param_type = "Hex | object")] header: JsValue,
    #[wasm_bindgen(unchecked_param_type = "Hex")] trusted_hash: &str,
) -> Result<String> {
    let header = checked_header(&header, trusted_hash)?;
    let change_list: Box<RawValue> = read("change_list", &change_list)?;
    let rlp = wire::change_list_rlp(change_list.get().as_bytes())?;
    let checked = verify::change_list(&rlp, &header)?;
    Ok(hex::encode_prefixed(checked.hash()))
}

/// Checks the account part of an `eth_getProof` result against the state root
/// of a checked header.
///
/// Throws when the proof does not lead to that root.
#[wasm_bindgen(js_name = verifyAccount, unchecked_return_type = "Account")]
pub fn verify_account(
    #[wasm_bindgen(unchecked_param_type = "object")] proof: JsValue,
    #[wasm_bindgen(unchecked_param_type = "Hex")] state_root: &str,
) -> Result<JsValue> {
    let root = hash("the state root", state_root)?;
    let proof: Box<RawValue> = read("proof", &proof)?;
    let (claim, _) = wire::proof(proof.get().as_bytes())?;
    let account = verify::account(&claim, root)?;
    Ok(written(&json!({
        "address": account.address(),
        "exists": account.exists(),
        "nonce": account.nonce(),
        "balance": json::decimal(account.balance()),
        "storage_root": account.storage_root(),
        "code_hash": account.code_hash(),
    })))
}

/// Checks every slot of an `eth_getProof` result against the storage root
/// that `verifyAccount` gave.
///
/// Throws when the proof of one of them does not lead to that root.
#[wasm_bindgen(js_name = verifyStorage, unchecked_return_type = "SlotValue[]")]
pub fn verify_storage(
    #[wasm_bindgen(unchecked_param_type = "object")] proof: JsValue,
    #[wasm_bindgen(unchecked_param_type = "Hex")] storage_root: &str,
) -> Result<JsValue> {
    let root = hash("the storage root", storage_root)?;
    let proof: Box<RawValue> = read("proof", &proof)?;
    let (_, claims) = wire::proof(proof.get().as_bytes())?;
    let mut slots = Vec::with_capacity(claims.len());
    for claim in &claims {
        let value = verify::storage(claim, root)?;
        slots.push(json!({ "slot": json::word(claim.slot), "value": json::word(value) }));
    }
    Ok(written(&slots.into()))
}

fn layout(file: &JsValue) -> Result<Layout> {
    let file: Box<RawValue> = read("layout", file)?;
    Layout::parse(file.get().as_bytes()).map_err(|error| JsError::new(&format!("layout: {error}")))
}

/// Reads a Layout File, and holds it to the rules of EIP-8317.
///
/// Throws when it breaks one.
#[wasm_bindgen(js_name = parseLayout, unchecked_return_type = "ParsedLayout")]
pub fn parse_layout(
    #[wasm_bindgen(unchecked_param_type = "object")] file: JsValue,
) -> Result<JsValue> {
    let layout = layout(&file)?;
    let labels: Vec<Value> = layout.labels().map(json::untrusted).collect();
    Ok(written(&json!({
        "id": layout.id().0,
        "labels": labels,
        "code_hashes": layout.code_hashes(),
    })))
}

/// The slot where a named value of a Layout File starts, and how it is
/// computed. A name may stop at a struct, an array or a mapping.
///
/// Throws when the file has no such value.
#[wasm_bindgen(js_name = slotOf, unchecked_return_type = "SlotPath")]
pub fn slot_of(
    #[wasm_bindgen(unchecked_param_type = "object")] file: JsValue,
    #[wasm_bindgen(unchecked_param_type = "ValueName")] name: JsValue,
) -> Result<JsValue> {
    let layout = layout(&file)?;
    let name: Name = read("name", &name)?;
    Ok(written(&json::path(&layout.slot_of(&name.into())?)))
}

/// Checks every part of a block against its hash, and turns it into graded
/// Facts.
///
/// Values are graded `chain` when `trusted` is true and the header commits to
/// the Change List, and `unverified` otherwise. Throws when a part does not
/// match the header.
#[wasm_bindgen(js_name = decodeBlock, unchecked_return_type = "Decoded")]
pub fn decode_block(
    #[wasm_bindgen(unchecked_param_type = "Block")] block: JsValue,
    #[wasm_bindgen(unchecked_optional_param_type = "Given")] given: JsValue,
) -> Result<JsValue> {
    let block: Block = read("block", &block)?;
    let (input, _) = RawBlock {
        chain_id: block.chain_id,
        hash: block.block_hash,
        header_rlp: &header_rlp(&block.header)?,
        change_list: block.change_list.get().as_bytes(),
        transactions: block.transactions.get().as_bytes(),
        receipts: block.receipts.get().as_bytes(),
    }
    .check()?;
    decoded(
        if block.trusted {
            input
        } else {
            input.untrusted()
        },
        &given,
    )
}

/// Turns the state changes of transactions that are in no block, such as the
/// one a wallet is about to sign, into the same Facts.
///
/// No value of it is ever graded `chain`, and its block number and hash are
/// zero.
#[wasm_bindgen(js_name = decodeSimulated, unchecked_return_type = "Decoded")]
pub fn decode_simulated(
    #[wasm_bindgen(unchecked_param_type = "Simulated")] simulated: JsValue,
    #[wasm_bindgen(unchecked_optional_param_type = "Given")] given: JsValue,
) -> Result<JsValue> {
    let simulated: Simulated = read("simulated", &simulated)?;
    let rlp = wire::change_list_rlp(simulated.change_list.get().as_bytes())?;
    let change_list = ChangeList::unverified(&rlp)
        .map_err(|error| JsError::new(&format!("change_list: {error}")))?;
    let txs = simulated.transactions.into_iter().map(Into::into).collect();
    decoded(
        BlockInput::simulated(simulated.chain_id, change_list, txs),
        &given,
    )
}

/// The layouts for each account. Files for one account from one index on are
/// parts of one layout, as with a repeated `--layout`.
fn layouts(given: Vec<LayoutFor>, chain_id: u64) -> Result<LayoutSet> {
    let mut set = LayoutSet::empty();
    let mut given = given.into_iter().enumerate().peekable();
    let mut done = Vec::new();
    while let Some((position, first)) = given.next() {
        let place = (first.account, first.from_idx);
        if done.contains(&place) {
            return Err(JsError::new(&format!(
                "layouts[{position}]: the files for one account go next to each other"
            )));
        }
        done.push(place);
        let mut files = vec![(position, first)];
        while let Some(next) = given.next_if(|(_, next)| (next.account, next.from_idx) == place) {
            files.push(next);
        }

        let mut parts = Vec::with_capacity(files.len());
        let mut envelopes = Vec::new();
        for (position, file) in &files {
            let wrong = |problem: &dyn core::fmt::Display| {
                JsError::new(&format!("layouts[{position}]: {problem}"))
            };
            let layout =
                Layout::parse(file.file.get().as_bytes()).map_err(|error| wrong(&error))?;
            // A wrong layout gives wrong names, so its own context decides.
            if !layout.applies(chain_id, file.account, file.code_hash, file.factory) {
                return Err(wrong(
                    &"its context names neither this account nor the code_hash or factory given for it",
                ));
            }
            if let Some(envelope) = &file.envelope {
                envelopes.push(
                    LayoutEnvelope::parse(envelope.get().as_bytes())
                        .map_err(|error| wrong(&error))?,
                );
            }
            parts.push(layout);
        }
        let layout = if parts.len() == 1 {
            parts.remove(0)
        } else {
            let parts: Vec<LayoutPart> = parts
                .iter()
                .map(|layout| LayoutPart {
                    layout,
                    role: PartRole::Account,
                })
                .collect();
            Layout::compose(&parts)?
        };
        set = set.assign(place.0, place.1, layout, envelopes)?;
    }
    Ok(set)
}

fn prestate(given: Prior) -> Prestate {
    let mut prestate = Prestate::empty();
    for (account, slots) in given.slots {
        for (slot, value) in slots {
            prestate = prestate.with_slot(account, slot, value);
        }
    }
    for (account, code) in given.codes {
        prestate = prestate.with_code(account, code);
    }
    prestate
}

/// One answer: the stream as canonical bytes and as JSON, and which prior
/// values would say more.
fn decoded(input: BlockInput, given: &JsValue) -> Result<JsValue> {
    let given: Given = if given.is_undefined() {
        Given::default()
    } else {
        read("given", given)?
    };
    let layouts = layouts(given.layouts, input.chain_id())?;
    let hints = HintSet::from_preimages(&input, &given.preimages);
    let prestate = prestate(given.prestate);

    let prepared = prepare(&input, &layouts, &hints);
    let stream = prepared.decode(&prestate);
    let mut answer = json::stream(&stream);
    answer["needs"] = types::needs(&prepared.needs(), &prestate);

    let answer = written(&answer);
    set(&answer, "stream_rlp", stream.encode());
    Ok(answer)
}
