//! Recipes: each way to write a derivation down, against slots hashed here by
//! hand, and what a wrong or a hostile one can not do.

mod common;

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_primitives::{Address, B256, Bytes, U256, address, keccak256};
use common::{BLOCKS, block};
use ethm_core::{
    BlockInput, ChangeList, FIXED_BELOW, HintError, HintSet, KeyHint, KeyOrigin, LayoutSet,
    Prestate, Recipe, RecipeError, Recipes, TxView, decode, prepare, prepare_for, verify::Log,
};
use ethm_eip8317::{HashOrder, Root, SlotPath};
use serde_json::{Value, json};

const HOLDER: Address = address!("00000000000000000000000000000000000000aa");
const OTHER: Address = address!("00000000000000000000000000000000000000bb");
const OWNER: Address = address!("1234567890123456789012345678901234567890");

fn word(n: u64) -> [u8; 32] {
    U256::from(n).to_be_bytes()
}

fn hash(parts: &[&[u8]]) -> U256 {
    U256::from_be_bytes(keccak256(parts.concat()).0)
}

/// A recipe for these slots that starts from every `Moved` event.
fn recipe(name: &str, slots: &Value) -> Recipe {
    let events = ["Moved(address,int24)"];
    let file = json!({"recipe": 1, "name": name, "about": "a test", "source": "here",
        "events": events, "slots": slots});
    Recipe::parse(file.to_string().as_bytes()).unwrap()
}

fn recipes(all: Vec<Recipe>) -> Recipes {
    Recipes::new(all).unwrap()
}

/// A block of one transaction, in which each account wrote these slots.
///
/// Its log has the owner as topic 1 and the tick -5 as topic 2, and as data
/// the words 9 and 0x1122.
fn moved(writes: &[(Address, &[U256])]) -> BlockInput {
    let changes: Vec<AccountChanges> = writes
        .iter()
        .map(|(account, slots)| {
            let mut slots = slots.to_vec();
            slots.sort();
            AccountChanges {
                address: *account,
                storage_changes: slots
                    .into_iter()
                    .map(|slot| SlotChanges {
                        slot,
                        changes: vec![StorageChange {
                            block_access_index: BlockAccessIndex(1),
                            new_value: U256::from(7),
                        }],
                    })
                    .collect(),
                ..Default::default()
            }
        })
        .collect();
    let mut rlp = Vec::new();
    alloy_rlp::encode_list(&changes, &mut rlp);
    let tick = U256::from(5).wrapping_neg().to_be_bytes();
    let log = |address| Log {
        address,
        topics: vec![
            keccak256("Moved(address,int24)"),
            OWNER.into_word(),
            B256::from(tick),
        ],
        data: [word(9), word(0x1122)].concat().into(),
    };
    let tx = TxView {
        to: Some(HOLDER),
        input: [&[1, 2, 3, 4][..], &word(77), &[0xab; 10]].concat().into(),
        logs: writes.iter().map(|(account, _)| log(*account)).collect(),
    };
    BlockInput::simulated(1, ChangeList::unverified(&rlp).unwrap(), vec![tx])
}

fn computed(input: &BlockInput, recipes: &Recipes) -> HintSet {
    let (layouts, hints) = (LayoutSet::empty(), HintSet::default());
    prepare(input, &layouts, &hints)
        .unplaced()
        .recipe_hints(recipes)
}

/// Every expression, start and step finds the slot it says.
#[test]
fn each_form_gives_the_slot_it_says() {
    let owner = OWNER.as_slice();
    let tick = &U256::from(5).wrapping_neg().to_be_bytes::<32>()[29..];
    let (one, nine) = (word(1), word(9));
    let mapping =
        |key: &Value| json!([{"from": {"slot": {"word": "0x1"}}, "then": [{"key": key}]}]);
    let packed = json!({"keccak": {"pack": [
        {"last": [{"topic": 1}, 20]}, {"last": [{"topic": 2}, 3]}, {"bytes": "0xff"}
    ]}});
    let position = hash(&[owner, tick, &[0xff]]).to_be_bytes::<32>();
    let raw = |key: &[u8]| hash(&[key, &one]);
    let at = |words: &[[u8; 32]]| words.concat();
    let cases = [
        ("packed fields", mapping(&packed), raw(&position)),
        ("data", mapping(&json!({"keccak": {"data": 1}})), {
            raw(&hash(&[&word(0x1122)]).to_be_bytes::<32>())
        }),
        ("data bytes", mapping(&json!({"data_bytes": [30, 5]})), {
            raw(&at(&[nine, word(0x1122)])[30..35])
        }),
        (
            "data from",
            mapping(&json!({"keccak": {"pack": [{"bytes": "0x01"}, {"data_from": 0}]}})),
            { raw(&hash(&[&[1], &nine, &word(0x1122)]).to_be_bytes::<32>()) },
        ),
        ("argument", mapping(&json!({"keccak": {"argument": 0}})), {
            raw(&hash(&[&word(77)]).to_be_bytes::<32>())
        }),
        (
            "calldata",
            mapping(&json!({"calldata": [2, 3]})),
            raw(&[3, 4, 0]),
        ),
        ("windows", mapping(&json!({"windows": 11})), {
            raw(&[&[77][..], &[0xab; 10]].concat())
        }),
        (
            "range",
            mapping(&json!({"pack": [{"range": [3, 6]}, {"bytes": "0x01"}]})),
            { raw(&[&word(5)[..], &[1]].concat()) },
        ),
        (
            "near",
            mapping(&json!({"last": [{"near": [{"data": 0}, 2]}, 31]})),
            { raw(&word(7)[1..]) },
        ),
        (
            "first",
            mapping(&json!({"first": [{"topic": 2}, 7]})),
            raw(&[0xff; 7]),
        ),
        (
            "pad",
            mapping(&json!({"keccak": {"pad": {"calldata": [0, 4]}}})),
            { raw(&hash(&[&word(0x0102_0304)]).to_be_bytes::<32>()) },
        ),
        (
            "shr",
            mapping(&json!({"keccak": {"shr": [{"data": 1}, 8]}})),
            { raw(&hash(&[&word(0x11)]).to_be_bytes::<32>()) },
        ),
        (
            "div",
            mapping(&json!({"keccak": {"div": [{"data": 0}, 4]}})),
            { raw(&hash(&[&word(2)]).to_be_bytes::<32>()) },
        ),
        (
            "one of",
            mapping(&json!({"one_of": [{"bytes": "0x01"}, {"bytes": "0x02"}]})),
            { raw(&[2]) },
        ),
        (
            "any",
            mapping(&json!({"last": [{"any": "names"}, 20]})),
            raw(owner),
        ),
        (
            "preimage",
            json!([{"from": {"preimage": {"pack": [
                {"last": [{"topic": 1}, 20]}, {"bytes": "0x000000000000000087a211a2"}
            ]}}}]),
            hash(&[owner, &[0, 0, 0, 0, 0, 0, 0, 0, 0x87, 0xa2, 0x11, 0xa2]]),
        ),
        (
            "keccak",
            json!([{"from": {"keccak": ["my.slot"]}, "then": [{"add": 3}]}]),
            { hash(&[b"my.slot"]) + U256::from(3) },
        ),
        ("erc7201", json!([{"from": {"erc7201": ["my.space"]}}]), {
            SlotPath::at(Root::Erc7201("my.space".into())).eval()
        }),
        (
            "key after",
            json!([{"from": {"slot": {"word": "0x1"}},
            "then": [{"key_after": {"calldata": [0, 4]}}]}]),
            hash(&[&one, &[1, 2, 3, 4]]),
        ),
        (
            "steps",
            json!([{"from": {"slot": {"word": "0x1"}}, "then": [
                {"key": packed}, {"add": 6}, {"key": {"data": 0}}, "deref", {"add": 200_000}
            ]}]),
            {
                let inner = (raw(&position) + U256::from(6)).to_be_bytes::<32>();
                let list = hash(&[&nine, &inner]).to_be_bytes::<32>();
                hash(&[&list]) + U256::from(200_000)
            },
        ),
    ];
    for (what, slots, slot) in cases {
        let input = moved(&[(HOLDER, &[slot])]);
        assert_eq!(computed(&input, &Recipes::default()), HintSet::default());
        let found = computed(&input, &recipes(vec![recipe("one", &slots)]));
        let path = found
            .path(slot)
            .unwrap_or_else(|| panic!("{what} finds nothing"));
        assert_eq!(path.eval(), slot, "{what}");
        assert_eq!(found.hints().len(), 1, "{what}");
    }
}

fn balance_seed(owner: Value) -> Value {
    json!([{"from": {"preimage": {"pack": [
        {"last": [owner, 20]}, {"bytes": "0x000000000000000087a211a2"}
    ]}}}])
}

fn balance() -> U256 {
    let seed = [0, 0, 0, 0, 0, 0, 0, 0, 0x87, 0xa2, 0x11, 0xa2];
    hash(&[OWNER.as_slice(), &seed])
}

/// What a recipe finds is a hint like any other: it is marked as supplied,
/// and to add it later gives the bytes that preparing with it does.
#[test]
fn a_block_with_recipes_is_that_block_with_their_hints() {
    let slot = balance();
    let input = moved(&[(HOLDER, &[slot, slot + U256::from(1_u64 << 40)])]);
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let set = recipes(vec![recipe("solady", &balance_seed(json!({"topic": 1})))]);

    let prepared = prepare(&input, &layouts, &none);
    assert_eq!(prepared.unplaced().slots().len(), 2);
    let hints = prepared.unplaced().recipe_hints(&set);
    let later = prepared.hinted(hints.clone());
    assert_eq!(
        later.unplaced().slots(),
        [(HOLDER, slot + U256::from(1_u64 << 40))]
    );
    let later = later.decode(&Prestate::empty());
    assert_eq!(later, decode(&input, &layouts, &hints, &Prestate::empty()));

    let fact = later
        .facts
        .iter()
        .find(|fact| fact.storage().is_some_and(|s| s.slot == slot));
    let storage = fact.unwrap().storage().unwrap();
    assert_eq!(storage.key_origin, KeyOrigin::Supplied);
}

/// Which places a block is given does not depend on who asks. So one account
/// reads as it does in the whole block, and when it has no write left over
/// nothing is looked for.
#[test]
fn some_accounts_get_the_places_the_block_gets() {
    let slot = balance();
    let known =
        SlotPath::slot(U256::from(1)).word_key(OWNER.into_word().into(), HashOrder::KeySlot);
    let third = Address::repeat_byte(0x77);
    let input = moved(&[
        (HOLDER, &[slot]),
        (OTHER, &[slot]),
        (third, &[known.eval()]),
    ]);
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let set = recipes(vec![recipe("solady", &balance_seed(json!({"topic": 1})))]);
    let whole = prepare(&input, &layouts, &none);
    let hints = whole.unplaced().recipe_hints(&set);
    assert_eq!(hints.hints().len(), 1);
    let whole = whole.hinted(hints.clone()).decode(&Prestate::empty());

    for asked in [HOLDER, OTHER, third] {
        let scoped = prepare_for(&input, &layouts, &none, &[asked]);
        let supplied = scoped.unplaced().recipe_hints(&set);
        let expected = if asked == third { &none } else { &hints };
        assert_eq!(&supplied, expected);
        let said = scoped.hinted(supplied).decode(&Prestate::empty()).facts;
        let of_block = whole.facts.iter().filter(|fact| fact.account == asked);
        assert_eq!(said, of_block.cloned().collect::<Vec<_>>());
    }
}

/// A recipe for the wrong seed, field or account finds nothing, and the
/// stream is then the bare one, byte for byte.
#[test]
fn a_wrong_recipe_changes_nothing() {
    let slot = balance();
    let input = moved(&[(HOLDER, &[slot])]);
    let mut elsewhere = json!({"recipe": 1, "name": "elsewhere", "about": "a test",
        "source": "here", "accounts": [OTHER], "slots": balance_seed(json!({"any": "words"}))});
    let read = |file: &Value| Recipe::parse(file.to_string().as_bytes()).unwrap();
    let wrong = recipes(vec![
        recipe("field", &balance_seed(json!({"topic": 2}))),
        read(&elsewhere),
    ]);
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let prepared = prepare(&input, &layouts, &none);
    let hints = prepared.unplaced().recipe_hints(&wrong);
    assert_eq!(hints, HintSet::default());
    let bare = decode(&input, &layouts, &none, &Prestate::empty());
    assert_eq!(
        prepared.hinted(hints).decode(&Prestate::empty()).hash(),
        bare.hash()
    );

    elsewhere["accounts"] = json!([HOLDER]);
    assert_eq!(
        computed(&input, &recipes(vec![read(&elsewhere)]))
            .hints()
            .len(),
        1
    );
}

/// The order of the files never shows. One that names its event goes before
/// one that is tried on everything.
#[test]
fn recipes_give_the_same_hints_in_any_order() {
    let slot = hash(&[&word(9), &word(1)]);
    let deep = hash(&[OWNER.as_slice(), &slot.to_be_bytes::<32>()]);
    let input = moved(&[(HOLDER, &[deep]), (OTHER, &[balance()])]);
    let step = json!([{"from": {"slot": {"word": "0x1"}},
        "then": [{"key": {"data": 0}}, {"key": {"last": [{"topic": 1}, 20]}}]}]);
    let all = [
        recipe("z", &step),
        recipe("a", &balance_seed(json!({"any": "names"}))),
        recipe("m", &step),
    ];
    let forward = recipes(all.to_vec());
    let back = recipes(all.iter().rev().cloned().collect());
    assert_eq!(forward, back);
    assert_eq!(computed(&input, &forward).hints().len(), 2);
}

/// A recipe that asks for more than a block's share of the work stops at a
/// count, and the ones after it still have theirs.
#[test]
fn a_recipe_that_never_ends_does_not_take_the_place_of_others() {
    let slot = balance();
    let input = moved(&[(HOLDER, &[slot])]);
    let wide = json!({"range": [0, 65_536]});
    let endless = json!([
        {"from": {"slot": wide}, "then": [{"key": wide}, {"key": wide}, {"key": wide}]},
        {"from": {"preimage": {"pack": [wide, wide, wide]}}},
    ]);
    let found = computed(
        &input,
        &recipes(vec![
            recipe("a", &endless),
            recipe("b", &balance_seed(json!({"topic": 1}))),
        ]),
    );
    assert_eq!(found.hints().len(), 1);
}

#[test]
fn a_file_that_is_no_recipe_is_refused() {
    let sound = json!({"recipe": 1, "name": "a", "about": "b", "source": "c",
        "slots": [{"from": {"slot": {"word": "0x1"}}, "then": ["deref"]}]});
    let parse = |file: &Value| Recipe::parse(file.to_string().as_bytes());
    assert!(parse(&sound).is_ok());
    let with = |field: &str, value: Value| {
        let mut file = sound.clone();
        file[field] = value;
        parse(&file)
    };
    assert_eq!(with("recipe", json!(2)), Err(RecipeError::Version(2)));
    let slot = |from: Value, then: Value| json!([{"from": from, "then": then}]);
    let key = |key: Value| slot(json!({"slot": {"word": "0x1"}}), json!([{"key": key}]));
    for (field, value) in [
        ("name", json!("Not A File")),
        ("name", json!("../up")),
        ("about", json!("")),
        ("events", json!(["Transfer"])),
        ("events", json!(["0x12"])),
        ("more", json!(1)),
        ("slots", json!([])),
        ("slots", slot(json!({"slot": {"word": "0x1"}}), json!([]))),
        (
            "slots",
            slot(json!({"slot": {"word": "0x1"}}), json!([{"add": 1}])),
        ),
        (
            "slots",
            slot(json!({"slot": {"word": "0x1"}}), json!(vec!["deref"; 33])),
        ),
        ("slots", slot(json!({"erc7201": []}), json!([]))),
        ("slots", key(json!({"topic": 1}))),
        ("slots", key(json!({"range": [5, 5]}))),
        ("slots", key(json!({"range": [0, 65_537]}))),
        ("slots", key(json!({"windows": 5000}))),
        ("slots", key(json!({"div": [{"argument": 0}, 0]}))),
        ("slots", key(json!({"guess": 1}))),
    ] {
        let refused = with(field, value.clone());
        assert!(
            matches!(refused, Err(RecipeError::Form(_))),
            "{field} {value}"
        );
    }
    let one = parse(&sound).unwrap();
    assert_eq!(
        Recipes::new(vec![one.clone(), one]),
        Err(RecipeError::Twice("a".into()))
    );
}

/// With a free number at the end, a path from anywhere would reach any slot.
#[test]
fn a_path_that_adds_its_way_to_the_slot_is_no_hint() {
    let mapping = SlotPath::slot(U256::from(1)).word_key(U256::from(2), HashOrder::KeySlot);
    let hash = mapping.eval();
    let to = |slot: U256| KeyHint::new(slot, mapping.clone().plus(slot.wrapping_sub(hash)));
    let far = U256::from(FIXED_BELOW);
    assert!(to(hash + far - U256::from(1)).is_ok());
    assert!(to(hash - far + U256::from(1)).is_ok());
    assert_eq!(to(hash + far), Err(HintError::TooFar(far)));
    assert_eq!(to(hash - far), Err(HintError::TooFar(far.wrapping_neg())));
    assert!(matches!(to(balance()), Err(HintError::TooFar(_))));
}

/// On recorded blocks a set that finds nothing leaves every byte as it was.
#[test]
fn recorded_blocks_without_a_find_keep_their_bytes() {
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let nothing = recipes(vec![recipe(
        "nothing",
        &balance_seed(json!({"any": "own"})),
    )]);
    for name in BLOCKS {
        let input = block(name).input();
        let bare = decode(&input, &layouts, &none, &Prestate::empty());
        let prepared = prepare(&input, &layouts, &none);
        let hints = prepared.unplaced().recipe_hints(&nothing);
        assert_eq!(
            prepared.hinted(hints).decode(&Prestate::empty()),
            bare,
            "{name}"
        );
    }
}

#[test]
fn bytes_of_a_recipe_are_hex() {
    let slots = json!([{"from": {"preimage": {"bytes": Bytes::from(vec![7; 32])}}}]);
    let slot = hash(&[&[7; 32]]);
    let input = moved(&[(HOLDER, &[slot])]);
    let found = computed(&input, &recipes(vec![recipe("bytes", &slots)]));
    let path = SlotPath::slot(U256::from_be_bytes([7; 32])).deref();
    assert_eq!(found.path(slot), Some(&path));
}
