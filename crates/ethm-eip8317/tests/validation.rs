//! Every rule of EIP-8317 that makes a file invalid, each broken once.
//!
//! Each case changes one thing in a valid file and names the rule it breaks.

mod common;

use common::{file, solidity};
use ethm_eip8317::{Layout, LayoutError};
use serde_json::{Value, json};

/// A valid file that uses every encoding.
fn base() -> Value {
    solidity(
        json!([
            { "label": "a", "slot": "0", "type": "t_uint8" },
            { "label": "b", "slot": "0", "offset": 1, "type": "t_uint8" },
            { "label": "state", "slot": "1", "type": "t_bitfield(State)" },
            { "label": "pair", "slot": "2", "type": "t_struct(Pair)" },
            { "label": "fixed", "slot": "4", "type": "t_array(t_uint8)33" },
            { "label": "list", "slot": "6", "type": "t_array(t_uint256)dyn" },
            { "label": "balances", "slot": "7", "type": "t_mapping(t_address,t_uint256)" },
            { "label": "name", "slot": "8", "type": "t_string" },
            { "label": "status", "slot": "9", "type": "t_enum(Status)" },
            { "label": "implementation", "type": "t_address",
              "baseSlotDerivation": { "scheme": "erc1967", "role": "implementation" } },
            { "label": "main", "type": "t_struct(Pair)",
              "baseSlotDerivation": { "scheme": "erc7201", "namespaceId": "example.main" } },
            { "label": "legacy", "type": "t_address",
              "baseSlotDerivation": { "scheme": "keccak256", "namespaceId": "org.example.legacy" } },
            { "label": "odd", "slot": "1000", "type": "t_uint256",
              "baseSlotDerivation": { "scheme": "custom" },
              "display": { "label": "Odd", "format": "raw",
                "template": [{ "condition": { ">": [{ "var": "newValue" }, { "var": "oldValue" }] }, "value": "up" }, { "value": "down" }] } }
        ]),
        json!({
            "t_bitfield(State)": { "encoding": "bitfield", "label": "uint256", "numberOfBytes": "32", "bitranges": [
                { "label": "balance", "bits": [254, 0], "type": "t_uint256" },
                { "label": "frozen", "bit": 255, "type": "t_bool" }
            ] },
            "t_struct(Pair)": { "encoding": "inplace_struct", "label": "struct Pair", "numberOfBytes": "64", "members": [
                { "label": "left", "slot": "0", "type": "t_uint256" },
                { "label": "right", "slot": "1", "type": "t_address" },
                { "label": "flag", "slot": "1", "offset": 20, "type": "t_bool" }
            ] },
            "t_array(t_uint8)33": { "encoding": "inplace_array", "value": "t_uint8", "length": 33, "label": "uint8[33]", "numberOfBytes": "64" },
            "t_array(t_uint256)dyn": { "encoding": "dynamic_array", "value": "t_uint256", "label": "uint256[]", "numberOfBytes": "32" },
            "t_mapping(t_address,t_uint256)": { "encoding": "mapping", "key": "t_address", "value": "t_uint256", "label": "mapping", "numberOfBytes": "32" },
            "t_enum(Status)": { "encoding": "inplace", "decodeAs": "uint", "enumValues": ["Off", "On"], "label": "enum Status", "numberOfBytes": "1" }
        }),
    )
}

fn parse(value: &Value) -> Result<Layout, LayoutError> {
    Layout::parse(&serde_json::to_vec(value).unwrap())
}

fn entry<'a>(file: &'a mut Value, label: &str) -> &'a mut Value {
    file["storage"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| entry["label"] == label)
        .unwrap()
}

fn remove(value: &mut Value, key: &str) {
    value.as_object_mut().unwrap().remove(key);
}

type Case = (&'static str, fn(&mut Value), &'static str);

fn rejected(cases: &[Case]) {
    for (rule, change, expected) in cases {
        let mut file = base();
        change(&mut file);
        match parse(&file) {
            Ok(_) => panic!("accepted a file that breaks: {rule}"),
            Err(error) => assert!(
                error.to_string().contains(expected),
                "{rule}\n  wanted an error with: {expected}\n  got: {error}"
            ),
        }
    }
}

#[test]
fn the_base_file_is_valid() {
    parse(&base()).unwrap();
}

#[test]
fn members_the_schema_does_not_define_are_refused_everywhere() {
    rejected(&[
        (
            "no extra member at the top",
            |f| f["grade"] = json!("build"),
            "unknown field `grade`",
        ),
        (
            "no extra member in compiler",
            |f| f["compiler"]["name"] = json!("solc"),
            "unknown field `name`",
        ),
        (
            "no extra member in context",
            |f| f["context"]["chainId"] = json!(1),
            "unknown field `chainId`",
        ),
        (
            "no extra member in an entry",
            |f| f["storage"][0]["astId"] = json!(3),
            "unknown field `astId`",
        ),
        (
            "no extra member in a type",
            |f| f["types"]["t_uint8"]["base"] = json!("x"),
            "unknown field `base`",
        ),
        (
            "no extra member in a derivation",
            |f| entry(f, "main")["baseSlotDerivation"]["formula"] = json!("x"),
            "unknown field `formula`",
        ),
        (
            "no extra member in a display",
            |f| entry(f, "odd")["display"]["color"] = json!("red"),
            "unknown field `color`",
        ),
        (
            "no extra member in a bit range",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][0]["mask"] = json!("0x1"),
            "unknown field `mask`",
        ),
        (
            "no extra member in a struct member",
            |f| f["types"]["t_struct(Pair)"]["members"][0]["astId"] = json!(1),
            "unknown field `astId`",
        ),
    ]);
}

#[test]
fn required_members_must_be_present() {
    rejected(&[
        (
            "compiler is required",
            |f| remove(f, "compiler"),
            "missing field `compiler`",
        ),
        (
            "context is required",
            |f| remove(f, "context"),
            "missing field `context`",
        ),
        (
            "storage is required",
            |f| remove(f, "storage"),
            "missing field `storage`",
        ),
        (
            "types is required",
            |f| remove(f, "types"),
            "missing field `types`",
        ),
        (
            "an entry needs a label",
            |f| remove(&mut f["storage"][0], "label"),
            "missing field `label`",
        ),
        (
            "an entry needs a type",
            |f| remove(&mut f["storage"][0], "type"),
            "missing field `type`",
        ),
        (
            "a type needs an encoding",
            |f| remove(&mut f["types"]["t_uint8"], "encoding"),
            "missing field `encoding`",
        ),
        (
            "a type needs numberOfBytes",
            |f| remove(&mut f["types"]["t_uint8"], "numberOfBytes"),
            "missing field `numberOfBytes`",
        ),
        (
            "a type needs a label",
            |f| remove(&mut f["types"]["t_uint8"], "label"),
            "missing field `label`",
        ),
        (
            "the file is an object",
            |f| *f = json!([]),
            "not an EIP-8317 file",
        ),
    ]);
}

#[test]
fn the_compiler_selects_the_formulas_so_it_must_be_known() {
    rejected(&[
        (
            "language is one of three",
            |f| f["compiler"]["language"] = json!("Yul"),
            "`language` must be Solidity, Vyper or manual",
        ),
        (
            "a compiled file names its version",
            |f| remove(&mut f["compiler"], "version"),
            "`version` is required",
        ),
    ]);

    let vyper = |version: &str| {
        parse(&file(
            "Vyper",
            version,
            json!([{ "label": "a", "slot": "0", "type": "t_uint256" }]),
            json!({ "t_string": { "encoding": "bytes", "decodeAs": "string", "label": "String[64]", "numberOfBytes": "96" } }),
        ))
    };
    vyper("0.3.10").unwrap();
    vyper("0.4.0+commit.e9db8d9f").unwrap();
    let error = vyper("latest").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("must start with major.minor.patch"),
        "{error}"
    );
}

#[test]
fn a_manual_file_has_no_formulas_for_derived_slots() {
    let manual = |ty: Value| {
        parse(&file(
            "manual",
            "",
            json!([{ "label": "a", "slot": "0", "type": "t_x" }]),
            json!({ "t_x": ty }),
        ))
    };
    manual(
        json!({ "encoding": "inplace", "decodeAs": "uint", "label": "x", "numberOfBytes": "4" }),
    )
    .unwrap();
    manual(
        json!({ "encoding": "bitfield", "label": "x", "numberOfBytes": "32",
        "bitranges": [{ "label": "low", "bits": [7, 0], "type": "t_uint8" }] }),
    )
    .unwrap();
    manual(
        json!({ "encoding": "inplace_struct", "label": "x", "numberOfBytes": "32",
        "members": [{ "label": "m", "slot": "0", "type": "t_uint8" }] }),
    )
    .unwrap();

    for derived in [
        json!({ "encoding": "inplace_array", "value": "t_uint8", "length": 2, "label": "x", "numberOfBytes": "32" }),
        json!({ "encoding": "mapping", "key": "t_address", "value": "t_uint8", "label": "x", "numberOfBytes": "32" }),
        json!({ "encoding": "dynamic_array", "value": "t_uint8", "label": "x", "numberOfBytes": "32" }),
        json!({ "encoding": "bytes", "decodeAs": "bytes", "label": "x", "numberOfBytes": "32" }),
    ] {
        let error = manual(derived.clone()).unwrap_err();
        assert!(
            error.to_string().contains("defines no slot formulas"),
            "{derived}: {error}"
        );
    }
}

#[test]
fn a_context_must_say_where_the_file_applies() {
    rejected(&[
        (
            "at least one of the three members",
            |f| f["context"] = json!({}),
            "context",
        ),
        (
            "codeHashes is not empty",
            |f| f["context"]["codeHashes"] = json!([]),
            "`codeHashes` must not be empty",
        ),
        (
            "a code hash is 32 bytes",
            |f| f["context"]["codeHashes"] = json!(["0x1234"]),
            "a code hash must be 0x and 64 hex digits",
        ),
        (
            "an address is 20 bytes",
            |f| f["context"] = json!({ "deployments": [{ "chainId": 1, "address": "0x12" }] }),
            "must be 0x and 40 hex digits",
        ),
        (
            "a chain id is positive",
            |f| f["context"] = json!({ "deployments": [{ "chainId": 0, "address": "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48" }] }),
            "`chainId` in `deployments` must be at least 1",
        ),
        (
            "deployments is not empty",
            |f| f["context"] = json!({ "deployments": [] }),
            "`deployments` must not be empty",
        ),
        (
            "a factory lists where it is deployed",
            |f| f["context"] = json!({ "factory": { "deployEvent": "PairCreated(address,address,address,uint256)", "deployments": [] } }),
            "must not be empty",
        ),
        (
            "a factory names the event a deployment emits",
            |f| f["context"] = json!({ "factory": { "deployEvent": "", "deployments": [{ "chainId": 1, "address": "0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48" }] } }),
            "`factory.deployEvent` must name the event",
        ),
    ]);
}

#[test]
fn slots_and_base_slot_derivations_follow_their_scheme() {
    rejected(&[
        (
            "slot is required without a scheme",
            |f| remove(&mut f["storage"][0], "slot"),
            "`slot` is required",
        ),
        (
            "slot is a decimal string",
            |f| f["storage"][0]["slot"] = json!("0x0"),
            "`slot` must be a decimal string",
        ),
        (
            "slot is a string",
            |f| f["storage"][0]["slot"] = json!(0),
            "invalid type",
        ),
        (
            "slot fits in 256 bits",
            |f| {
                f["storage"][0]["slot"] = json!(
                    "115792089237316195423570985008687907853269984665640564039457584007913129639936"
                )
            },
            "`slot` must be a decimal string below 2^256",
        ),
        (
            "slot is omitted for erc1967",
            |f| entry(f, "implementation")["slot"] = json!("5"),
            "`slot` must be omitted",
        ),
        (
            "slot is omitted for erc7201",
            |f| entry(f, "main")["slot"] = json!("5"),
            "`slot` must be omitted",
        ),
        (
            "slot is omitted for keccak256",
            |f| entry(f, "legacy")["slot"] = json!("5"),
            "`slot` must be omitted",
        ),
        (
            "slot is present for custom",
            |f| remove(entry(f, "odd"), "slot"),
            "`slot` is required",
        ),
        (
            "the scheme is one of four",
            |f| entry(f, "odd")["baseSlotDerivation"]["scheme"] = json!("eip2535"),
            "`scheme` must be erc1967, erc7201, keccak256 or custom",
        ),
        (
            "an erc1967 role is one of three",
            |f| entry(f, "implementation")["baseSlotDerivation"]["role"] = json!("owner"),
            "`role` must be implementation, admin or beacon",
        ),
        (
            "erc1967 needs a role",
            |f| {
                remove(
                    &mut entry(f, "implementation")["baseSlotDerivation"],
                    "role",
                )
            },
            "`role` must be implementation, admin or beacon",
        ),
        (
            "an erc1967 slot holds an address",
            |f| entry(f, "implementation")["type"] = json!("t_uint256"),
            "its type must be inplace with 20 bytes",
        ),
        (
            "erc7201 needs a namespace",
            |f| remove(&mut entry(f, "main")["baseSlotDerivation"], "namespaceId"),
            "needs `namespaceId`",
        ),
        (
            "an erc7201 namespace has no whitespace",
            |f| entry(f, "main")["baseSlotDerivation"]["namespaceId"] = json!("example main"),
            "must not contain whitespace",
        ),
        (
            "a keccak256 namespace is printable ASCII",
            |f| entry(f, "legacy")["baseSlotDerivation"]["namespaceId"] = json!("org.exämple"),
            "must be printable ASCII",
        ),
        (
            "a struct member has no derivation of its own",
            |f| {
                f["types"]["t_struct(Pair)"]["members"][0]["baseSlotDerivation"] =
                    json!({ "scheme": "custom" })
            },
            "cannot carry `baseSlotDerivation`",
        ),
        (
            "an entry stays inside storage",
            |f| {
                entry(f, "pair")["slot"] = json!(
                    "115792089237316195423570985008687907853269984665640564039457584007913129639935"
                )
            },
            "runs past the last storage slot",
        ),
    ]);
}

#[test]
fn types_must_be_defined_sized_and_finite() {
    rejected(&[
        (
            "an entry's type is defined",
            |f| f["storage"][0]["type"] = json!("t_uint7"),
            "which `types` does not define",
        ),
        (
            "a mapping's value type is defined",
            |f| f["types"]["t_mapping(t_address,t_uint256)"]["value"] = json!("t_nothing"),
            "which `types` does not define",
        ),
        (
            "the encoding is known",
            |f| f["types"]["t_uint8"]["encoding"] = json!("packed"),
            "unknown encoding `packed`",
        ),
        (
            "numberOfBytes is a decimal string",
            |f| f["types"]["t_uint8"]["numberOfBytes"] = json!("0x1"),
            "`numberOfBytes` must be a positive decimal string",
        ),
        (
            "numberOfBytes is positive",
            |f| f["types"]["t_uint8"]["numberOfBytes"] = json!("0"),
            "`numberOfBytes` must be a positive decimal string",
        ),
        (
            "a uint has 1 to 32 bytes",
            |f| f["types"]["t_uint8"]["numberOfBytes"] = json!("33"),
            "`numberOfBytes` of a `uint`",
        ),
        (
            "an address has 20 bytes",
            |f| f["types"]["t_address"]["numberOfBytes"] = json!("32"),
            "`numberOfBytes` of a `address`",
        ),
        (
            "a bool has 1 byte",
            |f| f["types"]["t_bool"]["numberOfBytes"] = json!("2"),
            "`numberOfBytes` of a `bool`",
        ),
        (
            "decodeAs of an inplace type is one of five",
            |f| f["types"]["t_uint8"]["decodeAs"] = json!("string"),
            "`decodeAs` of an inplace type must be uint, int, address, bool or bytes",
        ),
        (
            "decodeAs of a bytes type is string or bytes",
            |f| f["types"]["t_string"]["decodeAs"] = json!("uint"),
            "`decodeAs` of a bytes type must be string or bytes",
        ),
        (
            "an enum decodes as uint",
            |f| f["types"]["t_enum(Status)"]["decodeAs"] = json!("int"),
            "`enumValues` needs `decodeAs` uint",
        ),
        (
            "an inplace type takes no members",
            |f| f["types"]["t_uint8"]["members"] = json!([]),
            "`members` is not allowed with encoding `inplace`",
        ),
        (
            "a mapping takes no length",
            |f| f["types"]["t_mapping(t_address,t_uint256)"]["length"] = json!(3),
            "`length` is not allowed with encoding `mapping`",
        ),
        (
            "a mapping key is a value type, a string or bytes",
            |f| f["types"]["t_mapping(t_address,t_uint256)"]["key"] = json!("t_struct(Pair)"),
            "a mapping key must be a value type, a string or bytes",
        ),
        (
            "an array length is positive",
            |f| f["types"]["t_array(t_uint8)33"]["length"] = json!(0),
            "`length` must be at least 1",
        ),
        (
            "an inplace array is 32 bytes per slot it takes",
            |f| f["types"]["t_array(t_uint8)33"]["numberOfBytes"] = json!("32"),
            "`numberOfBytes` must be 32 times the 2 slots",
        ),
        (
            "a mapping keeps one slot where it is declared",
            |f| f["types"]["t_mapping(t_address,t_uint256)"]["numberOfBytes"] = json!("64"),
            "a mapping keeps one slot where it is declared",
        ),
        (
            "a Solidity string keeps one slot where it is declared",
            |f| f["types"]["t_string"]["numberOfBytes"] = json!("1"),
            "a bytes keeps one slot where it is declared",
        ),
        (
            "a Solidity dynamic array keeps one slot where it is declared",
            |f| f["types"]["t_array(t_uint256)dyn"]["numberOfBytes"] = json!("16"),
            "a dynamic_array keeps one slot where it is declared",
        ),
        (
            "an offset as large as a number gets does not wrap around",
            |f| f["storage"][0]["offset"] = json!(u64::MAX),
            "`offset` 18446744073709551615 does not fit",
        ),
        (
            "an array too large to have a size is refused",
            |f| {
                f["types"]["t_array(t_uint8)33"]["value"] = json!("t_struct(Pair)");
                f["types"]["t_array(t_uint8)33"]["length"] = json!(u64::MAX);
            },
            "`numberOfBytes` must be 32 times",
        ),
        (
            "a struct is whole slots",
            |f| f["types"]["t_struct(Pair)"]["numberOfBytes"] = json!("53"),
            "must be a multiple of 32",
        ),
        (
            "a type does not contain itself",
            |f| f["types"]["t_struct(Pair)"]["members"][0]["type"] = json!("t_struct(Pair)"),
            "t_struct(Pair)",
        ),
    ]);
}

#[test]
fn a_type_id_defined_twice_is_refused() {
    let text = serde_json::to_string(&base()).unwrap().replacen(
        "\"types\":{",
        "\"types\":{\"t_uint8\":{\"encoding\":\"inplace\",\"decodeAs\":\"uint\",\"label\":\"uint8\",\"numberOfBytes\":\"1\"},",
        1,
    );
    assert_eq!(
        Layout::parse(text.as_bytes()).unwrap_err(),
        LayoutError::MemberTwice("t_uint8".into())
    );
}

#[test]
fn labels_name_exactly_one_value() {
    rejected(&[
        (
            "a label has no dot",
            |f| f["storage"][0]["label"] = json!("a.b"),
            "a label must not be empty or contain `.`",
        ),
        (
            "a label is not empty",
            |f| f["storage"][0]["label"] = json!(""),
            "a label must not be empty or contain `.`",
        ),
        (
            "top-level labels are unique",
            |f| f["storage"][1]["label"] = json!("a"),
            "the label is used twice",
        ),
        (
            "member labels are unique",
            |f| f["types"]["t_struct(Pair)"]["members"][1]["label"] = json!("left"),
            "member label `left` is used twice",
        ),
        (
            "a member label has no dot",
            |f| f["types"]["t_struct(Pair)"]["members"][1]["label"] = json!("le.ft"),
            "a label must not be empty or contain `.`",
        ),
        (
            "bit range labels are unique",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][1]["label"] = json!("balance"),
            "balance",
        ),
    ]);
}

#[test]
fn bit_ranges_stay_inside_the_value_and_apart() {
    rejected(&[
        (
            "a bitfield has ranges",
            |f| f["types"]["t_bitfield(State)"]["bitranges"] = json!([]),
            "`bitranges` must not be empty",
        ),
        (
            "a bit index is below 8 x numberOfBytes",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][1]["bit"] = json!(256),
            "frozen",
        ),
        (
            "hi is bigger than lo",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][0]["bits"] = json!([0, 254]),
            "balance",
        ),
        (
            "hi is not equal to lo",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][0]["bits"] = json!([7, 7]),
            "balance",
        ),
        (
            "ranges do not overlap",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][0]["bits"] = json!([255, 0]),
            "overlap",
        ),
        (
            "a single bit decodes as bool",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][1]["type"] = json!("t_uint8"),
            "a single `bit` must decode as bool",
        ),
        (
            "a range decodes as uint or int",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][0]["type"] = json!("t_address"),
            "`bits` must decode as uint or int",
        ),
        (
            "bits holds two indices",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][0]["bits"] = json!([254]),
            "`bits` must hold two indices",
        ),
        (
            "a range has bit or bits, not both",
            |f| f["types"]["t_bitfield(State)"]["bitranges"][1]["bits"] = json!([3, 2]),
            "frozen",
        ),
        (
            "a range has bit or bits",
            |f| remove(&mut f["types"]["t_bitfield(State)"]["bitranges"][1], "bit"),
            "frozen",
        ),
    ]);
}

#[test]
fn fixed_positions_do_not_overlap() {
    rejected(&[
        (
            "two entries do not share a byte",
            |f| f["storage"][1]["offset"] = json!(0),
            "entries `a` and `b` both cover slot 0",
        ),
        (
            "a wide entry does not run into the next",
            |f| entry(f, "list")["slot"] = json!("5"),
            "both cover slot 5",
        ),
        (
            "struct members do not share a byte",
            |f| f["types"]["t_struct(Pair)"]["members"][2]["offset"] = json!(19),
            "members `right` and `flag` overlap",
        ),
        (
            "a value stays inside its slot",
            |f| f["storage"][1]["offset"] = json!(32),
            "`offset` 32 does not fit",
        ),
        (
            "a wide value does not straddle slots",
            |f| entry(f, "balances")["offset"] = json!(1),
            "`offset` 1 does not fit",
        ),
        (
            "a member stays inside its struct",
            |f| f["types"]["t_struct(Pair)"]["members"][1]["slot"] = json!("2"),
            "Pair",
        ),
    ]);
}

/// A head smaller than a slot would let an array pack several of them into
/// one slot, where each of them needs the whole slot.
#[test]
fn an_array_cannot_pack_the_heads_of_strings() {
    let mut file = base();
    file["types"]["t_string"]["numberOfBytes"] = json!("1");
    file["types"]["t_array(t_uint8)33"]["value"] = json!("t_string");
    assert!(parse(&file).is_err());
}

/// Vyper keeps its own sizes: a string or a dynamic array sits in place,
/// length first, and takes as many whole slots as it can grow to.
#[test]
fn vyper_strings_and_dynamic_arrays_keep_their_in_place_sizes() {
    let layout = parse(&file(
        "Vyper",
        "0.3.10",
        json!([
            { "label": "name", "slot": "0", "type": "t_string" },
            { "label": "list", "slot": "3", "type": "t_dyn" },
            { "label": "balances", "slot": "8", "type": "t_map" },
        ]),
        json!({
            "t_string": { "encoding": "bytes", "decodeAs": "string", "label": "String[64]", "numberOfBytes": "96" },
            "t_dyn": { "encoding": "dynamic_array", "value": "t_uint256", "label": "DynArray[uint256, 4]", "numberOfBytes": "160" },
            "t_map": { "encoding": "mapping", "key": "t_address", "value": "t_uint256", "label": "HashMap[address, uint256]", "numberOfBytes": "32" },
        }),
    ));
    assert!(layout.is_ok(), "{layout:?}");
}

#[test]
fn vyper_files_never_pack() {
    let vyper = |storage: Value, types: Value| parse(&file("Vyper", "0.3.10", storage, types));
    let string = json!({ "t_string": { "encoding": "bytes", "decodeAs": "string", "label": "String[64]", "numberOfBytes": "96" } });

    let error = vyper(
        json!([{ "label": "a", "slot": "0", "offset": 1, "type": "t_uint8" }]),
        string.clone(),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Vyper never packs, so `offset` must be 0"),
        "{error}"
    );

    // Two one-byte values at one slot would be packing by another name.
    let error = vyper(
        json!([{ "label": "a", "slot": "0", "type": "t_uint8" }, { "label": "b", "slot": "0", "type": "t_uint8" }]),
        string,
    )
    .unwrap_err();
    assert!(error.to_string().contains("both cover slot 0"), "{error}");
}

#[test]
fn display_logic_stays_inside_the_json_logic_subset() {
    rejected(&[
        (
            "only the listed operators",
            |f| entry(f, "odd")["display"]["template"][0]["condition"] = json!({ "map": [1, 2] }),
            "map",
        ),
        (
            "an operator takes an argument list",
            |f| {
                entry(f, "odd")["display"]["template"][0]["condition"] =
                    json!({ ">": [1, 2], "<": [1, 2] })
            },
            "odd",
        ),
    ]);
}
