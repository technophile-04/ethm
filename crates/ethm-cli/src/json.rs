//! `--json`: one typed object, never truncated.
//!
//! The shape is versioned by `format`. Every string that did not come from
//! this program is an object with `"untrusted": true`, cut at 64 characters.

use alloy_primitives::U256;
use ethm_core::{Class, Coverage, FORMAT, Fact, KeyOrigin, PlaceGrade, Subject, ValueGrade};
use ethm_eip8317::{HashOrder, KeyEnc, Root, SlotPath, Step, ValueKind};
use serde_json::{Value, json};

use crate::{Failure, Scope};

fn untrusted(text: &str) -> Value {
    let cut: String = text.chars().take(64).collect();
    json!({ "text": cut, "untrusted": true })
}

fn word(value: U256) -> Value {
    json!(format!("{value:#x}"))
}

fn path(path: &SlotPath) -> Value {
    let root = match path.root() {
        Root::Slot(slot) => json!({ "slot": word(*slot) }),
        Root::Erc1967(role) => json!({ "erc1967": role }),
        Root::Erc7201(id) => json!({ "erc7201": untrusted(id) }),
        Root::Keccak(id) => json!({ "keccak": untrusted(id) }),
    };
    let steps: Vec<Value> = path
        .steps()
        .iter()
        .map(|step| match step {
            Step::Key { key, enc, order } => json!({
                "key": key,
                "enc": match enc {
                    KeyEnc::Word => "word",
                    KeyEnc::Raw => "raw",
                    KeyEnc::Hashed => "hashed",
                },
                "order": match order {
                    HashOrder::KeySlot => "key_slot",
                    HashOrder::SlotKey => "slot_key",
                },
            }),
            Step::Deref => json!("deref"),
            Step::Add(offset) => json!({ "add": word(*offset) }),
        })
        .collect();
    json!({ "root": root, "steps": steps, "slot": word(path.eval()) })
}

fn kind(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Uint => "uint",
        ValueKind::Int => "int",
        ValueKind::Address => "address",
        ValueKind::Bool => "bool",
        ValueKind::Bytes => "bytes",
        ValueKind::String => "string",
        ValueKind::Length => "length",
    }
}

fn fact(fact: &Fact) -> Value {
    let (subject, slot) = match fact.subject {
        Subject::Storage(slot) => ("storage", Some(word(slot))),
        Subject::Balance => ("balance", None),
        Subject::Nonce => ("nonce", None),
        Subject::Code => ("code", None),
    };
    let naming = fact.naming.as_ref().map(|naming| {
        let values: Vec<Value> = naming
            .values
            .iter()
            .map(|value| {
                let text = (value.kind == ValueKind::String)
                    .then(|| untrusted(&String::from_utf8_lossy(&value.new)));
                json!({
                    "label": value.label.iter().map(|label| untrusted(label)).collect::<Vec<_>>(),
                    "kind": kind(value.kind),
                    "lo": value.lo,
                    "bits": value.bits,
                    "new": value.new,
                    "old": value.old,
                    "changed": value.changed,
                    "valid": value.valid,
                    "text": text,
                })
            })
            .collect();
        json!({
            "layout": naming.layout.0,
            "entry": untrusted(&naming.entry),
            "keys": naming.keys.iter().map(|key| kind(*key)).collect::<Vec<_>>(),
            "indices": naming.indices.iter().map(|index| word(*index)).collect::<Vec<_>>(),
            "values": values,
        })
    });
    json!({
        "fact_id": fact.id(),
        "idx": fact.at.idx,
        "account": fact.account,
        "subject": subject,
        "slot": slot,
        "new": word(fact.new),
        "old": fact.old.map(word),
        "path": fact.path.as_ref().map(path),
        "naming": naming,
        "unexplained": word(fact.unexplained),
        "grades": {
            "value": match fact.grades.value {
                ValueGrade::Chain => "chain",
                ValueGrade::Unverified => "unverified",
            },
            "place": match fact.grades.place {
                PlaceGrade::Hash => "hash",
                PlaceGrade::None => "none",
            },
            "name": fact.grades.name.iter().map(|grade| format!("{grade:?}").to_lowercase()).collect::<Vec<_>>(),
            "key_origin": match fact.grades.key_origin {
                KeyOrigin::None => "none",
                KeyOrigin::Committed => "committed",
                KeyOrigin::Supplied => "supplied",
            },
        },
        "tokens": fact.tokens().into_iter().map(|token| token.token()).collect::<Vec<_>>(),
        "class": fact.class().map(Class::word),
    })
}

/// The answer of `ethm diff`.
pub(crate) fn diff(scope: &Scope) -> Value {
    let input = &scope.block.input;
    let facts: Vec<&Fact> = scope.facts().collect();
    let coverage = Coverage::of(facts.iter().copied());
    let checks: Vec<Value> = scope
        .stream
        .header
        .checks
        .iter()
        .filter(|check| scope.holds(check.idx))
        .map(|check| {
            json!({
                "idx": check.idx,
                "account": check.account,
                "event": check.event.name(),
                "log": check.log,
                "verdict": check.verdict.word(),
                "slots": check.slots.iter().map(|slot| word(*slot)).collect::<Vec<_>>(),
            })
        })
        .collect();
    let contradictions: Vec<Value> = scope
        .stream
        .contradictions
        .iter()
        .filter(|(_, contradiction)| scope.holds(contradiction.idx))
        .map(|(layout, contradiction)| {
            json!({
                "layout": layout.0,
                "kind": contradiction.kind.name(),
                "entry": untrusted(&contradiction.entry),
                "idx": contradiction.idx,
                "account": contradiction.account,
                "slot": word(contradiction.slot),
                "mask": word(contradiction.mask),
            })
        })
        .collect();
    json!({
        "ok": true,
        "ethm": env!("CARGO_PKG_VERSION"),
        "format": FORMAT,
        "network": scope.block.network,
        "trust": {
            "header": "hashes to the block hash in the fixture",
            "transactions": "match the header's transactionsRoot",
            "receipts": "match the header's receiptsRoot",
            "change_list": if scope.block.committed() { "committed" } else { "unverified" },
        },
        "data": {
            "block": {
                "chain_id": input.chain_id(),
                "number": input.number(),
                "hash": input.hash(),
            },
            "tx": scope.tx,
            "stream_hash": scope.stream.hash(),
            "coverage": {
                "writes": coverage.writes,
                "named": coverage.named,
                "located": coverage.located,
                "dark": coverage.dark,
            },
            "facts": facts.into_iter().map(fact).collect::<Vec<_>>(),
            "checks": checks,
            "contradictions": contradictions,
        },
        "refs": {},
        "truncated": false,
    })
}

/// A failure, in place of the answer.
pub(crate) fn error(failure: &Failure) -> Value {
    json!({
        "ok": false,
        "error": {
            "code": failure.code,
            "message": failure.message,
            "hint": failure.hint,
        },
    })
}
