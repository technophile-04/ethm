//! P3: every canonical value survives a round trip byte for byte, and bytes
//! that are not the one encoding of a value are refused.

mod common;

use alloy_primitives::{Address, B256, U256, address, hex};
use common::{BLOCKS, BONDING_CURVE, HOODI_GETH, SEPOLIA_GETH, TEST_DOLLAR, block, layouts};
use ethm_core::{
    CanonError, Coord, Fact, FactKind, FactStream, HintSet, KeyHint, KeyOrigin, LayoutSet, Naming,
    Prestate, StorageFact, StreamHeader, ValueGrade, Verdict,
    canon::{decode_coord, decode_path, encode_coord, encode_path},
    decode,
};
use ethm_eip8317::{
    BytesKeyEnc, Erc1967Role, HashOrder, LayoutId, NameGrade, NameGrades, NamedValue, Root,
    SlotPath, ValueKind,
};

fn stream(name: &str, layout_files: &[&str]) -> FactStream {
    let input = block(name).input();
    decode(
        &input,
        &layouts(layout_files, &input),
        &HintSet::default(),
        &Prestate::empty(),
    )
}

fn paths() -> Vec<SlotPath> {
    let holder =
        U256::from_be_slice(address!("9aae10b8d4a80185052827062d20d82e400dfc51").as_slice());
    vec![
        SlotPath::slot(U256::ZERO),
        SlotPath::slot(U256::from(9)).word_key(holder, HashOrder::KeySlot),
        SlotPath::slot(U256::from(3))
            .word_key(holder, HashOrder::SlotKey)
            .plus(U256::from(2)),
        SlotPath::slot(U256::from(8))
            .deref()
            .plus(U256::from(355_047)),
        SlotPath::slot(U256::from(1)).bytes_key(b"a name", BytesKeyEnc::Raw, HashOrder::KeySlot),
        SlotPath::slot(U256::from(1)).bytes_key(b"a name", BytesKeyEnc::Hashed, HashOrder::SlotKey),
        SlotPath::at(Root::Erc1967(Erc1967Role::Implementation)),
        SlotPath::at(Root::Erc1967(Erc1967Role::Beacon)),
        SlotPath::at(Root::Erc7201("example.main".into())).plus(U256::from(1)),
        SlotPath::at(Root::Keccak("org.zeppelinos.proxy.admin".into())),
    ]
}

#[test]
fn every_canonical_value_round_trips_byte_for_byte() {
    let at = Coord {
        chain_id: 1,
        block_number: 26_743_249,
        block_hash: B256::repeat_byte(0x14),
        idx: 7,
    };
    assert_eq!(decode_coord(&encode_coord(&at)), Ok(at));

    let mut hints = Vec::new();
    for path in paths() {
        let bytes = encode_path(&path);
        assert_eq!(decode_path(&bytes).as_ref(), Ok(&path));
        if let Ok(hint) = KeyHint::new(path.eval(), path) {
            assert_eq!(KeyHint::decode(&hint.encode()).as_ref(), Ok(&hint));
            hints.push(hint);
        }
    }
    let set = HintSet::new(hints);
    assert_eq!(HintSet::decode(&set.encode()).as_ref(), Ok(&set));

    for name in BLOCKS {
        for files in [&[][..], &[BONDING_CURVE, TEST_DOLLAR][..]] {
            let stream = stream(name, files);
            for fact in &stream.facts {
                let bytes = fact.encode();
                assert_eq!(Fact::decode(&bytes).as_ref(), Ok(fact));
            }
            let bytes = stream.encode();
            let back = FactStream::decode(&bytes).unwrap();
            assert_eq!(
                (&back.header, &back.facts),
                (&stream.header, &stream.facts),
                "{name}"
            );
            assert_eq!(back.encode(), bytes, "{name}");
            assert_eq!(back.hash(), stream.hash(), "{name}");
        }
    }
}

/// A decoder is canonical when bytes it accepts are exactly the bytes the
/// value encodes to. So every changed byte must either be refused or decode
/// to a value that encodes back to the changed bytes.
fn refuses_or_round_trips<T>(
    what: &str,
    bytes: &[u8],
    decode: impl Fn(&[u8]) -> Result<T, CanonError>,
    encode: impl Fn(&T) -> Vec<u8>,
) {
    for position in 0..bytes.len() {
        for change in [1u8, 0x80, 0xff] {
            let mut changed = bytes.to_vec();
            changed[position] ^= change;
            if let Ok(value) = decode(&changed) {
                assert_eq!(
                    encode(&value),
                    changed,
                    "{what}: byte {position} changed by {change:#x} decoded to a value with another encoding"
                );
            }
        }
        // Cut short, and with a byte after the end.
        assert!(
            decode(&bytes[..position]).is_err(),
            "{what}: cut at {position} was accepted"
        );
    }
    let mut longer = bytes.to_vec();
    longer.push(0);
    assert!(
        decode(&longer).is_err(),
        "{what}: a trailing byte was accepted"
    );
}

#[test]
fn bytes_that_are_not_the_one_encoding_of_a_value_are_refused() {
    let at = Coord {
        chain_id: 1,
        block_number: 26_743_249,
        block_hash: B256::repeat_byte(0x14),
        idx: 7,
    };
    refuses_or_round_trips("coord", &encode_coord(&at), decode_coord, encode_coord);
    for path in paths() {
        refuses_or_round_trips("path", &encode_path(&path), decode_path, encode_path);
        if let Ok(hint) = KeyHint::new(path.eval(), path) {
            refuses_or_round_trips("hint", &hint.encode(), KeyHint::decode, KeyHint::encode);
        }
    }

    // Facts of every shape: bare ones, and named ones with packed values.
    let hoodi = stream(HOODI_GETH, &[]);
    let sepolia = stream(SEPOLIA_GETH, &[BONDING_CURVE, TEST_DOLLAR]);
    let named = sepolia
        .facts
        .iter()
        .filter(|fact| {
            fact.storage()
                .is_some_and(|storage| storage.naming.is_some())
        })
        .step_by(40);
    let other = sepolia
        .facts
        .iter()
        .filter(|fact| fact.storage().is_none())
        .step_by(60);
    for fact in hoodi.facts.iter().chain(named).chain(other) {
        refuses_or_round_trips("fact", &fact.encode(), Fact::decode, Fact::encode);
    }
    refuses_or_round_trips(
        "stream",
        &hoodi.encode(),
        FactStream::decode,
        FactStream::encode,
    );
}

#[test]
fn an_integer_or_a_length_spelled_the_long_way_is_refused() {
    let at = Coord {
        chain_id: 1,
        block_number: 26_743_249,
        block_hash: B256::repeat_byte(0x14),
        idx: 7,
    };
    let canonical = encode_coord(&at);
    // A short list: one header byte, then chain id 1 as the byte 0x01.
    assert_eq!(canonical[0], 0xc0 + (canonical.len() - 1) as u8);
    assert_eq!(canonical[1], 0x01);
    let rest = &canonical[2..];

    // Chain id 1 as a one-byte string.
    let mut wrapped = vec![0xc0 + canonical.len() as u8, 0x81, 0x01];
    wrapped.extend_from_slice(rest);
    assert!(matches!(decode_coord(&wrapped), Err(CanonError::Rlp(_))));

    // Chain id 1 with a leading zero byte.
    let mut padded = vec![0xc0 + canonical.len() as u8 + 1, 0x82, 0x00, 0x01];
    padded.extend_from_slice(rest);
    assert!(matches!(decode_coord(&padded), Err(CanonError::Rlp(_))));

    // The same payload under a long-form list header.
    let mut long = vec![0xf8, (canonical.len() - 1) as u8];
    long.extend_from_slice(&canonical[1..]);
    assert!(matches!(decode_coord(&long), Err(CanonError::Rlp(_))));
}

#[test]
fn a_path_that_is_not_in_normal_form_is_refused() {
    let path = SlotPath::slot(U256::from(3))
        .word_key(U256::from(7), HashOrder::KeySlot)
        .plus(U256::from(1));
    let bytes = encode_path(&path);
    // The last step is `Add(1)`: tag 2, then the offset.
    assert!(bytes.ends_with(&[0xc2, 0x02, 0x01]));
    let end = bytes.len() - 1;

    // `Add(0)` moves nowhere, so it is never written.
    let mut zero = bytes.clone();
    zero[end] = 0x80;
    assert!(matches!(decode_path(&zero), Err(CanonError::Form(_))));

    // A step tag nobody defined.
    let mut unknown = bytes.clone();
    unknown[end - 1] = 0x09;
    assert!(matches!(decode_path(&unknown), Err(CanonError::Form(_))));
}

#[test]
fn a_stream_out_of_order_or_with_wrong_counts_is_refused() {
    let stream = stream(SEPOLIA_GETH, &[]);
    assert!(FactStream::decode(&stream.encode()).is_ok());

    let mut swapped = stream.clone();
    swapped.facts.swap(0, 1);
    assert!(matches!(
        FactStream::decode(&swapped.encode()),
        Err(CanonError::Form(_))
    ));

    let mut repeated = stream.clone();
    repeated.facts.insert(0, stream.facts[0].clone());
    assert!(matches!(
        FactStream::decode(&repeated.encode()),
        Err(CanonError::Form(_))
    ));

    let mut fewer = stream.clone();
    fewer.header.coverage.dark -= 1;
    assert!(matches!(
        FactStream::decode(&fewer.encode()),
        Err(CanonError::Form(_))
    ));

    let empty = decode(
        &block(HOODI_GETH).input(),
        &LayoutSet::empty(),
        &HintSet::default(),
        &Prestate::empty(),
    );
    assert_ne!(empty.hash(), stream.hash());
}

/// The header says which format its bytes are in, and a reader that knows
/// one format reads no other as if it were that one.
#[test]
fn a_header_of_another_format_is_refused() {
    let stream = stream(SEPOLIA_GETH, &[]);
    let mut header = stream.header.clone();
    assert!(StreamHeader::decode(&header.encode()).is_ok());

    header.format = 999;
    assert_eq!(
        StreamHeader::decode(&header.encode()),
        Err(CanonError::Form("a format this reader does not know"))
    );
    let mut other = stream.clone();
    other.header.format = 999;
    assert!(matches!(
        FactStream::decode(&other.encode()),
        Err(CanonError::Form(_))
    ));
}

/// The checks of a header and the slots of a check are sets, so each has one
/// order and no member twice.
#[test]
fn checks_and_their_slots_out_of_order_or_repeated_are_refused() {
    let header = stream(SEPOLIA_GETH, &[]).header;
    assert!(header.checks.len() > 2);
    let refused = |header: &StreamHeader| {
        matches!(
            StreamHeader::decode(&header.encode()),
            Err(CanonError::Form(_))
        )
    };

    let mut swapped = header.clone();
    swapped.checks.swap(0, 1);
    assert!(refused(&swapped));

    let mut repeated = header.clone();
    repeated.checks.insert(0, header.checks[0].clone());
    assert!(refused(&repeated));

    let at = header
        .checks
        .iter()
        .position(|check| check.verdict == Verdict::Matched && !check.slots.is_empty())
        .unwrap();
    let mut twice = header.clone();
    let slot = twice.checks[at].slots[0];
    twice.checks[at].slots.insert(0, slot);
    assert!(refused(&twice));

    let mut backwards = header.clone();
    backwards.checks[at].slots = vec![U256::from(2), U256::from(1)];
    assert!(refused(&backwards));
}

/// The storage Fact whose bytes [`a_storage_fact_has_the_bytes_the_format_gives_it`]
/// pins: a packed enum in a struct in a mapping, with a prior value.
fn storage_fact(grades: &[NameGrade]) -> Fact {
    let holder = U256::from_be_slice(&[0x22; 20]);
    let path = SlotPath::slot(U256::from(9))
        .word_key(holder, HashOrder::KeySlot)
        .plus(U256::from(1));
    Fact {
        at: Coord {
            chain_id: 1,
            block_number: 26_743_249,
            block_hash: B256::repeat_byte(0x14),
            idx: 7,
        },
        account: Address::repeat_byte(0x11),
        new: U256::from(0x0200),
        old: Some(U256::from(0x0100)),
        value: ValueGrade::Chain,
        kind: FactKind::Storage(StorageFact {
            slot: path.eval(),
            path: Some(path),
            key_origin: KeyOrigin::Committed,
            naming: Some(Naming {
                layout: LayoutId(B256::repeat_byte(0x33)),
                grades: NameGrades::of(grades),
                keys: vec![ValueKind::Address],
                indices: vec![U256::from(7)],
                values: vec![NamedValue {
                    label: vec!["users".into(), "phase".into()],
                    kind: ValueKind::Uint,
                    lo: 8,
                    bits: 8,
                    new: vec![2].into(),
                    old: Some(vec![1].into()),
                    changed: Some(true),
                    valid: true,
                    enum_name: Some("Closed".into()),
                }],
            }),
            unexplained: U256::ZERO,
        }),
    }
}

/// The bytes come from an RLP encoder and a Keccak written for this test in
/// another language, so they hold the format and not this code.
#[test]
fn a_storage_fact_has_the_bytes_the_format_gives_it() {
    let fact = storage_fact(&[NameGrade::Tested, NameGrade::Build]);
    let expected = hex!(
        "f8eee80184019811d1a014141414141414141414141414141414141414141414141414141414
         1414141407941111111111111111111111111111111111111111820200c3820100c180f8a580
         a03d7fc000e3f5fa268818a8a2c201da9ba83d04d1d8c60bde02e1e461f3fe95c0efeec28009
         eae680a00000000000000000000000002222222222222222222222222222222222222222c180
         c180c20201c101f84ef84ca03333333333333333333333333333333333333333333333333333
         333333333333c4c102c104c2c102c107e0dfcc857573657273857068617365c180080802c101
         c10101c786436c6f73656480"
    );
    assert_eq!(fact.encode(), expected);
    assert_eq!(Fact::decode(&expected), Ok(fact));
}

/// A path with keys says where they came from, and one without cannot. The
/// two spellings of one Fact would be two sets of bytes for one meaning.
#[test]
fn a_key_origin_its_path_cannot_have_is_refused() {
    let refused = |change: &dyn Fn(&mut StorageFact)| {
        let mut fact = storage_fact(&[]);
        let FactKind::Storage(storage) = &mut fact.kind else {
            unreachable!()
        };
        change(storage);
        Fact::decode(&fact.encode()) == Err(CanonError::Form("a key origin its path cannot have"))
    };
    assert!(!refused(&|_| ()));
    assert!(!refused(&|storage| storage.key_origin = KeyOrigin::Supplied));
    assert!(refused(&|storage| storage.key_origin = KeyOrigin::None));
    assert!(refused(&|storage| storage.path = None));
    // A fixed position has no key to supply.
    assert!(refused(&|storage| {
        storage.path = Some(SlotPath::slot(U256::from(9)));
    }));
}

/// The tags in the bytes are the format's own numbers. They do not follow
/// the order grades are printed in or the order roles are declared in.
#[test]
fn name_grades_and_roles_keep_the_tags_the_format_gives_them() {
    for (grades, tags) in [
        (&[NameGrade::Build][..], &[0xc2, 0xc1, 0x02][..]),
        (&[NameGrade::Getter][..], &[0xc2, 0xc1, 0x03][..]),
        (&[NameGrade::Tested][..], &[0xc2, 0xc1, 0x04][..]),
        (
            &[NameGrade::Tested, NameGrade::Build][..],
            &[0xc4, 0xc1, 0x02, 0xc1, 0x04][..],
        ),
    ] {
        let fact = storage_fact(grades);
        let bytes = fact.encode();
        // The grades follow the layout's 32 bytes.
        let layout = bytes
            .windows(32)
            .position(|window| window == [0x33; 32])
            .unwrap();
        assert!(bytes[layout + 32..].starts_with(tags));
        assert_eq!(Fact::decode(&bytes), Ok(fact));
    }

    for (role, tag) in [
        (Erc1967Role::Implementation, 0x80),
        (Erc1967Role::Admin, 0x01),
        (Erc1967Role::Beacon, 0x02),
    ] {
        let bytes = encode_path(&SlotPath::at(Root::Erc1967(role)));
        // [[1, role], []]
        assert_eq!(bytes, [0xc4, 0xc2, 0x01, tag, 0xc0]);
    }
    assert_eq!(
        decode_path(&[0xc4, 0xc2, 0x01, 0x03, 0xc0]),
        Err(CanonError::Form("an unknown ERC-1967 role"))
    );
}
