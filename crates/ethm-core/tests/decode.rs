//! `decode` on recorded blocks: one Fact per Change List entry, the same
//! bytes every time, places that hash to their slots, names with the grade
//! their evidence earned, and counts that add up.

mod common;

use std::collections::BTreeSet;

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_primitives::{Address, B256, Bytes, U256, address, b256, keccak256};
use common::{
    BLOCKS, BONDING_CURVE, MAINNET_RETH, SEPOLIA_GETH, TEST_DOLLAR, USDC, block, layouts,
};
use ethm_core::{
    BlockInput, ChangeList, Class, Coverage, Event, Fact, FactStream, HintError, HintSet, KeyHint,
    KeyOrigin, LayoutSet, Prestate, Subject, TrustGrade, TxView, ValueGrade, Verdict, decode,
    verify::Log,
};
use ethm_eip8317::{ContradictionKind, HashOrder, SlotPath};

const SHIFTED: &str = "mutants/layouts/sepolia-bonding-curve-shifted-offset.json";

fn bare(input: &BlockInput) -> FactStream {
    decode(
        input,
        &LayoutSet::empty(),
        &HintSet::default(),
        &Prestate::empty(),
    )
}

fn with(input: &BlockInput, names: &[&str]) -> FactStream {
    decode(
        input,
        &layouts(names, input),
        &HintSet::default(),
        &Prestate::empty(),
    )
}

/// A block that never ran: `changes` as its Change List and `txs` as what a
/// key search may read.
fn simulated(changes: Vec<AccountChanges>, txs: Vec<TxView>) -> BlockInput {
    let mut rlp = Vec::new();
    alloy_rlp::encode_list(&changes, &mut rlp);
    BlockInput::simulated(1, ChangeList::unverified(&rlp).unwrap(), txs)
}

fn writes(account: Address, slots: &[(U256, U256)]) -> AccountChanges {
    AccountChanges {
        address: account,
        storage_changes: slots
            .iter()
            .map(|(slot, value)| SlotChanges {
                slot: *slot,
                changes: vec![StorageChange {
                    block_access_index: BlockAccessIndex(1),
                    new_value: *value,
                }],
            })
            .collect(),
        ..Default::default()
    }
}

fn storage(stream: &FactStream, account: Address, slot: U256) -> &Fact {
    stream
        .facts
        .iter()
        .find(|fact| fact.account == account && fact.subject == Subject::Storage(slot))
        .unwrap()
}

/// P1: Facts and Change List entries are one to one.
#[test]
fn every_change_list_entry_becomes_exactly_one_fact() {
    for name in BLOCKS {
        let input = block(name).input();
        let stream = bare(&input);

        let mut entries: Vec<(u64, Address, u8, U256)> = Vec::new();
        for account in input.change_list().accounts() {
            for slot in &account.storage_changes {
                for change in &slot.changes {
                    entries.push((change.block_access_index.0, account.address, 0, slot.slot));
                }
            }
            let other = |idx: u64, tag: u8| (idx, account.address, tag, U256::ZERO);
            entries.extend(
                account
                    .balance_changes
                    .iter()
                    .map(|c| other(c.block_access_index.0, 1)),
            );
            entries.extend(
                account
                    .nonce_changes
                    .iter()
                    .map(|c| other(c.block_access_index.0, 2)),
            );
            entries.extend(
                account
                    .code_changes
                    .iter()
                    .map(|c| other(c.block_access_index.0, 3)),
            );
        }
        entries.sort();
        let facts: Vec<(u64, Address, u8, U256)> = stream
            .facts
            .iter()
            .map(|fact| {
                let slot = match fact.subject {
                    Subject::Storage(slot) => slot,
                    _ => U256::ZERO,
                };
                (
                    u64::from(fact.at.idx),
                    fact.account,
                    fact.subject.tag(),
                    slot,
                )
            })
            .collect();

        assert_eq!(facts, entries, "{name}");
    }
}

/// P2: the same inputs give the same bytes.
#[test]
fn the_same_inputs_give_the_same_bytes() {
    for name in BLOCKS {
        let input = block(name).input();
        let (first, second) = (bare(&input), bare(&input));
        assert_eq!(first.encode(), second.encode(), "{name}");
        assert_eq!(first.hash(), second.hash(), "{name}");
    }
    let input = block(SEPOLIA_GETH).input();
    let named = [BONDING_CURVE, TEST_DOLLAR];
    assert_eq!(with(&input, &named).encode(), with(&input, &named).encode());
    // Other layouts are another stream.
    assert_ne!(with(&input, &named).hash(), bare(&input).hash());
}

/// P12, at the stream: the header counts are the Facts by class.
#[test]
fn the_header_counts_are_the_facts_by_class() {
    for name in BLOCKS {
        let input = block(name).input();
        for stream in [
            bare(&input),
            with(&input, &[BONDING_CURVE, TEST_DOLLAR, USDC]),
        ] {
            let coverage = stream.header.coverage;
            assert_eq!(coverage, Coverage::of(&stream.facts), "{name}");
            assert_eq!(
                coverage.writes,
                coverage.named + coverage.located + coverage.dark
            );
            let dark = stream
                .facts
                .iter()
                .filter(|fact| fact.tokens().contains(&TrustGrade::Dark))
                .count();
            assert_eq!(dark as u64, coverage.dark, "{name}");
        }
    }
}

#[test]
fn a_usdc_transfer_is_placed_at_the_slots_its_keys_hash_to() {
    // Mainnet transaction 0 is `transferFrom(0x9aae…, 0x55fe…)` on USDC. The
    // three slots are `cast index` of the holders at positions 9 and 10.
    let usdc = address!("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
    let owner =
        U256::from_be_slice(address!("9aae10b8d4a80185052827062d20d82e400dfc51").as_slice());
    let spender =
        U256::from_be_slice(address!("55fe002aeff02f77364de339a1292923a15844b8").as_slice());
    let slot = |hash: B256| U256::from_be_bytes(hash.0);
    let stream = bare(&block(MAINNET_RETH).input());

    let expected = [
        (
            slot(b256!(
                "7b818e6af3f4c05db3cda2344d4848f179a659f3fc0e25742c7de0e100d16331"
            )),
            SlotPath::slot(U256::from(9)).word_key(owner, HashOrder::KeySlot),
        ),
        (
            slot(b256!(
                "57d18af793d7300c4ba46d192ec7aa095070dde6c52c687c6d0d92fb8532b305"
            )),
            SlotPath::slot(U256::from(9)).word_key(spender, HashOrder::KeySlot),
        ),
        (
            slot(b256!(
                "40e1c980f98fed345c77b7b48262235cb7cc8e3bcb58d178b2142bbff9fa9e4d"
            )),
            SlotPath::slot(U256::from(10))
                .word_key(owner, HashOrder::KeySlot)
                .word_key(spender, HashOrder::KeySlot),
        ),
    ];
    for (slot, path) in expected {
        let fact = storage(&stream, usdc, slot);
        assert_eq!(fact.at.idx, 1);
        assert_eq!(fact.path.as_ref(), Some(&path));
        assert_eq!(fact.class(), Some(Class::Located));
        assert_eq!(fact.grades.key_origin, KeyOrigin::Committed);
        // Before the fork the value is not committed, so no `chain`.
        assert_eq!(fact.tokens(), [TrustGrade::Hash]);
    }
}

#[test]
fn a_layout_from_an_exact_build_names_a_write_with_three_grades() {
    let input = block(SEPOLIA_GETH).input();
    let stream = with(&input, &[BONDING_CURVE, TEST_DOLLAR]);
    let dollar = address!("4eef93356089c7997528b764cbd937416c259d61");

    let balances: Vec<&Fact> = stream
        .facts
        .iter()
        .filter(|fact| fact.account == dollar)
        .filter(|fact| {
            fact.naming
                .as_ref()
                .is_some_and(|naming| naming.entry == "_balances")
        })
        .collect();
    assert!(!balances.is_empty());
    for fact in balances {
        assert_eq!(fact.class(), Some(Class::Named));
        assert_eq!(
            fact.tokens(),
            [TrustGrade::Chain, TrustGrade::Hash, TrustGrade::Build]
        );
        assert!(fact.unexplained.is_zero());
    }
    assert!(stream.contradictions.is_empty());
    assert!(stream.header.coverage.named > 400);
}

#[test]
fn a_layout_with_no_proven_build_places_values_and_earns_no_name_grade() {
    // Sourcify holds a partial match for USDC's implementation, and only an
    // exact match earns `build`.
    let input = block(MAINNET_RETH).input();
    let stream = with(&input, &[USDC]);
    let usdc = address!("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");

    let named: Vec<&Fact> = stream
        .facts
        .iter()
        .filter(|fact| fact.account == usdc && fact.naming.is_some())
        .collect();
    assert!(!named.is_empty());
    for fact in named {
        assert!(fact.grades.name.is_empty());
        // A hashed place stays located. A fixed slot with no proven name is
        // dark, layout or not.
        let hashed = fact.path.as_ref().is_some_and(|path| path.has_hash_step());
        let expected = if hashed { Class::Located } else { Class::Dark };
        assert_eq!(fact.class(), Some(expected));
    }
    assert_eq!(stream.header.coverage.named, 0);
}

/// P7: taking a layout away never adds a grade.
#[test]
fn removing_a_layout_never_adds_a_grade() {
    let input = block(SEPOLIA_GETH).input();
    let full = with(&input, &[BONDING_CURVE, TEST_DOLLAR]);
    for fewer in [with(&input, &[TEST_DOLLAR]), bare(&input)] {
        assert_eq!(full.facts.len(), fewer.facts.len());
        for (more, less) in full.facts.iter().zip(&fewer.facts) {
            assert_eq!(
                (more.at, more.account, more.subject),
                (less.at, less.account, less.subject)
            );
            let kept: BTreeSet<TrustGrade> = more.tokens().into_iter().collect();
            for grade in less.tokens() {
                assert!(
                    kept.contains(&grade) || grade == TrustGrade::Dark,
                    "{grade:?} appeared on {:?} when a layout was removed",
                    less.subject
                );
            }
            assert!(less.class() >= more.class());
        }
        assert!(fewer.header.coverage.named <= full.header.coverage.named);
        assert!(fewer.header.coverage.dark >= full.header.coverage.dark);
    }
}

/// P7: one contradiction clears every name grade of the entry.
#[test]
fn a_write_that_contradicts_a_layout_clears_every_name_grade_of_the_entry() {
    let input = block(SEPOLIA_GETH).input();
    let stream = with(&input, &[SHIFTED]);

    assert!(!stream.contradictions.is_empty());
    for (_, contradiction) in &stream.contradictions {
        assert_eq!(contradiction.kind, ContradictionKind::UnexplainedBits);
        assert_eq!(contradiction.entry, "_state");
        // Bytes 20 to 22 of the slot: the block number the true layout names.
        assert_eq!(contradiction.mask, U256::from(12_443_005u64) << 160);
    }
    let state: Vec<&Fact> = stream
        .facts
        .iter()
        .filter(|fact| {
            fact.naming
                .as_ref()
                .is_some_and(|naming| naming.entry == "_state")
        })
        .collect();
    assert!(!state.is_empty());
    for fact in state {
        assert!(fact.grades.name.is_empty());
        assert_ne!(fact.class(), Some(Class::Named));
    }
    // The untouched file keeps its grade on the same writes.
    assert!(with(&input, &[BONDING_CURVE]).contradictions.is_empty());
}

/// P5: a hint is taken only when its path hashes to its slot, and removing
/// it takes the place away again.
#[test]
fn a_hint_places_a_dark_write_only_when_its_path_hashes_to_the_slot() {
    let account = address!("00000000000000000000000000000000000000aa");
    // A key the block shows nowhere.
    let secret = U256::from_be_bytes(keccak256(b"a key no transaction shows").0);
    let path = SlotPath::slot(U256::from(5)).word_key(secret, HashOrder::KeySlot);
    let slot = path.eval();
    let input = simulated(
        vec![writes(account, &[(slot, U256::from(7))])],
        vec![TxView::default()],
    );

    let dark = bare(&input);
    assert_eq!(storage(&dark, account, slot).class(), Some(Class::Dark));
    assert_eq!(storage(&dark, account, slot).path, None);

    let hint = KeyHint::new(slot, path.clone()).unwrap();
    let hinted = decode(
        &input,
        &LayoutSet::empty(),
        &HintSet::new(vec![hint]),
        &Prestate::empty(),
    );
    let fact = storage(&hinted, account, slot);
    assert_eq!(fact.class(), Some(Class::Located));
    assert_eq!(fact.path.as_ref(), Some(&path));
    assert_eq!(fact.grades.key_origin, KeyOrigin::Supplied);
    assert_ne!(hinted.header.hint_set, dark.header.hint_set);

    let other_key =
        SlotPath::slot(U256::from(5)).word_key(secret + U256::from(1), HashOrder::KeySlot);
    assert!(matches!(
        KeyHint::new(slot, other_key),
        Err(HintError::Hash { .. })
    ));
    assert!(matches!(
        KeyHint::new(slot + U256::from(1), path),
        Err(HintError::Hash { .. })
    ));
    assert_eq!(
        KeyHint::new(U256::from(5), SlotPath::slot(U256::from(5))),
        Err(HintError::NoHash)
    );
}

#[test]
fn values_of_a_block_that_never_ran_are_never_chain() {
    let account = address!("00000000000000000000000000000000000000aa");
    let input = simulated(
        vec![writes(account, &[(U256::from(1), U256::from(2))])],
        vec![TxView::default()],
    );
    let stream = bare(&input);

    assert_eq!(input.value(), ValueGrade::Unverified);
    assert!(
        stream
            .facts
            .iter()
            .all(|fact| !fact.tokens().contains(&TrustGrade::Chain))
    );
}

#[test]
fn every_standard_event_of_the_recorded_blocks_matches_a_write() {
    let sepolia = bare(&block(SEPOLIA_GETH).input());
    let checks = &sepolia.header.checks;
    assert_eq!(checks.len(), 126);
    assert!(checks.iter().all(|check| check.verdict == Verdict::Matched));
    // Sepolia runs EIP-7708: ten of the logs are the protocol's own.
    let eth = checks
        .iter()
        .filter(|check| check.event == Event::EthTransfer)
        .count();
    assert_eq!(eth, 10);

    let mainnet = bare(&block(MAINNET_RETH).input());
    assert_eq!(mainnet.header.checks.len(), 104);
    assert!(
        mainnet
            .header
            .checks
            .iter()
            .all(|check| check.verdict == Verdict::Matched)
    );
}

fn transfer(token: Address, from: Address, to: Address) -> Log {
    Log {
        address: token,
        topics: vec![
            keccak256(b"Transfer(address,address,uint256)"),
            from.into_word(),
            to.into_word(),
        ],
        data: Bytes::from(U256::from(5).to_be_bytes::<32>()),
    }
}

#[test]
fn a_transfer_log_whose_holders_were_not_written_is_flagged() {
    let token = address!("00000000000000000000000000000000000000aa");
    let (from, to) = (
        address!("00000000000000000000000000000000000000b1"),
        address!("00000000000000000000000000000000000000b2"),
    );
    let balance = |holder: Address| {
        SlotPath::slot(U256::ZERO)
            .word_key(U256::from_be_slice(holder.as_slice()), HashOrder::KeySlot)
            .eval()
    };
    let tx = || TxView {
        to: Some(token),
        input: Bytes::new(),
        logs: vec![transfer(token, from, to)],
    };

    // Both balances written: matched.
    let honest = simulated(
        vec![writes(
            token,
            &[(balance(from), U256::from(1)), (balance(to), U256::from(9))],
        )],
        vec![tx()],
    );
    assert_eq!(bare(&honest).header.checks[0].verdict, Verdict::Matched);

    // The log says `to` received, and only `from` was written.
    let silent = simulated(
        vec![writes(token, &[(balance(from), U256::from(1))])],
        vec![tx()],
    );
    let checks = bare(&silent).header.checks;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].event, Event::Erc20Transfer);
    assert_eq!(checks[0].verdict, Verdict::LogWithoutWrite);
}

#[test]
fn an_implementation_slot_written_with_no_upgraded_event_is_flagged() {
    let proxy = address!("00000000000000000000000000000000000000aa");
    // The ERC-1967 implementation slot, from the ERC.
    let slot = U256::from_be_bytes(
        b256!("360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc").0,
    );
    let change = || vec![writes(proxy, &[(slot, U256::from(0xbeef))])];
    let upgraded = Log {
        address: proxy,
        topics: vec![
            keccak256(b"Upgraded(address)"),
            B256::left_padding_from(&[0xbe, 0xef]),
        ],
        data: Bytes::new(),
    };

    let silent = bare(&simulated(change(), vec![TxView::default()]));
    assert_eq!(silent.header.checks.len(), 1);
    assert_eq!(silent.header.checks[0].verdict, Verdict::WriteWithoutLog);
    assert_eq!(silent.header.checks[0].event, Event::Upgraded);
    assert_eq!(silent.header.checks[0].slots, [slot]);

    let announced = bare(&simulated(
        change(),
        vec![TxView {
            to: Some(proxy),
            input: Bytes::new(),
            logs: vec![upgraded],
        }],
    ));
    assert_eq!(announced.header.checks.len(), 1);
    assert_eq!(announced.header.checks[0].verdict, Verdict::Matched);
}
