//! The slot formulas of the three families, forward and inverse, against
//! slots computed with `cast`.

mod common;

use alloy_primitives::{U256, address, hex};
use common::{file, parse, slot, solidity};
use ethm_eip8317::{
    BytesKeyEnc, EntryPath, HashOrder, HashStep, KeyEnc, Layout, PathError, ROOT_LIMIT, SearchPlan,
    Step, ValueKind,
};
use serde_json::json;

const OWNER: alloy_primitives::Address = address!("9aae10b8d4a80185052827062d20d82e400dfc51");
const SPENDER: alloy_primitives::Address = address!("55fe002aeff02f77364de339a1292923a15844b8");

fn word(address: alloy_primitives::Address) -> U256 {
    U256::from_be_slice(address.as_slice())
}

fn mapping(key: &str, value: &str) -> serde_json::Value {
    json!({ "encoding": "mapping", "key": key, "value": value, "label": "mapping", "numberOfBytes": "32" })
}

/// Finds a name's slot, and checks that the slot leads back to the name.
fn round_trip(layout: &Layout, name: EntryPath) -> U256 {
    let path = layout.slot_of(&name).unwrap();
    let slot = path.eval();
    let located = layout.locate(slot, Some(&path));
    let hit = located
        .hits
        .iter()
        .find(|hit| hit.label == name.labels && hit.indices == name.indices)
        .unwrap_or_else(|| panic!("{} is not at its own slot: {located:?}", name.name()));
    assert_eq!(hit.keys.len(), name.keys.len());
    slot
}

fn layout() -> Layout {
    parse(&solidity(
        serde_json::from_str(SOLIDITY_STORAGE).unwrap(),
        serde_json::from_str(SOLIDITY_TYPES).unwrap(),
    ))
}

const SOLIDITY_STORAGE: &str = r#"[
    { "label": "a", "slot": "0", "type": "t_uint8" },
    { "label": "b", "slot": "0", "offset": 1, "type": "t_uint8" },
    { "label": "c", "slot": "0", "offset": 2, "type": "t_uint16" },
    { "label": "name", "slot": "2", "type": "t_string" },
    { "label": "byName", "slot": "3", "type": "t_mapping(t_string,t_uint256)" },
    { "label": "minus", "slot": "4", "type": "t_mapping(t_int24,t_struct(Pair))" },
    { "label": "list", "slot": "5", "type": "t_array(t_uint128)dyn" },
    { "label": "bySelector", "slot": "6", "type": "t_mapping(t_bytes4,t_uint256)" },
    { "label": "pairs", "slot": "7", "type": "t_array(t_struct(Pair))dyn" },
    { "label": "balances", "slot": "9", "type": "t_mapping(t_address,t_uint256)" },
    { "label": "allowed", "slot": "10", "type": "t_mapping(t_address,t_mapping(t_address,t_uint256))" },
    { "label": "fixed", "slot": "12", "type": "t_array(t_uint128)5" },
    { "label": "wide", "slot": "20", "type": "t_array(t_struct(Pair))2" }
]"#;

const SOLIDITY_TYPES: &str = r#"{
    "t_struct(Pair)": { "encoding": "inplace_struct", "label": "struct Pair", "numberOfBytes": "64", "members": [
        { "label": "left", "slot": "0", "type": "t_uint256" },
        { "label": "right", "slot": "1", "type": "t_address" },
        { "label": "flag", "slot": "1", "offset": 20, "type": "t_bool" }
    ] },
    "t_array(t_uint128)5": { "encoding": "inplace_array", "value": "t_uint128", "length": 5, "label": "uint128[5]", "numberOfBytes": "96" },
    "t_array(t_struct(Pair))2": { "encoding": "inplace_array", "value": "t_struct(Pair)", "length": 2, "label": "Pair[2]", "numberOfBytes": "128" },
    "t_array(t_uint128)dyn": { "encoding": "dynamic_array", "value": "t_uint128", "label": "uint128[]", "numberOfBytes": "32" },
    "t_array(t_struct(Pair))dyn": { "encoding": "dynamic_array", "value": "t_struct(Pair)", "label": "Pair[]", "numberOfBytes": "32" },
    "t_mapping(t_address,t_uint256)": { "encoding": "mapping", "key": "t_address", "value": "t_uint256", "label": "m", "numberOfBytes": "32" },
    "t_mapping(t_address,t_mapping(t_address,t_uint256))": { "encoding": "mapping", "key": "t_address", "value": "t_mapping(t_address,t_uint256)", "label": "m", "numberOfBytes": "32" },
    "t_mapping(t_string,t_uint256)": { "encoding": "mapping", "key": "t_string", "value": "t_uint256", "label": "m", "numberOfBytes": "32" },
    "t_mapping(t_int24,t_struct(Pair))": { "encoding": "mapping", "key": "t_int24", "value": "t_struct(Pair)", "label": "m", "numberOfBytes": "32" },
    "t_mapping(t_bytes4,t_uint256)": { "encoding": "mapping", "key": "t_bytes4", "value": "t_uint256", "label": "m", "numberOfBytes": "32" }
}"#;

#[test]
fn solidity_packs_small_variables_at_byte_offsets() {
    let layout = layout();
    let located = layout.locate(U256::ZERO, None);

    let seen: Vec<(String, u16, u16)> = located
        .hits
        .iter()
        .map(|hit| (hit.name(), hit.lo, hit.bits))
        .collect();
    assert_eq!(
        seen,
        [("a".into(), 0, 8), ("b".into(), 8, 8), ("c".into(), 16, 16)]
    );
    assert_eq!(located.path, Some(ethm_eip8317::SlotPath::slot(U256::ZERO)));
}

/// `cast index address <key> 9`, then the same with the result as the slot.
#[test]
fn a_solidity_mapping_hashes_the_padded_key_before_the_slot() {
    let layout = layout();

    let balance = round_trip(&layout, EntryPath::named("balances").word_key(word(OWNER)));
    assert_eq!(
        balance,
        slot("0x7b818e6af3f4c05db3cda2344d4848f179a659f3fc0e25742c7de0e100d16331")
    );

    let allowance = round_trip(
        &layout,
        EntryPath::named("allowed")
            .word_key(word(OWNER))
            .word_key(word(SPENDER)),
    );
    assert_eq!(
        allowance,
        slot("0x40e1c980f98fed345c77b7b48262235cb7cc8e3bcb58d178b2142bbff9fa9e4d")
    );
}

/// `cast keccak 0x68656c6c6f ‖ pad(3)`: a string key is hashed unpadded.
#[test]
fn a_solidity_string_key_is_hashed_unpadded() {
    let layout = layout();
    let name = EntryPath::named("byName").key(b"hello".to_vec());

    assert_eq!(
        round_trip(&layout, name.clone()),
        slot("0x963a4c0d01b136d7a32fcf2a069eced58a33a0b6ef6c92ca6b7eb61e2282c309")
    );
    assert!(matches!(
        layout.slot_of(&name).unwrap().steps(),
        [Step::Key {
            enc: KeyEnc::Raw,
            order: HashOrder::KeySlot,
            ..
        }]
    ));
}

/// `cast keccak` of the sign-extended key and of the right-padded key.
#[test]
fn signed_keys_are_sign_extended_and_fixed_bytes_keys_right_padded() {
    let layout = layout();

    let minus_one = EntryPath::named("minus.left").word_key(U256::MAX);
    assert_eq!(
        round_trip(&layout, minus_one),
        slot("0xd8c80a9840ed58f33f2186a8fbc29ecd8c3610d196f1da047301bd51988eb95c")
    );

    let mut selector = [0u8; 32];
    selector[..4].copy_from_slice(&hex!("deadbeef"));
    assert_eq!(
        round_trip(
            &layout,
            EntryPath::named("bySelector").key(selector.to_vec())
        ),
        slot("0x75c22648ceeb118bf26b7cad7368c3970eef51d2338b1f4fd1b2994b3cdc57cb")
    );
}

#[test]
fn a_key_that_is_not_a_value_of_the_key_type_has_no_slot() {
    let layout = layout();
    // 2^160 is not an address, and 2^23 is not an int24.
    let wide = U256::from(1) << 160;
    assert_eq!(
        layout.slot_of(&EntryPath::named("balances").word_key(wide)),
        Err(PathError::Key(0))
    );
    assert_eq!(
        layout.slot_of(&EntryPath::named("minus.left").word_key(U256::from(1 << 23))),
        Err(PathError::Key(0))
    );
}

/// `cast keccak pad(5)` and `pad(7)`: array data starts at the hash of the
/// array's slot.
#[test]
fn a_solidity_dynamic_array_packs_elements_behind_the_hash_of_its_slot() {
    let layout = layout();
    let data = slot("0x036b6384b5eca791c62761152d0c79bb0604c104a5fb6f4eb0703f3154bb3db0");

    // Two uint128 per slot: index 5 is the second half of the third slot.
    let fifth = round_trip(&layout, EntryPath::named("list").index(5));
    assert_eq!(fifth, data + U256::from(2));
    let path = layout.slot_of(&EntryPath::named("list").index(5)).unwrap();
    let hits = layout.locate(fifth, Some(&path)).hits;
    assert_eq!(
        hits.iter()
            .map(|hit| (hit.indices[0].to::<u64>(), hit.lo))
            .collect::<Vec<_>>(),
        [(4, 0), (5, 128)]
    );

    // The slot itself holds the length.
    let length = layout.locate(U256::from(5), None);
    assert_eq!(length.hits[0].kind, ValueKind::Length);

    // A two-slot struct per element: element 3, member in its second slot.
    let pairs = slot("0xa66cc928b5edb82af9bd49922954155ab7b0942694bea4ce44661d9a8736c688");
    assert_eq!(
        round_trip(&layout, EntryPath::named("pairs.flag").index(3)),
        pairs + U256::from(7)
    );
}

#[test]
fn a_solidity_fixed_array_packs_elements_and_a_struct_member_adds_its_slot() {
    let layout = layout();

    assert_eq!(
        round_trip(&layout, EntryPath::named("fixed").index(0)),
        U256::from(12)
    );
    assert_eq!(
        round_trip(&layout, EntryPath::named("fixed").index(3)),
        U256::from(13)
    );
    assert_eq!(
        round_trip(&layout, EntryPath::named("fixed").index(4)),
        U256::from(14)
    );
    assert_eq!(
        layout.slot_of(&EntryPath::named("fixed").index(5)),
        Err(PathError::Index {
            index: U256::from(5),
            length: 5
        })
    );

    assert_eq!(
        round_trip(&layout, EntryPath::named("wide.right").index(1)),
        U256::from(23)
    );
    // Slot 14 holds the fifth element only: its upper half is padding.
    assert_eq!(layout.locate(U256::from(14), None).hits.len(), 1);
}

#[test]
fn a_slot_the_layout_says_nothing_about_has_no_hits() {
    let layout = layout();

    assert!(layout.locate(U256::from(1), None).hits.is_empty());
    assert_eq!(layout.locate(U256::from(1), None).path, None);
    // A mapping's own slot is never written, so nothing explains a write to it.
    assert!(layout.locate(U256::from(9), None).hits.is_empty());
}

#[test]
fn a_path_the_layout_does_not_agree_with_finds_nothing() {
    let layout = layout();
    let path = layout
        .slot_of(&EntryPath::named("balances").word_key(word(OWNER)))
        .unwrap();

    // The right path for another slot.
    assert!(layout.locate(U256::from(77), Some(&path)).hits.is_empty());
    // A Vyper-order key under a Solidity mapping.
    let vyper =
        ethm_eip8317::SlotPath::slot(U256::from(9)).word_key(word(OWNER), HashOrder::SlotKey);
    assert!(layout.locate(vyper.eval(), Some(&vyper)).hits.is_empty());
}

fn vyper(version: &str) -> Layout {
    parse(&file(
        "Vyper",
        version,
        json!([
            { "label": "owner", "slot": "0", "type": "t_address" },
            { "label": "pair", "slot": "1", "type": "t_struct(Pair)" },
            { "label": "balances", "slot": "3", "type": "t_mapping(t_address,t_uint256)" },
            { "label": "byName", "slot": "4", "type": "t_mapping(t_string,t_uint256)" },
            { "label": "fixed", "slot": "5", "type": "t_array(t_uint8)3" }
        ]),
        json!({
            "t_string": { "encoding": "bytes", "decodeAs": "string", "label": "String[64]", "numberOfBytes": if version == "0.2.12" { "32" } else { "96" } },
            "t_struct(Pair)": { "encoding": "inplace_struct", "label": "struct Pair", "numberOfBytes": if version == "0.2.12" { "32" } else { "64" }, "members": [
                { "label": "left", "slot": "0", "type": "t_uint256" },
                { "label": "right", "slot": "1", "type": "t_address" }
            ] },
            "t_array(t_uint8)3": { "encoding": "inplace_array", "value": "t_uint8", "length": 3, "label": "uint8[3]", "numberOfBytes": if version == "0.2.12" { "32" } else { "96" } },
            "t_mapping(t_address,t_uint256)": mapping("t_address", "t_uint256"),
            "t_mapping(t_string,t_uint256)": mapping("t_string", "t_uint256")
        }),
    ))
}

/// `cast keccak pad(3) ‖ pad(key)` and `cast keccak pad(3) ‖ keccak("hello")`.
#[test]
fn a_vyper_mapping_hashes_the_slot_before_the_key_and_hashes_string_keys() {
    let layout = vyper("0.3.10");

    assert_eq!(
        round_trip(&layout, EntryPath::named("balances").word_key(word(OWNER))),
        slot("0x520e6d117aab6c22c17b666363e46bc40c6a0609aa5e1b32cd76315f52859a80")
    );
    let by_name = layout.clone();
    let mut moved = by_name
        .slot_of(&EntryPath::named("byName").key(b"hello".to_vec()))
        .unwrap();
    assert!(matches!(
        moved.steps(),
        [Step::Key {
            enc: KeyEnc::Hashed,
            order: HashOrder::SlotKey,
            ..
        }]
    ));
    // The vector above is for slot 3, and `byName` sits at 4: rebuild at 3.
    moved = ethm_eip8317::SlotPath::slot(U256::from(3)).bytes_key(
        b"hello",
        BytesKeyEnc::Hashed,
        HashOrder::SlotKey,
    );
    assert_eq!(
        moved.eval(),
        slot("0xddb6b6e991da4fe78f9e653546c9b0eb34501d823bc78d33ed9e6429604429ca")
    );
}

#[test]
fn vyper_never_packs_so_every_element_and_member_has_its_own_slot() {
    let layout = vyper("0.3.10");

    assert_eq!(
        round_trip(&layout, EntryPath::named("pair.right")),
        U256::from(2)
    );
    assert_eq!(
        round_trip(&layout, EntryPath::named("fixed").index(2)),
        U256::from(7)
    );
    let hit = &layout.locate(U256::from(7), None).hits[0];
    assert_eq!((hit.lo, hit.bits), (0, 8));
}

/// `cast keccak pad(1)` is where a struct declared at slot 1 keeps its
/// members before Vyper 0.2.13.
#[test]
fn before_vyper_0_2_13_structs_and_arrays_sit_behind_the_hash_of_their_slot() {
    let layout = vyper("0.2.12");
    let behind_one = slot("0xb10e2d527612073b26eecdfd717e6a320cf44b4afac2b0732d9fcbe2b7fa0cf6");
    let behind_five = slot("0x036b6384b5eca791c62761152d0c79bb0604c104a5fb6f4eb0703f3154bb3db0");

    assert_eq!(
        round_trip(&layout, EntryPath::named("pair.left")),
        behind_one
    );
    assert_eq!(
        round_trip(&layout, EntryPath::named("pair.right")),
        behind_one + U256::from(1)
    );
    assert_eq!(
        round_trip(&layout, EntryPath::named("fixed").index(2)),
        behind_five + U256::from(2)
    );
    // The declared slot itself holds nothing a value explains.
    assert!(layout.locate(U256::from(1), None).hits.is_empty());
}

#[test]
fn a_name_with_parts_left_over_or_missing_is_refused() {
    let layout = layout();

    assert_eq!(
        layout.slot_of(&EntryPath::named("nothing")),
        Err(PathError::UnknownLabel("nothing".into()))
    );
    assert_eq!(
        layout.slot_of(&EntryPath::named("a.b")),
        Err(PathError::LeftOver("labels"))
    );
    assert_eq!(
        layout.slot_of(&EntryPath::named("a").word_key(U256::ZERO)),
        Err(PathError::Keys { given: 1, used: 0 })
    );
    assert_eq!(
        layout.slot_of(&EntryPath::named("a").index(0)),
        Err(PathError::LeftOver("indices"))
    );
}

/// The slots of a plan's roots whose next step is `wanted`, lowest first.
fn root_slots(plan: &SearchPlan, wanted: impl Fn(&HashStep) -> bool) -> Vec<u64> {
    let mut slots: Vec<u64> = plan
        .roots
        .iter()
        .filter(|(_, node)| wanted(&plan.nodes[*node].step))
        .map(|(path, _)| path.eval().to::<u64>())
        .collect();
    slots.sort();
    slots
}

#[test]
fn a_plan_starts_from_every_hashed_place_that_needs_no_key_to_reach() {
    let layout = layout();
    let plan = layout.search_plan();

    assert_eq!(
        root_slots(plan, |step| matches!(step, HashStep::Key(_))),
        [3, 4, 6, 9, 10]
    );
    // The string at slot 2 and the arrays at 5 and 7: a long string keeps its
    // text behind the hash of its slot, as an array keeps its elements.
    assert_eq!(root_slots(plan, |step| *step == HashStep::Deref), [2, 5, 7]);

    let step_at = |slot: u64| {
        let root = plan
            .roots
            .iter()
            .find(|(path, _)| path.eval() == U256::from(slot));
        &plan.nodes[root.unwrap().1]
    };
    let HashStep::Key(ticks) = step_at(4).step else {
        panic!("slot 4 is a mapping");
    };
    assert_eq!(
        (ticks.kind, ticks.bytes, ticks.order),
        (ValueKind::Int, 3, HashOrder::KeySlot)
    );
    // `allowed` maps to a mapping at the hash itself, and `minus` to a struct
    // with nothing hashed in it.
    let [(at, inner)] = step_at(10).inner[..] else {
        panic!("slot 10 is a nested mapping");
    };
    assert_eq!(at, U256::ZERO);
    assert!(matches!(plan.nodes[inner].step, HashStep::Key(_)));
    assert!(step_at(4).inner.is_empty());
}

/// A struct that maps to itself is one node that leads back to itself, at the
/// distance of the member that maps.
#[test]
fn a_type_that_maps_to_itself_is_a_plan_with_a_loop() {
    let layout = parse(&solidity(
        json!([{ "label": "root", "slot": "3", "type": "t_node" }]),
        json!({
            "t_node": { "encoding": "inplace_struct", "label": "struct Node", "numberOfBytes": "64", "members": [
                { "label": "value", "slot": "0", "type": "t_uint256" },
                { "label": "next", "slot": "1", "type": "t_next" }
            ] },
            "t_next": mapping("t_address", "t_node"),
        }),
    ));
    let plan = layout.search_plan();

    let [(root, node)] = &plan.roots[..] else {
        panic!("one mapping, found {plan:?}");
    };
    assert_eq!(root.eval(), U256::from(4));
    assert_eq!(plan.nodes[*node].inner[..], [(U256::from(1), *node)]);
}

/// Eight arrays of sixteen, one inside the other, around one mapping: four
/// billion mappings if every element were walked. The walk has one budget
/// for the whole file, so it ends, and it ends with no more roots than the
/// limit.
#[test]
fn nested_arrays_around_a_mapping_stay_inside_the_root_budget() {
    let mut types = json!({
        "t_mapping": { "encoding": "mapping", "key": "t_address", "value": "t_uint256", "label": "mapping", "numberOfBytes": "32" },
    });
    let mut inner = String::from("t_mapping");
    let mut bytes: u64 = 32;
    for depth in 1..=8 {
        bytes *= 16;
        let name = format!("t_nest{depth}");
        types[&name] = json!({
            "encoding": "inplace_array", "value": inner, "length": 16,
            "label": name, "numberOfBytes": bytes.to_string(),
        });
        inner = name;
    }
    let layout = parse(&solidity(
        json!([
            { "label": "nested", "slot": "0", "type": inner },
            { "label": "again", "slot": "4294967296", "type": inner },
        ]),
        types,
    ));

    let roots = &layout.search_plan().roots;
    assert_eq!(roots.len(), ROOT_LIMIT);
    // File order: the walk spends its budget on the first entry, and the
    // first root is its first element.
    assert_eq!(roots[0].0.eval(), U256::ZERO);
}
