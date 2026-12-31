//! Rebuilds the Change List of a block from before the fork.
//!
//! No node kept the lists of the last blocks before Hoodi forked, and a
//! recording of the fork needs one. A tracing node still says what each
//! transaction changed, and what a block does by itself is written down in
//! EIP-2935, EIP-4788 and EIP-4895. The same steps on a block after the fork
//! must give what its served list has: the recorder checks that first. What
//! an account only read is not in it. The header of such a block commits to no
//! list, so a rebuilt one is worth what a served one is: nothing vouches for
//! it but a state proof of each value.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::{Address, B256, U256, address};
use ethm_core::{verify, wire};
use serde_json::{Value, json};

use crate::{Result, record::call};

/// Block hashes, EIP-2935.
const HISTORY: Address = address!("0000F90827F1C53a10cb7A02335B175320002935");
/// Beacon block roots, EIP-4788.
const ROOTS: Address = address!("000F3df6D732807Ef1319fB7B8bB8522d0Beac02");
/// The length of both ring buffers.
const RING: u64 = 8191;
/// The hash of no requests, EIP-7685.
const NO_REQUESTS: &str = "0xe3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// What an account had after each index at which it changed.
#[derive(Debug, Default, PartialEq, Eq)]
struct Changed {
    storage: BTreeMap<U256, BTreeMap<u64, U256>>,
    balance: BTreeMap<u64, U256>,
    nonce: BTreeMap<u64, u64>,
    code: BTreeMap<u64, String>,
}

type List = BTreeMap<Address, Changed>;

/// The block as the daemon keeps it, with its hash.
pub(crate) fn block(rpc: &str, number: u64) -> Result<(B256, Value)> {
    let id = json!(format!("{number:#x}"));
    let mut block = call(rpc, "eth_getBlockByNumber", json!([id, true]))?;
    let list = to_json(&rebuilt(rpc, &block)?);
    let transactions = block["transactions"].take();
    let hash: B256 = serde_json::from_value(block["hash"].clone())?;
    let header_rlp = wire::header_rlp(&serde_json::to_vec(&block)?)?;
    verify::header(&header_rlp, hash)?;
    let kept = json!({
        "header_rlp": alloy_primitives::hex::encode_prefixed(header_rlp),
        "change_list": list,
        "transactions": transactions,
        "receipts": call(rpc, "eth_getBlockReceipts", json!([id]))?,
    });
    Ok((hash, kept))
}

/// Rebuilds a block whose list a node does serve, and compares the two.
pub(crate) fn check(rpc: &str, number: u64) -> Result {
    let id = json!(format!("{number:#x}"));
    let block = call(rpc, "eth_getBlockByNumber", json!([id, true]))?;
    let served = from_json(&call(rpc, "eth_getBlockAccessList", json!([id]))?)?;
    let ours = rebuilt(rpc, &block)?;
    let accounts: BTreeSet<&Address> = served.keys().chain(ours.keys()).collect();
    for account in accounts {
        if served.get(account) != ours.get(account) {
            return Err(format!(
                "block {number}, {account}: served {:?}, rebuilt {:?}",
                served.get(account),
                ours.get(account)
            )
            .into());
        }
    }
    println!(
        "block {number}: the rebuilt list has the changes of the served one, {} accounts",
        served.len()
    );
    Ok(())
}

fn number<T: std::str::FromStr>(value: &Value) -> Result<T> {
    let text = value.as_str().ok_or("not a quantity")?;
    text.parse()
        .map_err(|_| format!("not a quantity: {text}").into())
}

fn quantity(value: &Value) -> Result<u64> {
    Ok(number::<U256>(value)?.to())
}

fn rebuilt(rpc: &str, block: &Value) -> Result<List> {
    if block["requestsHash"] != NO_REQUESTS {
        return Err("the block has execution requests, which are not rebuilt".into());
    }
    let (at, time) = (quantity(&block["number"])?, quantity(&block["timestamp"])?);
    let mut list = List::new();
    let mut store = |account: Address, slot: u64, index: u64, value: U256| {
        let of = list.entry(account).or_default();
        let of = of.storage.entry(U256::from(slot)).or_default();
        of.insert(index, value);
    };
    store(HISTORY, (at - 1) % RING, 0, number(&block["parentHash"])?);
    store(ROOTS, time % RING, 0, U256::from(time));
    let root = number(&block["parentBeaconBlockRoot"])?;
    store(ROOTS, time % RING + RING, 0, root);

    let tracer = json!({ "tracer": "prestateTracer", "tracerConfig": { "diffMode": true } });
    let id = block["number"].clone();
    let traced = call(rpc, "debug_traceBlockByNumber", json!([id, tracer]))?;
    let traced = traced.as_array().ok_or("no trace")?;
    for (index, trace) in (1..).zip(traced) {
        let (pre, post) = (&trace["result"]["pre"], &trace["result"]["post"]);
        let sides = [pre, post].map(|side| side.as_object());
        let [Some(before), Some(after)] = sides else {
            return Err("a trace has no state in it".into());
        };
        let accounts: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
        for account in accounts {
            let (pre, post) = (&pre[account], &post[account]);
            let of = list.entry(account.parse()?).or_default();
            let slots: BTreeSet<&String> = [pre, post]
                .iter()
                .filter_map(|side| side["storage"].as_object())
                .flat_map(|slots| slots.keys())
                .collect();
            for slot in slots {
                // A slot that is zero after it is left out.
                let value = match &post["storage"][slot] {
                    Value::Null => U256::ZERO,
                    value => number(value)?,
                };
                let slot = of.storage.entry(slot.parse()?).or_default();
                slot.insert(index, value);
            }
            if !post["balance"].is_null() {
                of.balance.insert(index, number(&post["balance"])?);
            }
            if let Some(nonce) = post["nonce"].as_u64() {
                of.nonce.insert(index, nonce);
            }
            if let Some(code) = post["code"].as_str() {
                of.code.insert(index, code.into());
            }
        }
    }
    for withdrawal in block["withdrawals"].as_array().into_iter().flatten() {
        let account = &withdrawal["address"];
        let balance = call(rpc, "eth_getBalance", json!([account, id]))?;
        let of = list.entry(number(account)?).or_default();
        of.balance
            .insert(traced.len() as u64 + 1, number(&balance)?);
    }
    list.retain(|_, changed| *changed != Changed::default());
    Ok(list)
}

fn from_json(list: &Value) -> Result<List> {
    let mut all = List::new();
    for account in list.as_array().ok_or("no change list")? {
        let mut of = Changed::default();
        let each = |name: &str| account[name].as_array().into_iter().flatten();
        for slot in each("storageChanges") {
            let changes = of.storage.entry(number(&slot["key"])?).or_default();
            for change in slot["changes"].as_array().into_iter().flatten() {
                changes.insert(quantity(&change["index"])?, number(&change["value"])?);
            }
        }
        for change in each("balanceChanges") {
            of.balance
                .insert(quantity(&change["index"])?, number(&change["value"])?);
        }
        for change in each("nonceChanges") {
            of.nonce
                .insert(quantity(&change["index"])?, quantity(&change["value"])?);
        }
        for change in each("codeChanges") {
            let code = change["code"].as_str().ok_or("a code change has no code")?;
            of.code.insert(quantity(&change["index"])?, code.into());
        }
        if of != Changed::default() {
            all.insert(number(&account["address"])?, of);
        }
    }
    Ok(all)
}

fn to_json(list: &List) -> Value {
    let index = |index: &u64| json!(format!("{index:#x}"));
    let word = |value: &U256| json!(B256::from(*value));
    let accounts = list.iter().map(|(account, of)| {
        let storage = of.storage.iter().map(|(slot, changes)| {
            let changes = changes
                .iter()
                .map(|(at, value)| json!({ "index": index(at), "value": word(value) }));
            json!({ "key": word(slot), "changes": changes.collect::<Vec<_>>() })
        });
        let balance = of
            .balance
            .iter()
            .map(|(at, value)| json!({ "index": index(at), "value": format!("{value:#x}") }));
        let nonce = of
            .nonce
            .iter()
            .map(|(at, value)| json!({ "index": index(at), "value": format!("{value:#x}") }));
        let code = of
            .code
            .iter()
            .map(|(at, code)| json!({ "index": index(at), "code": code }));
        json!({
            "address": format!("{account:#x}"),
            "storageChanges": storage.collect::<Vec<_>>(),
            "storageReads": [],
            "balanceChanges": balance.collect::<Vec<_>>(),
            "nonceChanges": nonce.collect::<Vec<_>>(),
            "codeChanges": code.collect::<Vec<_>>(),
        })
    });
    accounts.collect()
}
