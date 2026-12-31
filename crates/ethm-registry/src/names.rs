//! Whether a layout names a slot as the contract itself does.
//!
//! Live writes show that a slot has the structure a layout gives it. They
//! cannot show its name: two mappings of balances look the same. A contract
//! with a public getter of that name says which slot it is, so the two are
//! held against each other here. What the getter returns is tested by
//! [`ethm_views::probe_getter`].

use std::collections::BTreeSet;

use alloy_primitives::{Address, B256, U256};
use ethm_core::Header;
use ethm_eip8317::{ContradictionKind, EntryPath, Hit, Layout, Observation, Seen, ValueKind};
use ethm_state::{CodeIdentity, State, StatePoint};
use ethm_views::{BlockEnv, GetterSlot, ViewCall, probe_getter};

use crate::{
    getters::{in_code, known},
    probe::{ProbeFailed, given},
    tree::{LocalTree, RegistryError},
};

/// Names a variable has that its getter does not, each with the getter's. They
/// are common words, so one says something only of an entry that
/// [`could_be`] what the getter returns.
const ALIASES: [(&str, &str); 4] = [
    ("balances", "balanceOf"),
    ("allowed", "allowance"),
    ("allowances", "allowance"),
    ("owners", "ownerOf"),
];
/// The arguments of the getters a compiler makes for a public variable, as
/// far as made-up ones can be told from anything else.
const SHAPES: [&str; 6] = [
    "()",
    "(address)",
    "(uint256)",
    "(bytes32)",
    "(address,address)",
    "(address,uint256)",
];

/// What a getter says of the entry it has the name of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Said {
    /// It returns the entry's own value.
    Agrees,
    /// It returns another slot, or more bits than the entry has.
    Differs(GetterSlot),
    /// Nothing, and why: it computes its answer, for one.
    Nothing(String),
}

/// One entry of a layout held against a function of the contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameCheck {
    /// The top-level label of the entry.
    pub entry: String,
    /// The function.
    pub function: String,
    /// What it says.
    pub said: Said,
}

/// Holds the entries of a layout against the getters of a contract at the
/// end of a block.
///
/// `identity` is what the contract runs there. A function is asked when its
/// name is the label's without the `_`, `s_` or `m_` before it, or the one
/// that a token standard has for it. `calls` are signatures with their
/// arguments after a space each. When it is empty, the functions many
/// contracts have, those in `more` and the ones a compiler would make are
/// tried, as far as their selectors are in the code.
pub fn check_names(
    state: &State,
    header: &Header,
    identity: &CodeIdentity,
    layout: &Layout,
    calls: &[String],
    more: &str,
) -> Result<Vec<NameCheck>, ProbeFailed> {
    let at = StatePoint::end(header.hash());
    let contract = identity.account;
    let running = identity.running().map_or(contract, |(address, _)| address);
    let labels: Vec<(&str, BTreeSet<String>)> =
        layout.labels().map(|label| (label, names(label))).collect();
    let views = if calls.is_empty() {
        let mut signatures: BTreeSet<String> = known(more).into_iter().collect();
        for name in labels.iter().flat_map(|(_, names)| names) {
            signatures.extend(SHAPES.map(|shape| format!("{name}{shape}(uint256)")));
        }
        let is_named = |signature: &String| {
            let name = signature.split('(').next().unwrap_or_default();
            labels.iter().any(|(_, names)| names.contains(name))
        };
        signatures.retain(is_named);
        in_code(contract, &state.code(running, at)?, signatures)?
    } else {
        given(contract, calls)?
    };
    let env = BlockEnv::of(state, header)?;
    let mut asked: BTreeSet<[u8; 4]> = BTreeSet::new();
    let mut found = Vec::new();
    for view in &views {
        let name = &view.function.name;
        let of: Vec<&str> = labels
            .iter()
            .filter(|(_, names)| names.contains(name))
            .map(|(label, _)| *label)
            .collect();
        if of.is_empty() || !asked.insert(view.function.selector().0) {
            continue;
        }
        let probe = probe_getter(state.at(at)?, &env, &view.spec)?;
        let elsewhere = |account: &Address| ![contract, running].contains(account);
        let getter = if probe.eval.reads.codes.iter().any(elsewhere) {
            Err("it runs code of another account".to_owned())
        } else {
            probe.getter.map_err(|why| why.to_string())
        };
        for label in of {
            found.push(NameCheck {
                entry: label.into(),
                function: view.function.signature(),
                said: match &getter {
                    Ok(getter) => compared(layout, label, view, getter),
                    Err(why) => Said::Nothing(why.clone()),
                },
            });
        }
    }
    Ok(found)
}

/// A label without what marks a variable as one of the contract's own.
fn bare(label: &str) -> &str {
    let bare = label.trim_matches('_');
    bare.strip_prefix("s_")
        .or_else(|| bare.strip_prefix("m_"))
        .unwrap_or(bare)
}

/// The names a getter of a variable with this label can have.
fn names(label: &str) -> BTreeSet<String> {
    let bare = bare(label);
    let is_word = |text: &str| {
        text.starts_with(|first: char| first.is_ascii_alphabetic())
            && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let alias = ALIASES.iter().find(|(name, _)| *name == bare);
    [label, bare]
        .into_iter()
        .chain(alias.map(|(_, getter)| *getter))
        .filter(|name| is_word(name.trim_start_matches('_')))
        .map(str::to_owned)
        .collect()
}

/// Whether a getter has the entry's name only through [`ALIASES`].
fn is_alias(label: &str, function: &str) -> bool {
    bare(label) != function && label != function
}

/// Whether the entry could hold what the getter returns, wherever it is: its
/// keys have the types of the getter's arguments, and a value under them is as
/// wide as the answer. The length of a list is no such value. The owners of a wallet are in a mapping from an
/// address, and `ownerOf` takes a number. A list of who is allowed holds a
/// `bool`, and `allowance` gives an amount.
fn could_be(layout: &Layout, label: &str, view: &ViewCall, getter: &GetterSlot) -> bool {
    let takes = |hit: &Hit| {
        let mut keys = hit.keys.iter().zip(&view.function.inputs);
        keys.all(|(key, input)| match key {
            ValueKind::Address => input.ty == "address",
            ValueKind::Uint => input.ty == "uint256",
            _ => false,
        })
    };
    let arguments = view.spec.call.get(4..).unwrap_or_default();
    let mut entry = EntryPath::named(label);
    // A value can be behind fewer keys than the getter has arguments.
    for argument in arguments.chunks_exact(32) {
        entry = entry.word_key(U256::from_be_slice(argument));
        let Ok(path) = layout.slot_of(&entry) else {
            return false;
        };
        let under = layout.locate(path.eval(), Some(&path)).hits;
        if !under.is_empty() {
            return under
                .iter()
                .any(|hit| takes(hit) && hit.kind != ValueKind::Length && hit.bits >= getter.bits);
        }
    }
    false
}

/// Whether what a getter returns is the entry with this label.
fn compared(layout: &Layout, label: &str, view: &ViewCall, getter: &GetterSlot) -> Said {
    let located = layout.locate(getter.slot, Some(&getter.path));
    let of_entry = |hit: &&Hit| hit.label[0] == label && hit.lo == getter.lo;
    match located.hits.iter().find(of_entry) {
        Some(hit) if hit.bits == getter.bits => Said::Agrees,
        Some(hit) if hit.bits > getter.bits => Said::Nothing(format!(
            "{} returns {} of its {} bits",
            view.function.name, getter.bits, hit.bits
        )),
        _ if is_alias(label, &view.function.name) && !could_be(layout, label, view, getter) => {
            Said::Nothing("its answer has another type than the entry".into())
        }
        _ => Said::Differs(getter.clone()),
    }
}

/// Writes down in a tree what the getters of an account at a block of a chain
/// showed wrong about its layout for this code: the entry then has no grade. Gives the entries that lost theirs.
///
/// A compiler's name is not taken away by a function of the same name: the
/// source can have both, and they need not be about one slot.
pub fn note_names(
    tree: &LocalTree,
    (chain_id, header, account): (u64, &Header, Address),
    code_hash: B256,
    layout: &Layout,
    checks: &[NameCheck],
) -> Result<Vec<String>, RegistryError> {
    let candidates = tree.candidates(code_hash)?;
    let Some(known) = candidates
        .into_iter()
        .find(|one| one.layout.id() == layout.id())
    else {
        return Ok(Vec::new());
    };
    let mut envelope = known.envelope;
    let mut noted = Vec::new();
    for check in checks {
        let Said::Differs(getter) = &check.said else {
            continue;
        };
        let is_noted = envelope
            .contradictions()
            .iter()
            .any(|one| one.kind == ContradictionKind::GetterMismatch && one.entry == check.entry);
        if is_noted || envelope.is_built(&check.entry) {
            continue;
        }
        let seen = Seen {
            chain_id,
            block: header.number(),
            idx: 0,
            account,
            slot: getter.slot,
        };
        let entry = EntryPath::named(&check.entry);
        envelope = envelope.record(&Observation::getter_mismatch(seen, &entry));
        noted.push(check.entry.clone());
    }
    if !noted.is_empty() {
        tree.note(&envelope)?;
    }
    Ok(noted)
}

#[cfg(test)]
mod tests {
    use ethm_eip8317::SlotPath;
    use serde_json::json;

    use super::*;

    /// A token that packs a balance of 128 bits beside its other fields. No
    /// recorded contract does, so the getter's answer is made here.
    #[test]
    fn a_field_beside_others_can_be_what_a_getter_returns() {
        let value = |kind: &str, bytes: &str| json!({ "encoding": "inplace", "decodeAs": kind, "label": kind, "numberOfBytes": bytes });
        let mapping = |value: &str| json!({ "encoding": "mapping", "label": "mapping", "numberOfBytes": "32", "key": "address", "value": value });
        let file = json!({
            "compiler": { "language": "Solidity", "version": "0.8.24" },
            "context": { "codeHashes": [B256::ZERO] },
            "storage": [
                { "label": "balances", "slot": "0", "type": "packed" },
                { "label": "_balances", "slot": "1", "type": "flags" },
            ],
            "types": {
                "address": value("address", "20"),
                "bool": value("bool", "1"),
                "uint128": value("uint", "16"),
                "account": { "encoding": "inplace_struct", "label": "struct Account", "numberOfBytes": "32", "members": [
                    { "label": "frozen", "slot": "0", "type": "bool" },
                    { "label": "amount", "slot": "0", "offset": 1, "type": "uint128" },
                ] },
                "packed": mapping("account"),
                "flags": mapping("bool"),
            },
        });
        let layout = Layout::parse(file.to_string().as_bytes()).unwrap();
        let call = format!("balanceOf(address)(uint256) {}", Address::repeat_byte(0x11));
        let view = given(Address::ZERO, &[call]).unwrap().remove(0);
        let getter = |bits| GetterSlot {
            slot: U256::from(9),
            path: SlotPath::slot(U256::from(9)),
            lo: 0,
            bits,
        };
        assert!(could_be(&layout, "balances", &view, &getter(128)));
        assert!(!could_be(&layout, "balances", &view, &getter(256)));
        assert!(!could_be(&layout, "_balances", &view, &getter(128)));
    }
}
