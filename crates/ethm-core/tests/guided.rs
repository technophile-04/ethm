//! What a caller supplies wins over the blind search: a layout places the
//! writes of its account at keys and positions no stage would try, a hint
//! places its slot, and neither changes the place of any other write.

mod common;

use std::collections::BTreeMap;

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_primitives::{Address, U256, address, b256};
use common::{
    BLOCKS, BONDING_CURVE, HOODI_GETH, MAINNET_RETH, SEPOLIA_GETH, TEST_DOLLAR, USDC, block,
    layouts,
};
use ethm_core::{
    BlockInput, ChangeList, FactStream, HintSet, KeyHint, KeyOrigin, LayoutSet, Prestate,
    StorageFact, TxView, decode, verify::Log,
};
use ethm_eip8317::{BytesKeyEnc, HashOrder, Layout, SlotPath};
use serde_json::{Value, json};

const ACCOUNT: Address = address!("00000000000000000000000000000000000000aa");

fn run(input: &BlockInput, layouts: &LayoutSet, hints: &HintSet) -> FactStream {
    decode(input, layouts, hints, &Prestate::empty())
}

/// One transaction that writes 1 to the slot of each path.
fn writing(paths: &[&SlotPath], tx: TxView) -> BlockInput {
    let mut changes = AccountChanges::new(ACCOUNT);
    changes.storage_changes = paths
        .iter()
        .map(|path| {
            let change = StorageChange::new(BlockAccessIndex(1), U256::from(1));
            SlotChanges::new(path.eval(), vec![change])
        })
        .collect();
    let list = ChangeList::unverified(&alloy_rlp::encode(vec![changes])).unwrap();
    BlockInput::simulated(1, list, vec![tx])
}

/// A layout of the account, in use from the start of the block.
fn assigned(language: &str, version: &str, storage: Value, types: Value) -> LayoutSet {
    let file = json!({
        "compiler": { "language": language, "version": version },
        "context": { "deployments": [{ "chainId": 1, "address": ACCOUNT }] },
        "storage": storage,
        "types": types,
    });
    let layout = Layout::parse(&serde_json::to_vec(&file).unwrap()).unwrap();
    LayoutSet::empty().assign(ACCOUNT, 0, layout, []).unwrap()
}

fn storage(stream: &FactStream, slot: U256) -> &StorageFact {
    stream
        .facts
        .iter()
        .filter(|fact| fact.account == ACCOUNT)
        .filter_map(|fact| fact.storage())
        .find(|storage| storage.slot == slot)
        .unwrap()
}

fn log(topics: &[U256]) -> Log {
    Log {
        address: ACCOUNT,
        topics: [U256::from(1)]
            .iter()
            .chain(topics)
            .map(|topic| topic.to_be_bytes::<32>().into())
            .collect(),
        data: Default::default(),
    }
}

fn mapping(key: &str, value: &str) -> Value {
    json!({ "encoding": "mapping", "key": key, "value": value, "label": "mapping", "numberOfBytes": "32" })
}

fn scalar(decode: &str, bytes: u64) -> Value {
    json!({ "encoding": "inplace", "decodeAs": decode, "label": decode, "numberOfBytes": bytes.to_string() })
}

/// The layout names positions past every one the profile tries, keys of
/// types it would never guess, and three levels below them.
#[test]
fn a_layout_places_writes_the_blind_search_cannot_reach() {
    let user = U256::from_be_slice(&[0x5a; 20]);
    // `users[user]` is a struct with an array of structs that hold a mapping
    // each. `modes` is keyed by a uint16 no transaction shows, and
    // `switches` by an int8 and then a bool.
    let layouts = assigned(
        "Solidity",
        "0.8.24",
        json!([
            { "label": "users", "type": "t_users", "slot": "5000" },
            { "label": "modes", "type": "t_modes", "slot": "5001" },
            { "label": "names", "type": "t_names", "slot": "5002" },
            { "label": "switches", "type": "t_switches", "slot": "5003" }
        ]),
        json!({
            "t_address": scalar("address", 20),
            "t_uint16": scalar("uint", 2),
            "t_uint256": scalar("uint", 32),
            "t_bool": scalar("bool", 1),
            "t_int8": scalar("int", 1),
            "t_string": { "encoding": "bytes", "decodeAs": "string", "label": "string", "numberOfBytes": "32" },
            "t_users": mapping("t_address", "t_user"),
            "t_user": { "encoding": "inplace_struct", "label": "User", "numberOfBytes": "64", "members": [
                { "label": "count", "type": "t_uint256", "slot": "0" },
                { "label": "orders", "type": "t_orders", "slot": "1" }
            ] },
            "t_orders": { "encoding": "dynamic_array", "value": "t_order", "label": "Order[]", "numberOfBytes": "32" },
            "t_order": { "encoding": "inplace_struct", "label": "Order", "numberOfBytes": "64", "members": [
                { "label": "size", "type": "t_uint256", "slot": "0" },
                { "label": "fills", "type": "t_fills", "slot": "1" }
            ] },
            "t_fills": mapping("t_address", "t_uint256"),
            "t_modes": mapping("t_uint16", "t_uint256"),
            "t_names": mapping("t_string", "t_uint256"),
            "t_switches": mapping("t_int8", "t_perbool"),
            "t_perbool": mapping("t_bool", "t_uint256"),
        }),
    );
    let at = |slot: u64| SlotPath::slot(U256::from(slot));
    let solidity = HashOrder::KeySlot;
    let orders = at(5000).word_key(user, solidity).plus(U256::from(1));
    // The fills of order 3, in a user struct no slot of which was written.
    let fill = orders.deref().plus(U256::from(7)).word_key(user, solidity);
    let mode = at(5001).word_key(U256::from(0xbeef), solidity);
    let name = at(5002).bytes_key(b"alice", BytesKeyEnc::Raw, solidity);
    let switch = at(5003)
        .word_key(U256::from(100).wrapping_neg(), solidity)
        .word_key(U256::from(1), solidity);

    let mut calldata = vec![0xde, 0xad, 0xbe, 0xef];
    calldata.extend_from_slice(&U256::from(5).to_be_bytes::<32>());
    calldata.extend_from_slice(b"alice");
    let input = writing(
        &[&fill, &mode, &name, &switch],
        TxView {
            to: None,
            input: calldata.into(),
            logs: vec![log(&[user])],
        },
    );
    let bare = run(&input, &LayoutSet::empty(), &HintSet::default());
    let named = run(&input, &layouts, &HintSet::default());
    // `orders[3]`: an element is two slots, so 7 past the data is `fills`
    // of element 3.
    for (path, label) in [
        (&fill, vec!["users", "orders", "fills"]),
        (&mode, vec!["modes"]),
        (&name, vec!["names"]),
        (&switch, vec!["switches"]),
    ] {
        assert_eq!(storage(&bare, path.eval()).path, None);
        let found = storage(&named, path.eval());
        assert_eq!(found.path.as_ref(), Some(path));
        assert_eq!(found.key_origin, KeyOrigin::Committed);
        assert_eq!(found.naming.as_ref().unwrap().values[0].label, label);
    }
}

/// `keccak256(pad(5) ‖ pad(3))` is key 5 at position 3 in Solidity and key 3
/// at position 5 in Vyper. A layout says which compiler the contract has, so
/// it is asked before the profile's default.
#[test]
fn a_layout_decides_a_hash_two_compilers_read_differently() {
    let solidity = SlotPath::slot(U256::from(3)).word_key(U256::from(5), HashOrder::KeySlot);
    let vyper = SlotPath::slot(U256::from(5)).word_key(U256::from(3), HashOrder::SlotKey);
    assert_eq!(solidity.eval(), vyper.eval());
    let input = writing(&[&solidity], TxView::default());
    let layout = |language: &str, version: &str, slot: &str| {
        assigned(
            language,
            version,
            json!([{ "label": "table", "type": "t_table", "slot": slot }]),
            json!({ "t_table": mapping("t_uint256", "t_uint256"), "t_uint256": scalar("uint", 32) }),
        )
    };
    let place = |layouts: &LayoutSet| {
        let stream = run(&input, layouts, &HintSet::default());
        storage(&stream, solidity.eval()).path.clone()
    };
    assert_eq!(place(&LayoutSet::empty()), Some(solidity.clone()));
    assert_eq!(
        place(&layout("Solidity", "0.8.24", "3")),
        Some(solidity.clone())
    );
    assert_eq!(place(&layout("Vyper", "0.4.0", "5")), Some(vyper));
}

/// A hint wins over the search, so the Fact says the place was supplied even
/// where the block's own keys find it. A layout is exact and wins over both.
#[test]
fn a_layout_comes_before_a_hint_and_a_hint_before_the_search() {
    let user = U256::from_be_slice(&[0x5a; 20]);
    let path = SlotPath::slot(U256::from(3)).word_key(user, HashOrder::KeySlot);
    let input = writing(
        &[&path],
        TxView {
            logs: vec![log(&[user])],
            ..TxView::default()
        },
    );
    let hints = HintSet::new(vec![KeyHint::new(path.eval(), path.clone()).unwrap()]);
    let layouts = assigned(
        "Solidity",
        "0.8.24",
        json!([{ "label": "balances", "type": "t_table", "slot": "3" }]),
        json!({
            "t_table": mapping("t_address", "t_uint256"),
            "t_address": scalar("address", 20),
            "t_uint256": scalar("uint", 32),
        }),
    );
    let origin = |layouts: &LayoutSet, hints: &HintSet| {
        let stream = run(&input, layouts, hints);
        let found = storage(&stream, path.eval());
        assert_eq!(found.path.as_ref(), Some(&path));
        found.key_origin
    };
    let none = HintSet::default();
    assert_eq!(origin(&LayoutSet::empty(), &none), KeyOrigin::Committed);
    assert_eq!(origin(&LayoutSet::empty(), &hints), KeyOrigin::Supplied);
    assert_eq!(origin(&layouts, &hints), KeyOrigin::Committed);
}

/// What each transaction shows and the slots it writes 1 to, by account and
/// path, with the slots that are only read.
fn block_of(
    txs: Vec<(TxView, Vec<(Address, &SlotPath)>)>,
    reads: &[(Address, &SlotPath)],
) -> BlockInput {
    let mut accounts: BTreeMap<Address, AccountChanges> = BTreeMap::new();
    let mut views = Vec::new();
    for (idx, (view, writes)) in (1..).zip(txs) {
        for (account, path) in writes {
            let changes = accounts
                .entry(account)
                .or_insert_with(|| AccountChanges::new(account));
            let change = StorageChange::new(BlockAccessIndex(idx), U256::from(1));
            changes
                .storage_changes
                .push(SlotChanges::new(path.eval(), vec![change]));
        }
        views.push(view);
    }
    for (account, path) in reads {
        let changes = accounts
            .entry(*account)
            .or_insert_with(|| AccountChanges::new(*account));
        changes.storage_reads.push(path.eval());
    }
    let mut accounts: Vec<AccountChanges> = accounts.into_values().collect();
    for changes in &mut accounts {
        changes.storage_changes.sort_by_key(|change| change.slot);
        changes.storage_reads.sort();
    }
    let list = ChangeList::unverified(&alloy_rlp::encode(accounts)).unwrap();
    BlockInput::simulated(1, list, views)
}

fn showing(topics: &[U256]) -> TxView {
    TxView {
        logs: vec![log(topics)],
        ..TxView::default()
    }
}

/// Two clones share slot numbers. The first one's array is where the search
/// finds the place that the second one's mapping is inside of. A hint or a
/// layout that gives the first its only write leaves the second's where it
/// was.
#[test]
fn a_supplied_place_is_still_searched_inside() {
    let clone = address!("00000000000000000000000000000000000000bb");
    let user = U256::from_be_slice(&[0x5a; 20]);
    let place = SlotPath::slot(U256::from(2)).word_key(user, HashOrder::KeySlot);
    let array = place.clone().deref();
    let inside = array.clone().word_key(U256::from(7), HashOrder::KeySlot);
    let input = block_of(
        vec![
            (showing(&[user]), vec![(ACCOUNT, &array)]),
            (showing(&[user]), vec![(clone, &inside)]),
        ],
        &[(ACCOUNT, &place), (clone, &array)],
    );
    let bare = run(&input, &LayoutSet::empty(), &HintSet::default());
    assert_eq!(
        places(&bare),
        [
            (1, ACCOUNT, array.eval(), Some(&array)),
            (2, clone, inside.eval(), Some(&inside)),
        ]
    );

    let hints = HintSet::new(vec![KeyHint::new(array.eval(), array.clone()).unwrap()]);
    let hinted = run(&input, &LayoutSet::empty(), &hints);
    assert_eq!(
        storage(&hinted, array.eval()).key_origin,
        KeyOrigin::Supplied
    );
    assert_eq!(places(&hinted), places(&bare));

    // This layout knows the array and nothing inside it.
    let layouts = assigned(
        "Solidity",
        "0.8.24",
        json!([{ "label": "lists", "type": "t_lists", "slot": "2" }]),
        json!({
            "t_lists": mapping("t_address", "t_list"),
            "t_list": { "encoding": "dynamic_array", "value": "t_uint256", "label": "uint256[]", "numberOfBytes": "32" },
            "t_address": scalar("address", 20),
            "t_uint256": scalar("uint", 32),
        }),
    );
    let named = run(&input, &layouts, &HintSet::default());
    assert!(storage(&named, array.eval()).naming.is_some());
    assert_eq!(places(&named), places(&bare));
}

/// A proxy upgraded inside the block has two layouts. The later one is tried
/// with the keys of every writer, so the writes the earlier one placed take
/// none of them away.
#[test]
fn an_earlier_layout_takes_no_key_from_a_later_one() {
    let user = U256::from_be_slice(&[0x5a; 20]);
    let first = SlotPath::slot(U256::from(5000)).word_key(user, HashOrder::KeySlot);
    let second = SlotPath::slot(U256::from(6000)).word_key(user, HashOrder::KeySlot);
    // Only the first transaction shows the key.
    let input = block_of(
        vec![
            (showing(&[user]), vec![(ACCOUNT, &first)]),
            (TxView::default(), vec![(ACCOUNT, &second)]),
        ],
        &[],
    );
    let table = |label: &str, slot: &str| {
        let set = assigned(
            "Solidity",
            "0.8.24",
            json!([{ "label": label, "type": "t_table", "slot": slot }]),
            json!({
                "t_table": mapping("t_address", "t_uint256"),
                "t_address": scalar("address", 20),
                "t_uint256": scalar("uint", 32),
            }),
        );
        set.at(ACCOUNT, 0).unwrap().clone()
    };
    let assign =
        |set: LayoutSet, idx: u32, layout: Layout| set.assign(ACCOUNT, idx, layout, []).unwrap();
    let later = assign(LayoutSet::empty(), 2, table("after", "6000"));
    let both = assign(later.clone(), 0, table("before", "5000"));
    let place = |layouts: &LayoutSet, path: &SlotPath| {
        let stream = run(&input, layouts, &HintSet::default());
        storage(&stream, path.eval()).path.clone()
    };
    assert_eq!(place(&LayoutSet::empty(), &second), None);
    assert_eq!(place(&later, &second), Some(second.clone()));
    assert_eq!(place(&both, &second), Some(second.clone()));
    assert_eq!(place(&both, &first), Some(first.clone()));
}

/// Places by block access index, account and slot, `None` for a write with
/// none.
fn places(stream: &FactStream) -> Vec<(u32, Address, U256, Option<&SlotPath>)> {
    stream
        .facts
        .iter()
        .filter_map(|fact| {
            let storage = fact.storage()?;
            Some((
                fact.at.idx,
                fact.account,
                storage.slot,
                storage.path.as_ref(),
            ))
        })
        .collect()
}

/// P7: a hint is an answer for its own slot and nothing else. Whichever
/// placed writes are given as hints, every write keeps the place the bare
/// stream gives it.
#[test]
fn a_hint_never_changes_the_place_of_another_write() {
    for name in BLOCKS {
        let input = block(name).input();
        let bare = run(&input, &LayoutSet::empty(), &HintSet::default());
        let known: Vec<KeyHint> = bare
            .facts
            .iter()
            .filter_map(|fact| fact.storage())
            .filter_map(|storage| KeyHint::new(storage.slot, storage.path.clone()?).ok())
            .collect();
        for (every, from) in [(1, 0), (2, 0), (2, 1), (3, 1), (7, 3), (31, 5)] {
            let hints = known.iter().skip(from).step_by(every).cloned().collect();
            let hinted = run(&input, &LayoutSet::empty(), &HintSet::new(hints));
            assert_eq!(
                places(&hinted),
                places(&bare),
                "{name}: every {every} from {from}"
            );
        }
    }
}

/// A layout may place more of its own account's writes. Every other write
/// keeps its place, and no write loses one.
#[test]
fn a_layout_never_takes_the_place_of_a_write() {
    for (name, files) in [
        (SEPOLIA_GETH, &[BONDING_CURVE][..]),
        (SEPOLIA_GETH, &[TEST_DOLLAR][..]),
        (SEPOLIA_GETH, &[BONDING_CURVE, TEST_DOLLAR][..]),
        (MAINNET_RETH, &[USDC][..]),
    ] {
        let input = block(name).input();
        let layouts = layouts(files, &input);
        let bare = run(&input, &LayoutSet::empty(), &HintSet::default());
        let named = run(&input, &layouts, &HintSet::default());
        for (was, is) in places(&bare).into_iter().zip(places(&named)) {
            let (idx, account, slot, place) = was;
            if layouts.at(account, idx).is_none() {
                assert_eq!(was, is, "{name}");
            } else {
                assert_eq!((idx, account, slot), (is.0, is.1, is.2));
                assert!(
                    place.is_none() || is.3.is_some(),
                    "{name}: {slot:#x} lost its place"
                );
            }
        }
    }
}

/// The Stream hashes of format 1. They are what this format promises: a
/// changed hash means changed bytes, and those take a new format number.
#[test]
fn format_1_gives_the_recorded_blocks_these_stream_hashes() {
    for (name, files, expected) in [
        (
            HOODI_GETH,
            &[][..],
            b256!("4243519c0b353e0ce8445455bc0732fa64b9de4cabb6ca27be0a845b2e2709e5"),
        ),
        (
            SEPOLIA_GETH,
            &[][..],
            b256!("0838b9c1704a807a0537cba76843c8bf5b930a3472ee1eb3ba10d28392cda291"),
        ),
        (
            MAINNET_RETH,
            &[][..],
            b256!("576b7414842315b1a6bd354f29c4c83823b2e1150c2a3166c4a1e60c2b2d9386"),
        ),
        (
            SEPOLIA_GETH,
            &[BONDING_CURVE, TEST_DOLLAR][..],
            b256!("8a35d1e033a9410d59ac103257e4ad0206f25e7696fc348234750064b6fc7f00"),
        ),
        (
            MAINNET_RETH,
            &[USDC][..],
            b256!("626b150730e68cd91e0695bbacd90af4ca0bf68d71a14478175c3e80872ffdb3"),
        ),
    ] {
        let input = block(name).input();
        let stream = run(&input, &layouts(files, &input), &HintSet::default());
        assert_eq!(stream.hash(), expected, "{name} {files:?}");
    }
}
