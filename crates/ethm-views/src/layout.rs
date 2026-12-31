//! A layout made from getters, for code whose compiler gave none.

use std::collections::BTreeSet;

use alloy_json_abi::Param;
use alloy_primitives::{KECCAK256_EMPTY, U256};
use ethm_eip8317::{HashOrder, Layout, LayoutEnvelope, Root, Step};
use ethm_state::{CodeIdentity, StateReader};
use serde_json::{Map, Value, json};

use crate::{
    call::ViewCall,
    env::BlockEnv,
    getter::{GetterSlot, NotGetter, probe},
    run::{FROM, RunError, ViewError, read_ahead},
    source::{Source, ToldState},
};

/// What a contract's getters say about its storage.
#[derive(Clone, Debug)]
pub struct ProbedLayout {
    /// The Layout File. It names only what a getter returned, so writes to
    /// anything else stay unnamed.
    pub file: Vec<u8>,
    /// The file, parsed.
    pub layout: Layout,
    /// Its evidence: the `getter` grade for each name in it.
    pub envelope: LayoutEnvelope,
    /// The functions that name nothing, each with the reason.
    pub left_out: Vec<(String, LeftOut)>,
}

/// Why a function gives no entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LeftOut {
    /// It is only a View.
    #[error(transparent)]
    View(#[from] NotGetter),
    /// The format cannot say how its slot is reached, or what it holds.
    #[error("a layout file cannot hold its slot")]
    Form,
    /// It runs code that no known kind of proxy leads to. A file is bound to
    /// the code that decides what storage means, and that is not known here.
    #[error("it runs code of an account that no known proxy pattern leads to")]
    Code,
    /// An earlier function named the same bits, or has the same name.
    #[error("another getter names the same place")]
    Taken,
}

/// Why getters make no layout.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// A run could not be made.
    #[error(transparent)]
    View(#[from] ViewError),
    /// There is no contract to ask, it has no code, or nothing proven says
    /// which code it runs. A file is bound to that code.
    #[error("nothing says which code runs, so there is nothing to bind a layout to")]
    Unbound,
    /// The entries do not make a valid file together. This is a bug.
    #[error("the probed layout is not valid: {0}")]
    Layout(String),
}

/// Probes the functions of one contract and makes a Layout File from those
/// that are getters, bound to the hash of the code that decides what storage
/// means: the implementation's for a proxy.
///
/// `calls` are functions of the contract that `identity` is of, each with
/// arguments, and it is what the contract runs at the point of `state`. A key
/// is told from a position by being an argument, so an address makes a better
/// one than a small number.
pub fn probe_layout(
    state: StateReader<'_>,
    env: &BlockEnv,
    identity: &CodeIdentity,
    calls: &[ViewCall],
) -> Result<ProbedLayout, ProbeError> {
    probed(&state, env, identity, calls).map_err(|error| match error {
        Problem::Run(error) => ProbeError::View(error.proven()),
        Problem::Unbound => ProbeError::Unbound,
        Problem::Layout(problem) => ProbeError::Layout(problem),
    })
}

/// The same on what a node says. `None` when the functions make no layout.
pub fn probe_layout_told(
    state: &ToldState,
    env: &BlockEnv,
    identity: &CodeIdentity,
    calls: &[ViewCall],
) -> Result<Option<ProbedLayout>, RunError> {
    match probed(state, env, identity, calls) {
        Ok(probed) => Ok(Some(probed)),
        Err(Problem::Run(error)) => Err(error),
        Err(Problem::Unbound | Problem::Layout(_)) => Ok(None),
    }
}

/// Why getters make no layout, wherever the state is from.
enum Problem {
    Run(RunError),
    Unbound,
    Layout(String),
}

fn probed(
    state: &impl Source,
    env: &BlockEnv,
    identity: &CodeIdentity,
    calls: &[ViewCall],
) -> Result<ProbedLayout, Problem> {
    let mut storage = Vec::new();
    let mut types = Map::new();
    let mut evidence = Map::new();
    let mut left_out = Vec::new();
    // The bits of each root slot that are taken, and whether by a mapping.
    let mut taken: BTreeSet<(U256, u16)> = BTreeSet::new();
    let block = env.number();
    let target = identity.account;
    let (running, code_hash) = identity
        .running()
        .filter(|(_, code_hash)| *code_hash != KECCAK256_EMPTY)
        .ok_or(Problem::Unbound)?;
    let first: Vec<_> = calls.iter().map(|it| (FROM, &it.spec)).collect();
    read_ahead(state, env, &first).map_err(Problem::Run)?;
    for call in calls {
        let name = &call.function.name;
        let probe = probe(state, env, &call.spec).map_err(Problem::Run)?;
        let getter = match probe.getter {
            Ok(getter) => getter,
            Err(reason) => {
                left_out.push((name.clone(), reason.into()));
                continue;
            }
        };
        let known = [call.spec.target, running];
        let codes = &probe.eval.reads.codes;
        if codes.iter().any(|account| !known.contains(account)) {
            left_out.push((name.clone(), LeftOut::Code));
            continue;
        }
        let Some(entry) = entry(call, &getter, &mut types) else {
            left_out.push((name.clone(), LeftOut::Form));
            continue;
        };
        let bits: BTreeSet<(U256, u16)> = (entry.lo..entry.lo + entry.bits)
            .map(|bit| (entry.root, bit))
            .collect();
        if evidence.contains_key(name) || !taken.is_disjoint(&bits) {
            left_out.push((name.clone(), LeftOut::Taken));
            continue;
        }
        taken.extend(bits);
        storage.push(json!({
            "label": name,
            "slot": entry.root.to_string(),
            "offset": entry.lo / 8,
            "type": entry.ty,
        }));
        evidence.insert(
            name.clone(),
            json!({ "getter": {
                "selector": call.function.selector(),
                "kind": "identity",
                "probed_at": block,
            }}),
        );
    }
    // The format has mappings only for a named compiler, whose language says
    // how a key is hashed. Nothing here knows the version, and no formula of
    // Solidity depends on it.
    let file = json!({
        "$comment": "Made from public getters that each return one slot unchanged. Other slots are not described.",
        "compiler": { "language": "Solidity", "version": "unknown" },
        "context": { "codeHashes": [code_hash] },
        "storage": storage,
        "types": types,
    });
    let file = file.to_string().into_bytes();
    let invalid = |error: String| Problem::Layout(error);
    let layout = Layout::parse(&file).map_err(|error| invalid(error.to_string()))?;
    let envelope = json!({
        "envelope": 1,
        "layout": layout.id().0,
        "code_hash": code_hash,
        "part": if running == target { "account" } else { "implementation" },
        "status": "active",
        "entries": evidence,
    });
    let envelope = LayoutEnvelope::parse(envelope.to_string().as_bytes())
        .map_err(|error| invalid(error.to_string()))?;
    envelope
        .check(&layout)
        .map_err(|error| invalid(error.to_string()))?;
    Ok(ProbedLayout {
        file,
        layout,
        envelope,
        left_out,
    })
}

/// Where an entry sits, and the id of its type.
struct Entry {
    root: U256,
    lo: u16,
    bits: u16,
    ty: String,
}

/// One getter as an entry: a value at a fixed position, or in a mapping of
/// one or more levels. Its types go into `types`.
fn entry(call: &ViewCall, getter: &GetterSlot, types: &mut Map<String, Value>) -> Option<Entry> {
    let Root::Slot(root) = getter.path.root() else {
        return None;
    };
    if !getter.lo.is_multiple_of(8) || !getter.bits.is_multiple_of(8) {
        return None;
    }
    let mut keys = Vec::new();
    for step in getter.path.steps() {
        match step {
            Step::Key { key, order, .. } if key.len() == 32 && *order == HashOrder::KeySlot => {
                keys.push(U256::from_be_slice(key));
            }
            _ => return None,
        }
    }
    if !keys.is_empty() && (getter.lo, getter.bits) != (0, 256) {
        // A part of a mapping's value would need a struct around it, and
        // nothing says what else is in there.
        return None;
    }
    let output = call.function.outputs.first()?;
    let mut ty = value_type(&output.ty, getter.bits, types);
    // The word each key was in the calldata says which argument it is.
    let words: Vec<U256> = call.spec.call[4..]
        .chunks_exact(32)
        .map(U256::from_be_slice)
        .collect();
    for key in keys.iter().rev() {
        let mut given = words.iter().zip(&call.function.inputs);
        let input: &Param = given.find(|(word, _)| *word == key).map(|(_, it)| it)?;
        let key = value_type(&input.ty, 0, types);
        let id = format!("t_mapping({key},{ty})");
        let label = |id: &str| types[id]["label"].as_str().unwrap_or_default().to_owned();
        let made = json!({
            "encoding": "mapping",
            "label": format!("mapping({} => {})", label(&key), label(&ty)),
            "numberOfBytes": "32",
            "key": key,
            "value": ty,
        });
        types.insert(id.clone(), made);
        ty = id;
    }
    let mapping = !keys.is_empty();
    Some(Entry {
        root: *root,
        lo: getter.lo,
        bits: if mapping { 256 } else { getter.bits },
        ty,
    })
}

/// A value type by its ABI name, when it fills the bits that were returned.
/// A getter can widen what it returns, and then the bits are all there is to
/// say. A key is always a whole word, and has 0 for `bits`.
fn value_type(name: &str, bits: u16, types: &mut Map<String, Value>) -> String {
    let number = |prefix: &str| name.strip_prefix(prefix)?.parse::<u16>().ok();
    let (decode, size) = match name {
        "address" => ("address", 160),
        "bool" => ("bool", 8),
        _ => match (number("uint"), number("int"), number("bytes")) {
            (Some(size), _, _) => ("uint", size),
            (_, Some(size), _) => ("int", size),
            (_, _, Some(size)) => ("bytes", size * 8),
            _ => ("", 0),
        },
    };
    let (name, decode, size) = if size != 0 && (bits == 0 || size == bits) {
        (name.to_owned(), decode, size)
    } else {
        let size = if bits == 0 { 256 } else { bits };
        (format!("uint{size}"), "uint", size)
    };
    let id = format!("t_{name}");
    types.entry(id.clone()).or_insert_with(|| {
        json!({
            "encoding": "inplace",
            "decodeAs": decode,
            "label": name,
            "numberOfBytes": (size / 8).to_string(),
        })
    });
    id
}
