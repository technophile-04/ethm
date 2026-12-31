//! What a file declares under each of its labels.

mod common;

use common::{file, solidity};
use ethm_eip8317::{Layout, LayoutError};
use serde_json::{Value, json};

/// Each label with whether it has parts, and the plain values it covers.
fn declared(file: &Value) -> Vec<(String, bool, u64)> {
    let json = serde_json::to_vec(file).unwrap();
    let (layout, declared) = Layout::parse_declared(&json).unwrap();
    assert_eq!(layout, Layout::parse(&json).unwrap());
    let all = declared.into_iter();
    all.map(|one| (one.label, one.has_parts, one.plain))
        .collect()
}

fn array(of: &str, length: u64, bytes: u64) -> Value {
    json!({ "encoding": "inplace_array", "label": of, "value": of, "length": length,
        "numberOfBytes": bytes.to_string() })
}

#[test]
fn every_label_is_there_with_what_it_covers() {
    let types = json!({
        "t_flags": { "encoding": "bitfield", "label": "uint256", "numberOfBytes": "32", "bitranges": [
            { "label": "amount", "bits": [254, 0], "type": "t_uint256" },
            { "label": "frozen", "bit": 255, "type": "t_bool" },
        ] },
        "t_pair": { "encoding": "inplace_struct", "label": "struct Pair", "numberOfBytes": "64", "members": [
            { "label": "left", "slot": "0", "type": "t_bytes32" },
            { "label": "right", "slot": "1", "type": "t_address" },
        ] },
        "t_blob": { "encoding": "bytes", "decodeAs": "bytes", "label": "bytes", "numberOfBytes": "32" },
        "t_row": array("t_uint256", 30, 960),
        "t_table": array("t_row", 20, 19_200),
        "t_pairs": array("t_pair", 300, 19_200),
        "t_owners": array("t_address", 300, 9_600),
        "t_blobs": array("t_blob", 300, 9_600),
        "t_list": { "encoding": "dynamic_array", "label": "uint256[]", "value": "t_uint256", "numberOfBytes": "32" },
        "t_map": { "encoding": "mapping", "label": "mapping", "key": "t_address", "value": "t_uint256", "numberOfBytes": "32" },
    });
    let entry = |label: &str, slot: u64, ty: &str| json!({ "label": label, "slot": slot.to_string(), "type": ty });
    let storage = json!([
        entry("table", 10_000, "t_table"),
        entry("cap", 0, "t_uint256"),
        entry("paused", 1, "t_bool"),
        entry("name", 2, "t_string"),
        entry("slot3", 3, "t_flags"),
        entry("pair", 4, "t_pair"),
        entry("list", 6, "t_list"),
        entry("balances", 7, "t_map"),
        entry("pairs", 20_000, "t_pairs"),
        entry("owners", 30_000, "t_owners"),
        entry("blobs", 40_000, "t_blobs"),
    ]);
    let expected = [
        // The entries, as the file has them.
        ("table", false, 600),
        ("cap", false, 1),
        ("paused", false, 0),
        ("name", false, 0),
        ("slot3", true, 0),
        ("pair", true, 0),
        ("list", false, 0),
        ("balances", false, 0),
        ("pairs", false, 0),
        ("owners", false, 0),
        ("blobs", false, 300),
        // The bit ranges, then the members.
        ("amount", false, 1),
        ("frozen", false, 0),
        ("left", false, 1),
        ("right", false, 0),
    ];
    let found = declared(&solidity(storage, types));
    let found: Vec<_> = found.iter().map(|(a, b, c)| (a.as_str(), *b, *c)).collect();
    assert_eq!(found, expected);
}

/// In Vyper both take the same slots, and only the file says which is text.
#[test]
fn text_is_told_from_raw_bytes_in_every_language() {
    let text = |kind: &str| json!({ "encoding": "bytes", "decodeAs": kind, "label": kind, "numberOfBytes": "64" });
    let types = json!({ "t_string": text("string"), "t_blob": text("bytes"),
        "t_names": array("t_string", 300, 19_200), "t_blobs": array("t_blob", 300, 19_200) });
    let storage = json!([
        { "label": "names", "slot": "0", "type": "t_names" },
        { "label": "blobs", "slot": "1000", "type": "t_blobs" },
    ]);
    assert_eq!(
        declared(&file("Vyper", "0.4.0", storage, types)),
        [("names".into(), false, 0), ("blobs".into(), false, 300)]
    );
}

#[test]
fn a_file_that_is_not_valid_declares_nothing() {
    // An array that holds itself would have no end.
    let types = json!({ "t_loop": array("t_loop", 2, 64) });
    let storage = json!([{ "label": "a", "slot": "0", "type": "t_loop" }]);
    let json = serde_json::to_vec(&solidity(storage, types)).unwrap();
    let error = Layout::parse_declared(&json).unwrap_err();
    assert!(matches!(error, LayoutError::Type { .. }), "{error}");
}
