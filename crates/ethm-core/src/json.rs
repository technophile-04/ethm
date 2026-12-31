//! The JSON projection of Facts: for reading, and never hashed (ADR-0002).
//!
//! Every program that shows a Fact as JSON shows it through here, so the
//! `ethm` binary and a browser give one shape. It is versioned by
//! [`FORMAT`](crate::FORMAT).
//!
//! A decoded integer is a decimal string: the value of a `uint`, an `int` or
//! a length, and an array index. Addresses, hashes, slots and raw bytes are
//! lowercase `0x` hex. Text that did not come from this program is an object
//! with `"untrusted": true`, cut at 64 characters.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use alloy_primitives::{B256, I256, U256};
use ethm_eip8317::{
    Contradiction, HashOrder, KeyEnc, NameGrades, NamedValue, Root, SlotPath, Step, ValueKind,
};
use serde_json::{Value, json};

use crate::{
    change_list::ValueGrade,
    fact::{
        Class, Coverage, CrossCheck, Fact, FactKind, FactStream, KeyOrigin, PlaceGrade, TrustGrade,
    },
};

/// Text that did not come from this program, cut at 64 characters.
pub fn untrusted(text: &str) -> Value {
    untrusted_up_to(64, text)
}

/// The same, cut at `most` characters.
pub fn untrusted_up_to(most: usize, text: &str) -> Value {
    let cut: String = text.chars().take(most).collect();
    json!({ "text": cut, "untrusted": true })
}

/// A slot, a mask or a raw value.
pub fn word(value: U256) -> Value {
    json!(format!("{value:#x}"))
}

/// A decoded number, as its digits.
pub fn decimal(value: U256) -> Value {
    json!(value.to_string())
}

fn decoded(value: &NamedValue, bytes: &[u8]) -> Value {
    decoded_as(value.kind, value.bits, value.valid, bytes)
}

/// The bytes of one named value. An integer is its decimal digits, with a
/// sign for a negative `int`. Everything else is the bytes as hex, and so
/// are bytes that are not a value of the type.
pub fn decoded_as(kind: ValueKind, bits: u16, valid: bool, bytes: &[u8]) -> Value {
    match kind {
        ValueKind::Uint | ValueKind::Length if valid => decimal(U256::from_be_slice(bytes)),
        ValueKind::Int if valid => json!(signed(bytes, bits).to_string()),
        _ => json!(alloy_primitives::hex::encode_prefixed(bytes)),
    }
}

/// A Slot Path, with the slot it leads to.
pub fn path(path: &SlotPath) -> Value {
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

/// What a value is read as.
pub fn kind(kind: ValueKind) -> &'static str {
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

/// The grades a name has earned.
pub fn name_grades(grades: NameGrades) -> Vec<&'static str> {
    grades
        .iter()
        .map(|grade| TrustGrade::from(grade).token())
        .collect()
}

fn value_grade(grade: ValueGrade) -> &'static str {
    match grade {
        ValueGrade::Chain => "chain",
        ValueGrade::Unverified => "unverified",
    }
}

/// One Fact, with its id. What only a storage write has is null for the rest.
pub fn fact(fact: &Fact) -> Value {
    let subject = match fact.kind {
        FactKind::Storage(_) => "storage",
        FactKind::Balance => "balance",
        FactKind::Nonce => "nonce",
        FactKind::Code => "code",
    };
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
            "value": value_grade(fact.value),
            "place": storage.map(|storage| match storage.place() {
                PlaceGrade::Hash => "hash",
                PlaceGrade::None => "none",
            }),
            "name": storage.map(|storage| name_grades(storage.name_grades())),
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

/// The storage writes by class.
pub fn coverage(coverage: Coverage) -> Value {
    json!({
        "writes": coverage.writes,
        "named": coverage.named,
        "located": coverage.located,
        "dark": coverage.dark,
    })
}

/// What a write showed wrong about an entry of a layout.
pub fn contradiction(layout: B256, found: &Contradiction) -> Value {
    json!({
        "layout": layout,
        "kind": found.kind.name(),
        "entry": untrusted(&found.entry),
        "block": found.block,
        // What a contract holds at the end of a block is no write.
        "idx": (found.idx != u32::MAX).then_some(found.idx),
        "account": found.account,
        "slot": word(found.slot),
        "mask": word(found.mask),
    })
}

/// A standard event held against the writes of its transaction.
pub fn check(check: &CrossCheck) -> Value {
    json!({
        "idx": check.idx,
        "account": check.account,
        "event": check.event.name(),
        "log": check.log,
        "verdict": check.verdict.word(),
        "slots": check.slots.iter().map(|slot| word(*slot)).collect::<Vec<_>>(),
    })
}

/// A whole stream: its header, its Facts and what they showed wrong. The
/// hash of the stream is in it, and the canonical bytes are
/// [`FactStream::encode`].
pub fn stream(stream: &FactStream) -> Value {
    let header = &stream.header;
    json!({
        "stream_hash": stream.hash(),
        "header": {
            "format": header.format,
            "chain_id": header.chain_id,
            "block_number": header.block_number,
            "block_hash": header.block_hash,
            "value": value_grade(header.value),
            "change_list": header.change_list,
            "layout_set": header.layout_set,
            "hint_set": header.hint_set,
            "prestate": header.prestate,
            "coverage": coverage(header.coverage),
            "checks": header.checks.iter().map(check).collect::<Vec<_>>(),
        },
        "facts": stream.facts.iter().map(fact).collect::<Vec<_>>(),
        "contradictions": stream
            .contradictions
            .iter()
            .map(|(layout, found)| contradiction(layout.0, found))
            .collect::<Vec<_>>(),
    })
}

/// A two's complement integer of `bits` bits, read from big-endian bytes.
pub fn signed(value: &[u8], bits: u16) -> I256 {
    let number = U256::from_be_slice(value);
    let width = usize::from(bits.clamp(1, 256));
    let negative = number.bit(width - 1);
    I256::from_raw(if negative && width < 256 {
        number | (U256::MAX << width)
    } else {
        number
    })
}

#[cfg(test)]
mod tests {
    use alloc::vec;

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

    #[test]
    fn a_signed_value_is_read_at_its_own_width() {
        assert_eq!(signed(&[0xff, 0xff, 0xfb], 24).to_string(), "-5");
        assert_eq!(signed(&[0x00, 0x00, 0x05], 24).to_string(), "5");
        assert_eq!(signed(&[0xff; 32], 256).to_string(), "-1");
    }
}
