//! Hints from what an EVM hashed while it ran: each written slot gets the
//! place its own preimages lead to, and nothing else gets one.

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_primitives::{Address, Bytes, U256, address, b256, keccak256};
use ethm_core::{BlockInput, ChangeList, HintSet, KeyOrigin, LayoutSet, Prestate, TxView, decode};
use ethm_eip8317::{BytesKeyEnc, HashOrder::*, SlotPath};

const ACCOUNT: Address = address!("00000000000000000000000000000000000000aa");

fn writing(slots: &[U256]) -> BlockInput {
    let mut changes = AccountChanges::new(ACCOUNT);
    changes.storage_changes = slots
        .iter()
        .map(|slot| {
            let change = StorageChange::new(BlockAccessIndex(1), U256::from(1));
            SlotChanges::new(*slot, vec![change])
        })
        .collect();
    let list = ChangeList::unverified(&alloy_rlp::encode(vec![changes])).unwrap();
    BlockInput::simulated(1, list, vec![TxView::default()])
}

/// The words of one `KECCAK256` input, and what it hashes to.
fn hashed(words: &[U256]) -> (Bytes, U256) {
    let bytes: Vec<u8> = words
        .iter()
        .flat_map(|word| word.to_be_bytes::<32>())
        .collect();
    let hash = keccak256(&bytes);
    (bytes.into(), U256::from_be_bytes(hash.0))
}

fn places(slots: &[U256], preimages: &[Bytes]) -> Vec<Option<SlotPath>> {
    let input = writing(slots);
    let hints = HintSet::from_preimages(&input, preimages);
    slots
        .iter()
        .map(|slot| hints.path(*slot).cloned())
        .collect()
}

fn number(n: u64) -> U256 {
    U256::from(n)
}

/// A user no transaction shows, as a mapping key.
fn user() -> U256 {
    U256::from_be_slice(&[0x5a; 20])
}

/// `orders[user][7].fills[2]`: two mapping levels, a struct member and an
/// element of an array.
#[test]
fn a_nested_place_is_followed_back_to_its_fixed_slot() {
    let (outer, orders) = hashed(&[user(), number(3)]);
    let (inner, order) = hashed(&[number(7), orders]);
    let (array, fills) = hashed(&[order + number(4)]);
    let slot = fills + number(2);
    let expected = SlotPath::slot(number(3))
        .word_key(user(), KeySlot)
        .word_key(number(7), KeySlot)
        .plus(number(4))
        .deref()
        .plus(number(2));

    let (unrelated, _) = hashed(&[number(1), number(2)]);
    let all = [array, unrelated, outer, inner];
    assert_eq!(places(&[slot], &all), [Some(expected.clone())]);
    // Order does not matter, and neither does one that is given twice.
    let mut again: Vec<Bytes> = all.iter().rev().cloned().collect();
    again.push(all[0].clone());
    assert_eq!(places(&[slot], &again), [Some(expected.clone())]);

    // A Fact says that its place was supplied.
    let input = writing(&[slot]);
    let hints = HintSet::from_preimages(&input, &all);
    let stream = decode(&input, &LayoutSet::empty(), &hints, &Prestate::empty());
    let storage = stream.facts[0].storage().unwrap();
    assert_eq!(storage.path.as_ref(), Some(&expected));
    assert_eq!(storage.key_origin, KeyOrigin::Supplied);
}

#[test]
fn a_mapping_is_read_in_the_order_its_compiler_hashes() {
    // Vyper hashes the slot first.
    let (vyper, slot) = hashed(&[number(5), user()]);
    let expected = SlotPath::slot(number(5)).word_key(user(), SlotKey);
    assert_eq!(places(&[slot], &[vyper]), [Some(expected)]);

    // The ERC-7201 namespace of OpenZeppelin's ERC-721, with a token id for a
    // key: the last word is a large number and still the slot.
    let namespace = U256::from_be_bytes(
        b256!("80bb2b638cc20bc4d0a60d66940f3ab4a00c1d7b313497ca82fb0b4ab0079300").0,
    );
    let (owners, slot) = hashed(&[number(12), namespace + number(2)]);
    let expected = SlotPath::slot(namespace + number(2)).word_key(number(12), KeySlot);
    assert_eq!(places(&[slot], &[owners]), [Some(expected)]);

    // A string key is hashed as it is, in front of the slot.
    let bytes = [&b"ethm"[..], &number(6).to_be_bytes::<32>()].concat();
    let slot = U256::from_be_bytes(keccak256(&bytes).0);
    let expected = SlotPath::slot(number(6)).bytes_key(b"ethm", BytesKeyEnc::Raw, KeySlot);
    assert_eq!(places(&[slot], &[bytes.into()]), [Some(expected)]);
}

#[test]
fn preimages_that_lead_nowhere_place_nothing() {
    let (preimage, slot) = hashed(&[user(), number(3)]);
    let far = slot + number(1 << 24);
    let mut wrong = preimage.to_vec();
    wrong[63] ^= 1;
    let short = Bytes::from_static(b"Transfer(address)");
    // A fixed slot, one that is too far after the hash, and one before it.
    let slots = [number(3), far, slot - number(1)];
    assert_eq!(places(&slots, &[preimage]), [None, None, None]);
    assert_eq!(places(&[slot], &[wrong.into(), short]), [None]);
    assert_eq!(places(&[slot], &[]), [None]);
}
