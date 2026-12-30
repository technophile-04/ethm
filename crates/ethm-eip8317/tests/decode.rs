//! Reading values out of a slot, and saying which changed bits they explain.

mod common;

use alloy_primitives::{U256, address, hex};
use common::{example, file, parse, slot, solidity};
use ethm_eip8317::{EntryPath, Layout, ValueKind};
use serde_json::json;

fn word(hex: &str) -> U256 {
    slot(hex)
}

fn packed() -> Layout {
    parse(&solidity(
        json!([
            { "label": "a", "slot": "0", "type": "t_uint8" },
            { "label": "b", "slot": "0", "offset": 1, "type": "t_uint8" },
            { "label": "c", "slot": "0", "offset": 2, "type": "t_uint16" },
            { "label": "paused", "slot": "1", "type": "t_bool" },
            { "label": "owner", "slot": "1", "offset": 1, "type": "t_address" },
            { "label": "tick", "slot": "2", "type": "t_int24" },
            { "label": "status", "slot": "2", "offset": 3, "type": "t_enum(Status)" },
            { "label": "selector", "slot": "2", "offset": 4, "type": "t_bytes4" },
            { "label": "name", "slot": "3", "type": "t_string" }
        ]),
        json!({
            "t_enum(Status)": { "encoding": "inplace", "decodeAs": "uint", "enumValues": ["Disabled", "Active", "Frozen"], "label": "enum Status", "numberOfBytes": "1" }
        }),
    ))
}

/// The packed-slot example in the EIP's own text: `uint8 a; uint8 b;
/// uint16 c;` with values 1, 2 and 0x0304 are stored as `0x000…03040201`.
#[test]
fn the_packed_slot_of_the_eip_decodes_to_its_three_variables() {
    let layout = packed();
    let located = layout.locate(U256::ZERO, None);
    let decoded = layout.decode(&located, word("0x03040201"), Some(U256::ZERO));

    let values: Vec<(String, &[u8])> = decoded
        .values
        .iter()
        .map(|value| (value.name(), value.new.as_ref()))
        .collect();
    assert_eq!(
        values,
        [
            ("a".into(), &[1u8][..]),
            ("b".into(), &[2]),
            ("c".into(), &[3, 4])
        ]
    );
    assert_eq!(decoded.explained, word("0x03040201"));
    assert_eq!(decoded.unexplained, U256::ZERO);
    assert_eq!(decoded.double_explained, U256::ZERO);
}

#[test]
fn only_the_variable_whose_bits_differ_is_marked_changed() {
    let layout = packed();
    let located = layout.locate(U256::ZERO, None);
    // `b` goes from 2 to 9 and nothing else moves.
    let decoded = layout.decode(&located, word("0x03040901"), Some(word("0x03040201")));

    let changed: Vec<(String, Option<bool>)> = decoded
        .values
        .iter()
        .map(|value| (value.name(), value.changed))
        .collect();
    assert_eq!(
        changed,
        [
            ("a".into(), Some(false)),
            ("b".into(), Some(true)),
            ("c".into(), Some(false))
        ]
    );
    assert_eq!(decoded.values[1].old.as_ref().unwrap().as_ref(), [2]);
    assert_eq!(decoded.explained, word("0x0b00"));
}

#[test]
fn with_no_old_value_nothing_is_called_changed_and_set_bits_must_be_explained() {
    let layout = packed();
    let located = layout.locate(U256::ZERO, None);
    // Bit 40 is above `c`, which ends at bit 31.
    let decoded = layout.decode(&located, word("0x010000000001"), None);

    assert!(
        decoded
            .values
            .iter()
            .all(|value| value.changed.is_none() && value.old.is_none())
    );
    assert_eq!(decoded.explained, word("0x01"));
    assert_eq!(decoded.unexplained, word("0x010000000000"));
}

#[test]
fn a_bool_that_is_neither_0_nor_1_is_invalid_and_keeps_its_stored_bytes() {
    let layout = packed();
    let located = layout.locate(U256::from(1), None);
    let owner = address!("9aae10b8d4a80185052827062d20d82e400dfc51");
    let stored = (U256::from_be_slice(owner.as_slice()) << 8) | U256::from(2);
    let decoded = layout.decode(&located, stored, Some(U256::ZERO));

    let paused = &decoded.values[0];
    assert_eq!(
        (paused.name().as_str(), paused.kind),
        ("paused", ValueKind::Bool)
    );
    assert!(!paused.valid);
    assert_eq!(paused.new.as_ref(), [2]);

    let stored_owner = &decoded.values[1];
    assert!(stored_owner.valid);
    assert_eq!(stored_owner.kind, ValueKind::Address);
    assert_eq!(stored_owner.new.as_ref(), owner.as_slice());
}

#[test]
fn signed_values_enums_and_fixed_bytes_are_read_from_their_own_bytes() {
    let layout = packed();
    let located = layout.locate(U256::from(2), None);
    // selector 0xdeadbeef, status 1, tick -2 as int24 (0xfffffe).
    let decoded = layout.decode(&located, word("0xdeadbeef01fffffe"), Some(U256::ZERO));

    let tick = &decoded.values[0];
    assert_eq!(
        (tick.kind, tick.bits, tick.new.as_ref()),
        (ValueKind::Int, 24, &hex!("fffffe")[..])
    );

    let status = &decoded.values[1];
    assert_eq!(status.kind, ValueKind::Uint);
    assert_eq!(status.enum_name.as_deref(), Some("Active"));

    let selector = &decoded.values[2];
    assert_eq!(
        (selector.kind, selector.new.as_ref()),
        (ValueKind::Bytes, &hex!("deadbeef")[..])
    );

    // 3 is past the last member, so it has no name and is still a number.
    let out_of_range = layout.decode(&located, word("0x03000000"), Some(U256::ZERO));
    assert_eq!(out_of_range.values[1].enum_name, None);
    assert!(out_of_range.values[1].valid);
}

/// Solidity's own storage rule: a string under 32 bytes sits in the high
/// bytes with `2 * length` in the lowest byte, a longer one stores
/// `2 * length + 1`.
#[test]
fn a_solidity_string_slot_holds_short_text_or_the_length_of_long_text() {
    let layout = packed();
    let located = layout.locate(U256::from(3), None);

    let short = word("0x68656c6c6f00000000000000000000000000000000000000000000000000000a");
    let decoded = layout.decode(&located, short, Some(U256::ZERO));
    assert_eq!(decoded.values[0].kind, ValueKind::String);
    assert_eq!(decoded.values[0].new.as_ref(), b"hello");
    assert!(decoded.values[0].valid);
    assert_eq!(decoded.unexplained, U256::ZERO);

    // 40 bytes of text: 2 * 40 + 1 = 81.
    let long = layout.decode(&located, U256::from(81), Some(short));
    assert_eq!(long.values[0].kind, ValueKind::Length);
    assert_eq!(U256::from_be_slice(&long.values[0].new), U256::from(40));
    // The old value was text and the new one is a length: not comparable.
    assert_eq!(long.values[0].old, None);

    let not_utf8 = word("0xff00000000000000000000000000000000000000000000000000000000000002");
    let decoded = layout.decode(&located, not_utf8, Some(U256::ZERO));
    assert!(!decoded.values[0].valid);
}

/// The long form starts at 32 bytes. A shorter length in it is something no
/// compiler writes.
#[test]
fn a_long_string_under_32_bytes_is_no_string() {
    let layout = packed();
    let located = layout.locate(U256::from(3), None);
    for (length, valid) in [(0u64, false), (1, false), (31, false), (32, true)] {
        let head = U256::from(2 * length + 1);
        let value = &layout.decode(&located, head, None).values[0];
        assert_eq!(value.valid, valid, "{length}");
        if !valid {
            assert_eq!(value.kind, ValueKind::String);
            assert_eq!(U256::from_be_slice(&value.new), head);
        }
    }
}

#[test]
fn string_data_behind_the_hash_is_raw_bytes() {
    let layout = packed();
    let path = layout
        .slot_of(&EntryPath::named("name"))
        .unwrap()
        .deref()
        .plus(U256::from(1));
    let located = layout.locate(path.eval(), Some(&path));

    assert_eq!(located.hits.len(), 1);
    assert_eq!(located.hits[0].kind, ValueKind::Bytes);
    let decoded = layout.decode(&located, U256::MAX, Some(U256::ZERO));
    assert_eq!(decoded.explained, U256::MAX);
}

/// The USDC example file of the EIP: a balance in the low 255 bits and the
/// blacklist flag in bit 255 of one mapping value.
#[test]
fn the_usdc_bitfield_splits_one_word_into_balance_and_flag() {
    let layout = Layout::parse(&example("example-usdc-v2-2.json")).unwrap();
    let holder = address!("9aae10b8d4a80185052827062d20d82e400dfc51");
    let name = EntryPath::named("balanceAndBlacklistStates")
        .word_key(U256::from_be_slice(holder.as_slice()));
    let path = layout.slot_of(&name).unwrap();
    // `cast index address 0x9aae…fc51 9`.
    assert_eq!(
        path.eval(),
        slot("0x7b818e6af3f4c05db3cda2344d4848f179a659f3fc0e25742c7de0e100d16331")
    );

    let located = layout.locate(path.eval(), Some(&path));
    let old = U256::from(1_000_000u64);
    let new = (U256::from(1) << 255) | U256::from(250_000u64);
    let decoded = layout.decode(&located, new, Some(old));

    let balance = &decoded.values[0];
    assert_eq!(balance.name(), "balanceAndBlacklistStates.balance");
    assert_eq!((balance.lo, balance.bits), (0, 255));
    assert_eq!(U256::from_be_slice(&balance.new), U256::from(250_000u64));
    assert_eq!(U256::from_be_slice(balance.old.as_ref().unwrap()), old);
    assert_eq!(balance.changed, Some(true));

    let flag = &decoded.values[1];
    assert_eq!(flag.name(), "balanceAndBlacklistStates.blacklisted");
    assert_eq!((flag.lo, flag.bits, flag.kind), (255, 1, ValueKind::Bool));
    assert_eq!(flag.new.as_ref(), [1]);
    assert_eq!(flag.changed, Some(true));

    assert_eq!(decoded.explained, old ^ new);
    assert_eq!(decoded.unexplained, U256::ZERO);
    assert_eq!(located.hits[0].keys, [ValueKind::Address]);
}

/// The EIP: a Vyper value explains all 32 bytes of its slot, `bytesN` sits in
/// the most significant bytes, and an `int` is sign-extended to the slot.
#[test]
fn a_vyper_value_explains_its_whole_slot() {
    let layout = parse(&file(
        "Vyper",
        "0.3.10",
        json!([
            { "label": "flag", "slot": "0", "type": "t_bool" },
            { "label": "tick", "slot": "1", "type": "t_int24" },
            { "label": "selector", "slot": "2", "type": "t_bytes4" }
        ]),
        json!({ "t_string": { "encoding": "bytes", "decodeAs": "string", "label": "String[64]", "numberOfBytes": "96" } }),
    ));

    // A high bit set beside a bool is covered, and makes the bool invalid.
    let flag = layout.locate(U256::ZERO, None);
    let decoded = layout.decode(&flag, U256::from(1) << 200, Some(U256::ZERO));
    assert_eq!(decoded.unexplained, U256::ZERO);
    assert!(!decoded.values[0].valid);
    assert!(layout.decode(&flag, U256::from(1), Some(U256::ZERO)).values[0].valid);

    // -2 sign-extended to the slot is valid, 0xfffffe alone is not.
    let tick = layout.locate(U256::from(1), None);
    let extended = layout.decode(&tick, U256::MAX - U256::from(1), Some(U256::ZERO));
    assert!(extended.values[0].valid);
    assert_eq!(extended.values[0].new.as_ref(), hex!("fffffe"));
    assert!(
        !layout
            .decode(&tick, word("0xfffffe"), Some(U256::ZERO))
            .values[0]
            .valid
    );

    let selector = layout.locate(U256::from(2), None);
    let stored = word("0xdeadbeef00000000000000000000000000000000000000000000000000000000");
    let decoded = layout.decode(&selector, stored, Some(U256::ZERO));
    assert_eq!(decoded.values[0].new.as_ref(), hex!("deadbeef"));
    assert_eq!(decoded.values[0].lo, 224);
}

#[test]
fn a_slot_the_layout_does_not_describe_explains_nothing() {
    let layout = packed();
    let located = layout.locate(U256::from(900), None);
    let decoded = layout.decode(&located, U256::from(7), Some(U256::ZERO));

    assert!(decoded.values.is_empty());
    assert_eq!(decoded.explained, U256::ZERO);
    assert_eq!(decoded.unexplained, U256::from(7));
}

/// Worked by hand from Solidity's rules: `config` is a struct over slots 1
/// to 3 with a mapping in its middle, `list` keeps its length at slot 4, and
/// the 40 reserved slots after it are no value anybody set.
#[test]
fn the_fixed_slots_of_a_layout_are_its_values_and_not_its_gaps() {
    let layout = parse(&solidity(
        json!([
            { "label": "a", "slot": "0", "type": "t_uint8" },
            { "label": "b", "slot": "0", "offset": 1, "type": "t_uint8" },
            { "label": "config", "slot": "1", "type": "t_struct(Config)" },
            { "label": "list", "slot": "4", "type": "t_array(t_uint256)dyn_storage" },
            { "label": "__gap", "slot": "5", "type": "t_array(t_uint256)40_storage" },
            { "label": "last", "slot": "45", "type": "t_address" }
        ]),
        json!({
            "t_mapping(t_address,t_uint256)": { "encoding": "mapping", "key": "t_address", "value": "t_uint256", "label": "mapping(address => uint256)", "numberOfBytes": "32" },
            "t_array(t_uint256)dyn_storage": { "encoding": "dynamic_array", "value": "t_uint256", "label": "uint256[]", "numberOfBytes": "32" },
            "t_array(t_uint256)40_storage": { "encoding": "inplace_array", "value": "t_uint256", "length": 40, "label": "uint256[40]", "numberOfBytes": "1280" },
            "t_struct(Config)": { "encoding": "inplace_struct", "label": "struct Config", "numberOfBytes": "96", "members": [
                { "label": "limit", "slot": "0", "offset": 0, "type": "t_uint256" },
                { "label": "used", "slot": "1", "offset": 0, "type": "t_mapping(t_address,t_uint256)" },
                { "label": "open", "slot": "2", "offset": 0, "type": "t_bool" }
            ] }
        }),
    ));
    let slots: Vec<u64> = layout.scalar_slots().iter().map(|slot| slot.to()).collect();
    assert_eq!(slots, [0, 1, 3, 4, 45]);

    let at = |slot: u64| layout.label_at(U256::from(slot));
    assert_eq!(at(0), Some("a"));
    // The whole struct is its entry's, the mapping's own slot too.
    assert_eq!([at(1), at(2), at(3)], [Some("config"); 3]);
    assert_eq!(at(4), Some("list"));
    assert_eq!([at(5), at(44)], [Some("__gap"); 2]);
    assert_eq!(at(45), Some("last"));
    assert_eq!(at(46), None);
}
