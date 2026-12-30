//! `--json`: one typed object, never truncated.
//!
//! The shape is versioned by `format`. Every string that did not come from
//! this program is an object with `"untrusted": true`, cut at 64 characters.
//!
//! A decoded integer is a decimal string: the value of a `uint`, an `int` or
//! a length, and an array index. Addresses, hashes, slots and raw bytes are
//! lowercase `0x` hex.

use alloy_primitives::U256;
use ethm_core::{Class, Coverage, FORMAT, Fact, FactKind, KeyOrigin, PlaceGrade, ValueGrade};
use ethm_eip8317::{HashOrder, KeyEnc, NamedValue, Root, SlotPath, Step, ValueKind};
use serde_json::{Value, json};

use crate::{Failure, Scope, text};

fn untrusted(text: &str) -> Value {
    let cut: String = text.chars().take(64).collect();
    json!({ "text": cut, "untrusted": true })
}

fn word(value: U256) -> Value {
    json!(format!("{value:#x}"))
}

fn decimal(value: U256) -> Value {
    json!(value.to_string())
}

/// The bytes of one named value. An integer is its decimal digits, with a
/// sign for a negative `int`. Everything else is the bytes as hex, and so
/// are bytes that are not a value of the type.
fn decoded(value: &NamedValue, bytes: &[u8]) -> Value {
    match value.kind {
        ValueKind::Uint | ValueKind::Length if value.valid => decimal(U256::from_be_slice(bytes)),
        ValueKind::Int if value.valid => json!(text::signed(bytes, value.bits).to_string()),
        _ => json!(alloy_primitives::hex::encode_prefixed(bytes)),
    }
}

fn path(path: &SlotPath) -> Value {
    let root = match path.root() {
        Root::Slot(slot) => json!({ "slot": word(*slot) }),
        Root::Erc1967(role) => json!({ "erc1967": role.name() }),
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
    let subject = match fact.kind {
        FactKind::Storage(_) => "storage",
        FactKind::Balance => "balance",
        FactKind::Nonce => "nonce",
        FactKind::Code => "code",
    };
    // What only a storage write has is null for the rest.
    let storage = fact.storage();
    let naming = storage.and_then(|storage| storage.naming.as_ref()).map(|naming| {
        let values: Vec<Value> = naming
            .values
            .iter()
            .enumerate()
            .map(|(position, value)| {
                let text = (value.kind == ValueKind::String)
                    .then(|| untrusted(&String::from_utf8_lossy(&value.new)));
                json!({
                    "label": value.label.iter().map(|label| untrusted(label)).collect::<Vec<_>>(),
                    "indices": naming.indices_of(position).into_iter().map(decimal).collect::<Vec<_>>(),
                    "kind": kind(value.kind),
                    "lo": value.lo,
                    "bits": value.bits,
                    "new": decoded(value, &value.new),
                    "old": value.old.as_ref().map(|old| decoded(value, old)),
                    "changed": value.changed,
                    "valid": value.valid,
                    "enum_name": value.enum_name.as_deref().map(untrusted),
                    "text": text,
                })
            })
            .collect();
        json!({
            "layout": naming.layout.0,
            "entry": naming.entry().map(untrusted),
            "keys": naming.keys.iter().map(|key| kind(*key)).collect::<Vec<_>>(),
            "indices": naming.indices.iter().copied().map(decimal).collect::<Vec<_>>(),
            "values": values,
        })
    });
    json!({
        "fact_id": fact.id(),
        "idx": fact.at.idx,
        "account": fact.account,
        "subject": subject,
        "slot": storage.map(|storage| word(storage.slot)),
        "new": word(fact.new),
        "old": fact.old.map(word),
        "path": storage.and_then(|storage| storage.path.as_ref()).map(path),
        "naming": naming,
        "unexplained": storage.map(|storage| word(storage.unexplained)),
        "grades": {
            "value": match fact.value {
                ValueGrade::Chain => "chain",
                ValueGrade::Unverified => "unverified",
            },
            "place": storage.map(|storage| match storage.place() {
                PlaceGrade::Hash => "hash",
                PlaceGrade::None => "none",
            }),
            "name": storage.map(|storage| storage.name_grades().iter().map(|grade| format!("{grade:?}").to_lowercase()).collect::<Vec<_>>()),
            "key_origin": storage.map(|storage| match storage.key_origin {
                KeyOrigin::None => "none",
                KeyOrigin::Committed => "committed",
                KeyOrigin::Supplied => "supplied",
            }),
        },
        "tokens": fact.tokens().into_iter().map(|token| token.token()).collect::<Vec<_>>(),
        "class": fact.class().map(Class::word),
    })
}

/// The answer of `ethm diff`. With a `refusal` the answer is whole and the
/// reader's own policy turned it down: `ok` is false, and the object carries
/// the error beside the data it is about.
pub(crate) fn diff(scope: &Scope, refusal: Option<&Failure>) -> Value {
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
        .contradictions
        .iter()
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
    let mut answer = json!({
        "ok": refusal.is_none(),
        "ethm": env!("CARGO_PKG_VERSION"),
        "format": FORMAT,
        "network": scope.block.network.name(),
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
    });
    if let Some(refusal) = refusal {
        answer["error"] = error_body(refusal);
    }
    answer
}

fn error_body(failure: &Failure) -> Value {
    json!({
        "code": failure.code,
        "message": failure.message,
        "hint": failure.hint,
    })
}

/// A failure, in place of the answer.
pub(crate) fn error(failure: &Failure) -> Value {
    json!({ "ok": false, "error": error_body(failure) })
}

#[cfg(test)]
mod tests {
    use alloy_primitives::Bytes;

    use super::*;

    fn value(kind: ValueKind, bits: u16, new: &[u8], valid: bool) -> NamedValue {
        NamedValue {
            label: vec!["x".into()],
            kind,
            lo: 0,
            bits,
            new: Bytes::copy_from_slice(new),
            old: None,
            changed: None,
            valid,
            enum_name: None,
        }
    }

    /// A decoded integer is its decimal digits, and everything else is hex.
    #[test]
    fn decoded_integers_are_decimal_strings_and_the_rest_is_hex() {
        let read = |kind, bits, bytes: &[u8], valid| {
            let value = value(kind, bits, bytes, valid);
            decoded(&value, &value.new)
        };
        assert_eq!(read(ValueKind::Uint, 16, &[0x01, 0x00], true), "256");
        assert_eq!(read(ValueKind::Length, 256, &[0x2a], true), "42");
        assert_eq!(read(ValueKind::Int, 24, &[0xff, 0xff, 0xfb], true), "-5");
        assert_eq!(read(ValueKind::Int, 24, &[0x00, 0x00, 0x05], true), "5");
        // More digits than a JSON number holds.
        assert_eq!(
            read(ValueKind::Uint, 256, &[0xff; 32], true),
            U256::MAX.to_string()
        );
        assert_eq!(read(ValueKind::Bool, 8, &[1], true), "0x01");
        assert_eq!(
            read(ValueKind::Bytes, 32, &[0xAB, 0xCD, 0, 1], true),
            "0xabcd0001"
        );
        assert_eq!(
            read(ValueKind::Address, 160, &[0xAA; 20], true),
            format!("0x{}", "aa".repeat(20))
        );
        // Bytes that are not a value of the type are never read as one.
        assert_eq!(read(ValueKind::Uint, 16, &[0x01, 0x00], false), "0x0100");
        assert_eq!(read(ValueKind::Int, 8, &[0xff], false), "0xff");
    }
}
