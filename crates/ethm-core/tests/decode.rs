//! `decode` on recorded blocks: one Fact per Change List entry, the same
//! bytes every time, places that hash to their slots, names with the grade
//! their evidence earned, and counts that add up.

mod common;

use std::collections::BTreeSet;

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_primitives::{Address, B256, Bytes, U256, address, b256, keccak256};
use common::{
    BLOCKS, BONDING_CURVE, MAINNET_RETH, SEPOLIA_GETH, TEST_DOLLAR, USDC, block, layout, layouts,
};
use ethm_core::{
    AssignError, BlockInput, ChangeList, Class, Coverage, Event, Fact, FactStream, HintError,
    HintSet, KeyHint, KeyOrigin, LayoutSet, Naming, PlaceGrade, Prestate, TrustGrade, TxView,
    ValueGrade, Verdict, decode, prepare, prepare_for, verify::Log,
};
use ethm_eip8317::{
    ContradictionKind, EnvelopeError, Erc1967Role, Finding, HashOrder, Layout, LayoutEnvelope,
    LayoutPart, NameGrade, NameGrades, Observation, PartRole, Root, Seen, SlotPath,
};
use serde_json::json;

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

/// The slot of a storage write.
fn slot_of(fact: &Fact) -> Option<U256> {
    fact.storage().map(|storage| storage.slot)
}

/// The path of a storage write.
fn path_of(fact: &Fact) -> Option<&SlotPath> {
    fact.storage()?.path.as_ref()
}

/// The names of a storage write.
fn naming_of(fact: &Fact) -> Option<&Naming> {
    fact.storage()?.naming.as_ref()
}

/// The grades of the names of a storage write.
fn name_grades(fact: &Fact) -> NameGrades {
    fact.storage().unwrap().name_grades()
}

/// Whether a write is named, and every name is under the entry `label`.
fn is_entry(fact: &Fact, label: &str) -> bool {
    naming_of(fact).and_then(Naming::entry) == Some(label)
}

fn storage(stream: &FactStream, account: Address, slot: U256) -> &Fact {
    stream
        .facts
        .iter()
        .find(|fact| fact.account == account && slot_of(fact) == Some(slot))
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
                (
                    u64::from(fact.at.idx),
                    fact.account,
                    fact.kind.tag(),
                    slot_of(fact).unwrap_or_default(),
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
        assert_eq!(path_of(fact), Some(&path));
        assert_eq!(fact.class(), Some(Class::Located));
        assert_eq!(fact.storage().unwrap().key_origin, KeyOrigin::Committed);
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
        .filter(|fact| is_entry(fact, "_balances"))
        .collect();
    assert!(!balances.is_empty());
    for fact in balances {
        assert_eq!(fact.class(), Some(Class::Named));
        assert_eq!(
            fact.tokens(),
            [TrustGrade::Chain, TrustGrade::Hash, TrustGrade::Build]
        );
        assert!(fact.storage().unwrap().unexplained.is_zero());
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
        .filter(|fact| fact.account == usdc && naming_of(fact).is_some())
        .collect();
    assert!(!named.is_empty());
    for fact in named {
        assert!(name_grades(fact).is_empty());
        // A hashed place stays located. A fixed slot with no proven name is
        // dark, layout or not.
        let hashed = path_of(fact).is_some_and(|path| path.has_hash_step());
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
                (more.at, more.account, slot_of(more), more.kind.tag()),
                (less.at, less.account, slot_of(less), less.kind.tag())
            );
            let kept: BTreeSet<TrustGrade> = more.tokens().into_iter().collect();
            for grade in less.tokens() {
                assert!(
                    kept.contains(&grade) || grade == TrustGrade::Dark,
                    "{grade:?} appeared on {:?} when a layout was removed",
                    slot_of(less)
                );
            }
            assert!(less.class() >= more.class());
        }
        assert!(fewer.header.coverage.named <= full.header.coverage.named);
        assert!(fewer.header.coverage.dark >= full.header.coverage.dark);
    }
}

/// P7: one contradiction takes the entry out of every Fact. No name of it is
/// left for a reader to print, graded or not: each write it named reads as
/// it does with no layout.
#[test]
fn a_write_that_contradicts_a_layout_takes_the_entry_out_of_every_fact() {
    let input = block(SEPOLIA_GETH).input();
    let stream = with(&input, &[SHIFTED]);
    let truth = with(&input, &[BONDING_CURVE]);

    assert!(!stream.contradictions.is_empty());
    for (_, contradiction) in &stream.contradictions {
        assert_eq!(contradiction.kind, ContradictionKind::UnexplainedBits);
        assert_eq!(contradiction.entry, "_state");
        // Bytes 20 to 22 of the slot: the block number the true layout names.
        assert_eq!(contradiction.mask, U256::from(12_443_005u64) << 160);
    }
    let of_state = |fact: &&Fact| {
        naming_of(fact)
            .is_some_and(|naming| naming.values.iter().any(|value| value.label[0] == "_state"))
    };
    assert_eq!(stream.facts.iter().filter(of_state).count(), 0);

    // Every write the true layout gives to `_state`, contradicted itself or
    // not, is a place and a raw value here.
    let named: Vec<&Fact> = truth.facts.iter().filter(of_state).collect();
    assert!(named.len() > stream.contradictions.len());
    for was in named {
        let slot = slot_of(was);
        let fact = stream
            .facts
            .iter()
            .find(|fact| (fact.at, fact.account, slot_of(fact)) == (was.at, was.account, slot))
            .unwrap();
        assert_eq!(naming_of(fact), None);
        assert!(name_grades(fact).is_empty());
        assert_eq!(fact.class(), Some(Class::Located));
        assert_eq!(path_of(fact).map(SlotPath::eval), slot);
        assert_eq!(fact.storage().unwrap().unexplained, fact.new);
    }
    // The other entries of the same file keep their names and grades.
    assert!(stream.facts.iter().any(|fact| {
        fact.class() == Some(Class::Named) && is_entry(fact, "_protocolFeeAccrued")
    }));
    // The untouched file keeps its grade on the same writes.
    assert!(truth.contradictions.is_empty());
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
    assert_eq!(path_of(storage(&dark, account, slot)), None);

    let hint = KeyHint::new(slot, path.clone()).unwrap();
    let hinted = decode(
        &input,
        &LayoutSet::empty(),
        &HintSet::new(vec![hint]),
        &Prestate::empty(),
    );
    let fact = storage(&hinted, account, slot);
    assert_eq!(fact.class(), Some(Class::Located));
    assert_eq!(path_of(fact), Some(&path));
    assert_eq!(fact.storage().unwrap().key_origin, KeyOrigin::Supplied);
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

fn transfer_of(token: Address, from: Address, to: Address, amount: u64) -> Log {
    Log {
        address: token,
        topics: vec![
            keccak256(b"Transfer(address,address,uint256)"),
            from.into_word(),
            to.into_word(),
        ],
        data: Bytes::from(U256::from(amount).to_be_bytes::<32>()),
    }
}

fn transfer(token: Address, from: Address, to: Address) -> Log {
    transfer_of(token, from, to, 5)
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

/// A transfer of zero costs nothing to log, which is how an address is put
/// into a wallet's history. Code that only logs never goes near a balance,
/// and the check says so. A token that really moves zero still stores each
/// balance back, and the Change List lists those slots as touched.
#[test]
fn a_transfer_of_zero_is_matched_only_when_the_token_touched_the_balances() {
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
        logs: vec![transfer_of(token, from, to, 0)],
    };

    // The token is in the Change List, as every called account is, and it
    // touched no slot at all.
    let forged = simulated(
        vec![AccountChanges {
            address: token,
            ..Default::default()
        }],
        vec![tx()],
    );
    let checks = bare(&forged).header.checks;
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].event, Event::Erc20Transfer);
    assert_eq!(checks[0].verdict, Verdict::LogWithoutWrite);
    assert!(checks[0].slots.is_empty());

    // A token that is not in the Change List at all is the same case.
    let absent = bare(&simulated(Vec::new(), vec![tx()])).header.checks;
    assert_eq!(absent[0].verdict, Verdict::LogWithoutWrite);

    // The real thing: both balances stored back unchanged, so EIP-7928 lists
    // them as read.
    let mut slots = vec![balance(from), balance(to)];
    slots.sort();
    let real = simulated(
        vec![AccountChanges {
            address: token,
            storage_reads: slots.clone(),
            ..Default::default()
        }],
        vec![tx()],
    );
    let checks = bare(&real).header.checks;
    assert_eq!(checks[0].verdict, Verdict::Matched);
    assert_eq!(checks[0].slots, slots);

    // No check is ever matched by nothing.
    for name in BLOCKS {
        for check in bare(&block(name).input()).header.checks {
            let placed = !check.slots.is_empty()
                || matches!(check.event, Event::EthTransfer | Event::Erc721Approval);
            assert!(
                check.verdict != Verdict::Matched || placed,
                "{name}: {check:?}"
            );
        }
    }
}

/// The slots ZeppelinOS proxies used before ERC-1967 are owned in the same
/// way, so a write to one with no event is flagged too.
#[test]
fn a_zeppelinos_proxy_slot_written_with_no_event_is_flagged() {
    let proxy = address!("00000000000000000000000000000000000000aa");
    let legacy = Root::Keccak("org.zeppelinos.proxy.implementation".into()).eval();
    let standard = Root::Erc1967(Erc1967Role::Implementation).eval();
    let admin = Root::Keccak("org.zeppelinos.proxy.admin".into()).eval();

    let silent = bare(&simulated(
        vec![writes(proxy, &[(legacy, U256::from(0xbeef))])],
        vec![TxView::default()],
    ));
    assert_eq!(silent.header.checks.len(), 1);
    assert_eq!(silent.header.checks[0].verdict, Verdict::WriteWithoutLog);
    assert_eq!(silent.header.checks[0].event, Event::Upgraded);
    assert_eq!(silent.header.checks[0].slots, [legacy]);

    // Both implementation slots and the admin slot: one check per event,
    // each with every slot of that event, lowest first.
    let mut all = [
        (legacy, U256::from(1)),
        (standard, U256::from(1)),
        (admin, U256::from(1)),
    ];
    all.sort();
    let stream = bare(&simulated(
        vec![writes(proxy, &all)],
        vec![TxView::default()],
    ));
    let checks = &stream.header.checks;
    assert_eq!(checks.len(), 2);
    assert_eq!(
        (checks[0].event, checks[1].event),
        (Event::Upgraded, Event::AdminChanged)
    );
    let mut implementation = vec![legacy, standard];
    implementation.sort();
    assert_eq!(checks[0].slots, implementation);
    assert_eq!(checks[1].slots, [admin]);
    // And the header that holds them reads back.
    assert_eq!(
        FactStream::decode(&stream.encode()).unwrap().header,
        stream.header
    );
}

/// `keccak256(pad(5) ‖ pad(3))` is key 5 at position 3 in Solidity and key 3
/// at position 5 in Vyper, and the hash cannot say which. With no layout the
/// answer is always Solidity's, whichever key the block shows first.
#[test]
fn with_no_layout_an_ambiguous_hash_is_read_as_solidity_reads_it() {
    let account = address!("00000000000000000000000000000000000000aa");
    let word = |n: u64| U256::from(n).to_be_bytes::<32>();
    let mut bytes = [0u8; 64];
    bytes[..32].copy_from_slice(&word(5));
    bytes[32..].copy_from_slice(&word(3));
    let slot = U256::from_be_bytes(keccak256(bytes).0);
    let solidity = SlotPath::slot(U256::from(3)).word_key(U256::from(5), HashOrder::KeySlot);
    assert_eq!(solidity.eval(), slot);

    for keys in [[3u64, 5], [5, 3]] {
        let mut calldata = vec![0xa9, 0x05, 0x9c, 0xbb];
        for key in keys {
            calldata.extend_from_slice(&word(key));
        }
        let input = simulated(
            vec![writes(account, &[(slot, U256::from(7))])],
            vec![TxView {
                to: Some(account),
                input: calldata.into(),
                logs: Vec::new(),
            }],
        );
        let stream = bare(&input);
        let fact = storage(&stream, account, slot);
        assert_eq!(path_of(fact), Some(&solidity), "keys shown as {keys:?}");
        assert_eq!(fact.storage().unwrap().key_origin, KeyOrigin::Committed);
    }

    // Vyper's order is still found where Solidity's has no reading: a key
    // too large to be a position.
    let holder =
        U256::from_be_slice(address!("9aae10b8d4a80185052827062d20d82e400dfc51").as_slice());
    let vyper = SlotPath::slot(U256::from(2)).word_key(holder, HashOrder::SlotKey);
    let mut calldata = vec![0xa9, 0x05, 0x9c, 0xbb];
    calldata.extend_from_slice(&holder.to_be_bytes::<32>());
    let input = simulated(
        vec![writes(account, &[(vyper.eval(), U256::from(7))])],
        vec![TxView {
            to: Some(account),
            input: calldata.into(),
            logs: Vec::new(),
        }],
    );
    assert_eq!(
        path_of(storage(&bare(&input), account, vyper.eval())),
        Some(&vyper)
    );
}

/// A layout bound to `account` on chain 1 with one entry at the ERC-7201
/// namespace `id`.
fn namespaced(account: Address, id: &str) -> Layout {
    let file = json!({
        "compiler": { "language": "Solidity", "version": "0.8.24" },
        "context": { "deployments": [{ "chainId": 1, "address": account }] },
        "storage": [
            { "label": "vault", "type": "t_uint256",
              "baseSlotDerivation": { "scheme": "erc7201", "namespaceId": id } }
        ],
        "types": {
            "t_uint256": { "encoding": "inplace", "decodeAs": "uint", "label": "uint256", "numberOfBytes": "32" }
        },
    });
    Layout::parse(&serde_json::to_vec(&file).unwrap()).unwrap()
}

/// Code names its namespace base as a `PUSH32` constant. The constant is a
/// number: it says where the search may look and it is no place by itself.
/// So a write at it is dark with no layout, and with a layout it keeps the
/// layout's own root, which says how the base is derived.
#[test]
fn a_constant_in_code_is_never_the_place_of_a_write() {
    let account = address!("00000000000000000000000000000000000000aa");
    // An id the search's own dictionary does not hold.
    let id = "ethm.test.vault";
    let root = SlotPath::at(Root::Erc7201(id.into()));
    let base = root.eval();
    let mut code = vec![0x7f];
    code.extend_from_slice(&base.to_be_bytes::<32>());
    code.push(0x55);
    let prestate = Prestate::empty().with_code(account, code.into());
    let input = simulated(
        vec![writes(account, &[(base, U256::from(7))])],
        vec![TxView::default()],
    );

    // No layout: the code alone places nothing.
    let alone = decode(&input, &LayoutSet::empty(), &HintSet::default(), &prestate);
    let fact = storage(&alone, account, base);
    assert_eq!(path_of(fact), None);
    assert_eq!(fact.storage().unwrap().place(), PlaceGrade::None);
    assert_eq!(fact.class(), Some(Class::Dark));

    // With the layout, with and without the code: the same Fact, placed at
    // the namespace root and never at a bare slot number.
    let layouts = LayoutSet::empty()
        .assign(account, 0, namespaced(account, id), None)
        .unwrap();
    let with_code = decode(&input, &layouts, &HintSet::default(), &prestate);
    let without = decode(&input, &layouts, &HintSet::default(), &Prestate::empty());
    for stream in [&with_code, &without] {
        let fact = storage(stream, account, base);
        assert_eq!(path_of(fact), Some(&root));
        assert_eq!(fact.storage().unwrap().place(), PlaceGrade::Hash);
        assert!(is_entry(fact, "vault"));
        assert_eq!(fact.class(), Some(Class::Located));
    }
    assert_eq!(
        storage(&with_code, account, base),
        storage(&without, account, base)
    );

    // No Fact of any recorded block is placed at a path with no hash unless
    // a layout names it there.
    for name in BLOCKS {
        let input = block(name).input();
        let mut prestate = Prestate::empty();
        for account in input.change_list().accounts() {
            for change in &account.code_changes {
                prestate = prestate.with_code(account.address, change.new_code().clone());
            }
        }
        let stream = decode(&input, &LayoutSet::empty(), &HintSet::default(), &prestate);
        for fact in &stream.facts {
            assert!(
                path_of(fact).is_none_or(SlotPath::has_hash_step),
                "{name}: {:?} at {:?}",
                slot_of(fact),
                path_of(fact)
            );
        }
    }
}

/// One entry of a Change List is one change. A list that states one twice
/// has no single answer to what the slot holds, checked or not.
#[test]
fn a_change_list_that_states_one_change_twice_is_refused() {
    let account = address!("00000000000000000000000000000000000000aa");
    let other = address!("00000000000000000000000000000000000000ab");
    let change = |idx: u64, value: u64| StorageChange {
        block_access_index: BlockAccessIndex(idx),
        new_value: U256::from(value),
    };
    let slot = |slot: u64, changes: Vec<StorageChange>| SlotChanges {
        slot: U256::from(slot),
        changes,
    };
    let list = |accounts: Vec<AccountChanges>| {
        let mut rlp = Vec::new();
        alloy_rlp::encode_list(&accounts, &mut rlp);
        ChangeList::unverified(&rlp)
    };
    let of = |address: Address, storage_changes: Vec<SlotChanges>| AccountChanges {
        address,
        storage_changes,
        ..Default::default()
    };

    assert!(
        list(vec![
            of(
                account,
                vec![
                    slot(1, vec![change(1, 5), change(2, 6)]),
                    slot(2, vec![change(1, 5)])
                ]
            ),
            of(other, vec![slot(1, vec![change(1, 5)])]),
        ])
        .is_ok()
    );

    // The same slot at the same index, with two values.
    assert!(
        list(vec![of(
            account,
            vec![slot(1, vec![change(1, 5), change(1, 6)])]
        )])
        .is_err()
    );
    // The same slot listed twice.
    assert!(
        list(vec![of(
            account,
            vec![slot(1, vec![change(1, 5)]), slot(1, vec![change(2, 6)])]
        )])
        .is_err()
    );
    // The same account listed twice.
    assert!(
        list(vec![
            of(account, vec![slot(1, vec![change(1, 5)])]),
            of(account, vec![slot(2, vec![change(1, 5)])]),
        ])
        .is_err()
    );
    // An index no block has.
    assert!(list(vec![of(account, vec![slot(1, vec![change(u64::MAX, 5)])])]).is_err());
}

/// `needs` lists the old values that would sharpen a block, and a prestate
/// that has them turns a bare new value into a change: the Fact carries the
/// old value, each named value says whether it changed, and the write counts
/// as one that tested the layout.
#[test]
fn old_values_from_a_prestate_turn_new_values_into_changes() {
    let input = block(SEPOLIA_GETH).input();
    let (dollar_layout, _) = layout(TEST_DOLLAR);
    let layouts = layouts(&[TEST_DOLLAR], &input);
    let dollar = address!("4eef93356089c7997528b764cbd937416c259d61");
    let empty = decode(&input, &layouts, &HintSet::default(), &Prestate::empty());

    // Every written slot is asked for, once.
    let hints = HintSet::default();
    let prepared = prepare(&input, &layouts, &hints);
    let wanted = prepared.needs();
    assert!(wanted.slots.is_sorted_by(|a, b| a < b));
    let written: BTreeSet<(Address, U256)> = input
        .change_list()
        .accounts()
        .iter()
        .flat_map(|account| {
            account
                .storage_changes
                .iter()
                .map(|slot| (account.address, slot.slot))
        })
        .collect();
    let asked: BTreeSet<(Address, U256)> = wanted.slots.iter().copied().collect();
    assert!(written.is_subset(&asked));
    // Code only helps to place a write, and the layout placed all of the
    // token's, so its code is not asked for.
    assert!(!wanted.codes.contains(&dollar));
    let unplaced: BTreeSet<Address> = empty
        .facts
        .iter()
        .filter(|fact| {
            slot_of(fact).is_some_and(|slot| slot >= U256::from(1u64 << 32))
                && path_of(fact).is_none()
        })
        .map(|fact| fact.account)
        .collect();
    assert!(!unplaced.is_empty());
    assert_eq!(wanted.codes, unplaced.into_iter().collect::<Vec<_>>());

    // Give every balance the token wrote an old value one below its first
    // new one.
    let balances: Vec<&Fact> = empty
        .facts
        .iter()
        .filter(|fact| fact.account == dollar)
        .filter(|fact| is_entry(fact, "_balances"))
        .collect();
    assert!(balances.len() >= 20);
    let mut prestate = Prestate::empty();
    let mut seeded = BTreeSet::new();
    for fact in &balances {
        let slot = slot_of(fact).unwrap();
        assert!(asked.contains(&(dollar, slot)));
        // Facts are in block order, so the first write to a slot is the one
        // with nothing before it.
        if seeded.insert(slot) {
            assert_eq!(fact.old, None);
            assert_eq!(naming_of(fact).unwrap().values[0].changed, None);
            prestate = prestate.with_slot(dollar, slot, fact.new - U256::from(1));
        }
    }
    // The block that was asked is decoded without searching again, and gives
    // what a search from the start gives.
    let full = prepared.decode(&prestate);
    assert_eq!(full, decode(&input, &layouts, &hints, &prestate));
    assert_ne!(full.header.prestate, empty.header.prestate);
    assert_ne!(full.hash(), empty.hash());

    // Each write of the token as a registry sees it: what the layout says
    // of the slot, and whether the old value was known.
    let observations = |stream: &FactStream| -> Vec<Observation> {
        stream
            .facts
            .iter()
            .filter(|fact| fact.account == dollar && naming_of(fact).is_some())
            .enumerate()
            .map(|(n, fact)| {
                let slot = slot_of(fact).unwrap();
                let located = dollar_layout.locate(slot, path_of(fact));
                let decoded = dollar_layout.decode(&located, fact.new, fact.old);
                let seen = Seen {
                    chain_id: fact.at.chain_id,
                    // One block here stands in for the five a registry
                    // waits for.
                    block: fact.at.block_number + (n as u64 % 5),
                    idx: fact.at.idx,
                    account: dollar,
                    slot,
                };
                Observation::of_write(seen, &located, &decoded, fact.old.is_some())
            })
            .collect()
    };
    let tests = |seen: &[Observation]| {
        seen.iter()
            .filter(|seen| {
                matches!(
                    seen.finding,
                    Finding::Explained {
                        old_known: true,
                        ..
                    }
                )
            })
            .count()
    };
    let fold = |seen: &[Observation]| {
        seen.iter().fold(
            LayoutEnvelope::empty(dollar_layout.id(), B256::ZERO, PartRole::Account),
            LayoutEnvelope::record,
        )
    };

    // Old values are chained through the block: the second write to a slot
    // has the first one's value as its old value.
    let mut last: std::collections::BTreeMap<U256, U256> = Default::default();
    for fact in full.facts.iter().filter(|fact| fact.account == dollar) {
        let (Some(slot), Some(naming)) = (slot_of(fact), naming_of(fact)) else {
            continue;
        };
        if naming.entry() != Some("_balances") {
            continue;
        }
        let old = last
            .insert(slot, fact.new)
            .unwrap_or(fact.new - U256::from(1));
        assert_eq!(fact.old, Some(old));
        let value = &naming.values[0];
        assert_eq!(
            value.old.as_ref().map(|old| U256::from_be_slice(old)),
            Some(old)
        );
        assert_eq!(value.changed, Some(old != fact.new));
        // With an old value the unexplained bits are the changed bits no
        // name explains, and a balance explains its whole slot.
        assert!(fact.storage().unwrap().unexplained.is_zero());
    }
    assert!(full.facts.iter().any(|fact| {
        naming_of(fact).is_some_and(|naming| naming.values[0].changed == Some(true))
    }));

    // Only a write with a known old value counts toward `tested`. With no
    // prestate those are the writes that follow another in the block, and
    // with one they are all of them.
    let (before, after) = (observations(&empty), observations(&full));
    assert_eq!(before.len(), after.len());
    assert!(!seeded.is_empty());
    assert_eq!(tests(&after), tests(&before) + seeded.len());
    let tested = fold(&after);
    assert!(tested.name_grades("_balances").contains(NameGrade::Tested));
    assert!(tested.contradictions().is_empty());

    // And that evidence, assigned with the layout, is what a Fact prints.
    let earned = LayoutSet::empty()
        .assign(dollar, 0, dollar_layout.clone(), Some(tested))
        .unwrap();
    let graded = decode(&input, &earned, &HintSet::default(), &prestate);
    let fact = graded
        .facts
        .iter()
        .find(|fact| is_entry(fact, "_balances"))
        .unwrap();
    assert_eq!(
        fact.tokens(),
        [TrustGrade::Chain, TrustGrade::Hash, TrustGrade::Tested]
    );
}

/// Assigning a layout checks its evidence: an envelope for another file is
/// refused, and so are two envelopes for one file. A joined layout takes one
/// envelope per file it was joined from, and each name is graded by the
/// envelope of its own file.
#[test]
fn a_layout_is_assigned_only_with_evidence_that_is_its_own() {
    let account = address!("00000000000000000000000000000000000000aa");
    let (dollar, dollar_envelope) = layout(TEST_DOLLAR);
    let (_, curve_envelope) = layout(BONDING_CURVE);
    let (dollar_envelope, curve_envelope) = (dollar_envelope.unwrap(), curve_envelope.unwrap());
    let assign = |layout: &Layout, envelopes: Vec<LayoutEnvelope>| {
        LayoutSet::empty().assign(account, 0, layout.clone(), envelopes)
    };

    assert!(assign(&dollar, vec![dollar_envelope.clone()]).is_ok());
    assert!(assign(&dollar, Vec::new()).is_ok());
    assert!(matches!(
        assign(&dollar, vec![curve_envelope.clone()]),
        Err(AssignError::Envelope(EnvelopeError::OtherLayout { .. }))
    ));
    assert_eq!(
        assign(
            &dollar,
            vec![dollar_envelope.clone(), dollar_envelope.clone()]
        )
        .unwrap_err(),
        AssignError::EnvelopeTwice(dollar.id().0)
    );

    // A proxy's own slot joined with a token: the token's evidence grades
    // the token's names and says nothing about the proxy's.
    let proxy = namespaced(account, "ethm.test.vault");
    let token = dollar.clone();
    let joined = Layout::compose(&[
        LayoutPart {
            layout: &proxy,
            role: PartRole::Proxy,
        },
        LayoutPart {
            layout: &token,
            role: PartRole::Implementation,
        },
    ])
    .unwrap();
    let set = assign(&joined, vec![dollar_envelope.clone()]).unwrap();
    assert!(set.envelope(account, 0, token.id()).is_some());
    assert!(set.envelope(account, 0, proxy.id()).is_none());
    assert!(matches!(
        assign(&joined, vec![curve_envelope]),
        Err(AssignError::Envelope(EnvelopeError::OtherLayout { .. }))
    ));
    // Evidence changes the root a stream header pins.
    assert_ne!(set.root(), assign(&joined, Vec::new()).unwrap().root());

    // One write to each part: the token's supply and the proxy's vault.
    let vault = SlotPath::at(Root::Erc7201("ethm.test.vault".into())).eval();
    let supply = token
        .slot_of(&ethm_eip8317::EntryPath::named("_totalSupply"))
        .unwrap()
        .eval();
    let input = simulated(
        vec![writes(account, &{
            let mut slots = [(vault, U256::from(7)), (supply, U256::from(9))];
            slots.sort();
            slots
        })],
        vec![TxView::default()],
    );
    let stream = decode(&input, &set, &HintSet::default(), &Prestate::empty());
    let named = storage(&stream, account, supply);
    assert_eq!(naming_of(named).unwrap().layout, token.id());
    assert!(name_grades(named).contains(NameGrade::Build));
    let ungraded = storage(&stream, account, vault);
    assert_eq!(naming_of(ungraded).unwrap().layout, proxy.id());
    assert!(name_grades(ungraded).is_empty());
}

/// A slot of a packed array holds several elements under one label. The
/// Fact keeps the indices of the lowest one, and each value's own index is
/// counted from there.
#[test]
fn each_element_of_a_packed_array_has_its_own_index() {
    let account = address!("00000000000000000000000000000000000000aa");
    let file = json!({
        "compiler": { "language": "Solidity", "version": "0.8.24" },
        "context": { "deployments": [{ "chainId": 1, "address": account }] },
        "storage": [
            { "label": "owner", "slot": "0", "type": "t_address" },
            { "label": "arr", "slot": "1", "type": "t_array(t_uint64)8" },
            { "label": "grid", "slot": "3", "type": "t_array(t_array(t_uint64)8)2" }
        ],
        "types": {
            "t_address": { "encoding": "inplace", "decodeAs": "address", "label": "address", "numberOfBytes": "20" },
            "t_uint64": { "encoding": "inplace", "decodeAs": "uint", "label": "uint64", "numberOfBytes": "8" },
            "t_array(t_uint64)8": { "encoding": "inplace_array", "value": "t_uint64", "length": 8, "label": "uint64[8]", "numberOfBytes": "64" },
            "t_array(t_array(t_uint64)8)2": { "encoding": "inplace_array", "value": "t_array(t_uint64)8", "length": 2, "label": "uint64[8][2]", "numberOfBytes": "128" }
        },
    });
    let layout = Layout::parse(&serde_json::to_vec(&file).unwrap()).unwrap();
    let layouts = LayoutSet::empty().assign(account, 0, layout, None).unwrap();
    // Elements 4 to 7 of `arr` are 40, 50, 60 and 70, lowest bits first.
    let packed = |values: [u64; 4]| U256::from_limbs(values);
    let input = simulated(
        vec![writes(
            account,
            &[
                (U256::from(2), packed([40, 50, 60, 70])),
                // `grid[1]`, second slot: elements 4 to 7 again.
                (U256::from(6), packed([1, 2, 3, 4])),
            ],
        )],
        vec![TxView::default()],
    );
    let stream = decode(&input, &layouts, &HintSet::default(), &Prestate::empty());

    let naming = naming_of(storage(&stream, account, U256::from(2))).unwrap();
    assert_eq!(naming.entry(), Some("arr"));
    assert_eq!(naming.indices, [U256::from(4)]);
    let read: Vec<(Vec<U256>, U256)> = naming
        .values
        .iter()
        .enumerate()
        .map(|(position, value)| (naming.indices_of(position), U256::from_be_slice(&value.new)))
        .collect();
    assert_eq!(
        read,
        [(4u64, 40u64), (5, 50), (6, 60), (7, 70)]
            .map(|(index, value)| (vec![U256::from(index)], U256::from(value)))
    );

    // Only the innermost index moves.
    let naming = naming_of(storage(&stream, account, U256::from(6))).unwrap();
    assert_eq!(naming.indices, [U256::from(1), U256::from(4)]);
    assert_eq!(naming.indices_of(3), [U256::from(1), U256::from(7)]);
    // A value that is in no array has no index.
    let owner = simulated(
        vec![writes(account, &[(U256::ZERO, U256::from(9))])],
        vec![TxView::default()],
    );
    let stream = decode(&owner, &layouts, &HintSet::default(), &Prestate::empty());
    let naming = naming_of(storage(&stream, account, U256::ZERO)).unwrap();
    assert!(naming.indices_of(0).is_empty());
}

/// One entry `label` of one byte at `slot`, in a file bound to `account`.
fn flagged(account: Address, label: &str, slot: u64) -> Layout {
    let file = json!({
        "compiler": { "language": "Solidity", "version": "0.8.24" },
        "context": { "deployments": [{ "chainId": 1, "address": account }] },
        "storage": [{ "label": label, "type": "t_uint8", "slot": slot.to_string() }],
        "types": {
            "t_uint8": { "encoding": "inplace", "decodeAs": "uint", "label": "uint8", "numberOfBytes": "1" }
        },
    });
    Layout::parse(&serde_json::to_vec(&file).unwrap()).unwrap()
}

/// A layout assigned twice to one account, each time with its own evidence:
/// a write has the grades of the assignment in use at its index.
#[test]
fn a_write_is_graded_by_the_assignment_in_use_at_its_index() {
    let account = address!("00000000000000000000000000000000000000aa");
    let (dollar, envelope) = layout(TEST_DOLLAR);
    let supply = dollar
        .slot_of(&ethm_eip8317::EntryPath::named("_totalSupply"))
        .unwrap()
        .eval();
    let mut changes = writes(account, &[(supply, U256::from(1))]);
    changes.storage_changes[0].changes = (1..=3)
        .map(|idx| StorageChange::new(BlockAccessIndex(idx), U256::from(idx)))
        .collect();
    let input = simulated(vec![changes], vec![TxView::default(); 3]);
    for (first, second) in [(envelope.clone(), None), (None, envelope.clone())] {
        let graded = [first.is_some(), second.is_some(), second.is_some()];
        let layouts = LayoutSet::empty()
            .assign(account, 0, dollar.clone(), first)
            .unwrap()
            .assign(account, 2, dollar.clone(), second)
            .unwrap();
        let stream = decode(&input, &layouts, &HintSet::default(), &Prestate::empty());
        let build: Vec<bool> = stream
            .facts
            .iter()
            .map(|fact| {
                assert!(is_entry(fact, "_totalSupply"));
                name_grades(fact).contains(NameGrade::Build)
            })
            .collect();
        assert_eq!(build, graded);
    }
}

/// A hint may give a slot another path than its layout does. The layout then
/// names the slot at its own position, which nobody supplied, and when the
/// name is taken away the write goes back to the hint's path.
#[test]
fn a_write_named_past_its_hint_goes_back_to_the_hint_when_contradicted() {
    let account = address!("00000000000000000000000000000000000000aa");
    let id = "ethm.test.vault";
    let root = SlotPath::at(Root::Erc7201(id.into()));
    let slot = root.eval();
    // The same slot as an array at the number ERC-7201 hashes, less the byte
    // it clears.
    let number = U256::from_be_bytes(keccak256(id).0) - U256::from(1);
    let array = SlotPath::slot(number).deref();
    let hint = array.clone().plus(slot.wrapping_sub(array.eval()));
    assert_eq!(hint.eval(), slot);
    let hints = HintSet::new(vec![KeyHint::new(slot, hint.clone()).unwrap()]);

    let vault = |bytes: u64| {
        let file = json!({
            "compiler": { "language": "Solidity", "version": "0.8.24" },
            "context": { "deployments": [{ "chainId": 1, "address": account }] },
            "storage": [{ "label": "vault", "type": "t_uint",
                "baseSlotDerivation": { "scheme": "erc7201", "namespaceId": id } }],
            "types": { "t_uint": { "encoding": "inplace", "decodeAs": "uint", "label": "uint",
                "numberOfBytes": bytes.to_string() } },
        });
        let layout = Layout::parse(&serde_json::to_vec(&file).unwrap()).unwrap();
        LayoutSet::empty().assign(account, 0, layout, None).unwrap()
    };
    let input = simulated(
        vec![writes(account, &[(slot, U256::from(0x1ff))])],
        vec![TxView::default()],
    );
    let place = |layouts: &LayoutSet, hints: &HintSet| {
        let stream = decode(&input, layouts, hints, &Prestate::empty());
        let write = storage(&stream, account, slot).storage().unwrap().clone();
        (write.path, write.key_origin, write.naming.is_some())
    };
    let supplied = (Some(hint), KeyOrigin::Supplied, false);
    let own = |named| (Some(root.clone()), KeyOrigin::None, named);
    let none = HintSet::default();
    assert_eq!(place(&LayoutSet::empty(), &hints), supplied);
    assert_eq!(place(&vault(32), &hints), own(true));
    // One byte cannot hold the value, so the name goes. With no hint the
    // layout's own root stays, because it is a hash.
    assert_eq!(place(&vault(1), &hints), supplied);
    assert_eq!(place(&vault(1), &none), own(false));
}

/// Evidence that already holds a contradiction takes the entry away from the
/// first write on, and the stream lists only what its own block showed.
#[test]
fn an_entry_contradicted_before_the_block_names_nothing() {
    let account = address!("00000000000000000000000000000000000000aa");
    let (dollar, envelope) = layout(TEST_DOLLAR);
    let at = |label: &str| {
        dollar
            .slot_of(&ethm_eip8317::EntryPath::named(label))
            .unwrap()
            .eval()
    };
    let (supply, name) = (at("_totalSupply"), at("_name"));
    let mut slots = [(supply, U256::from(9)), (name, U256::ZERO)];
    slots.sort();
    let input = simulated(vec![writes(account, &slots)], vec![TxView::default()]);
    let known = envelope
        .unwrap()
        .record(&Observation::twin(&ethm_eip8317::EntryPath::named(
            "_totalSupply",
        )));
    let layouts = LayoutSet::empty()
        .assign(account, 0, dollar.clone(), Some(known))
        .unwrap();
    let stream = decode(&input, &layouts, &HintSet::default(), &Prestate::empty());
    let write = storage(&stream, account, supply);
    assert_eq!(naming_of(write), None);
    assert_eq!(write.class(), Some(Class::Dark));
    assert_eq!(write.storage().unwrap().unexplained, U256::from(9));
    assert!(is_entry(storage(&stream, account, name), "_name"));
    assert!(stream.contradictions.is_empty());
}

/// Two proxies share one implementation file. What one of them shows wrong
/// about it takes the entry away from both, whether this block shows it or
/// the evidence of either already holds it, and leaves the proxies' own
/// entries alone.
#[test]
fn a_contradiction_reaches_every_account_that_uses_the_file() {
    let first = address!("00000000000000000000000000000000000000aa");
    let second = address!("00000000000000000000000000000000000000bb");
    let shared = flagged(first, "flag", 0);
    let own = [flagged(first, "own_a", 1), flagged(second, "own_b", 1)];
    let joined = own.each_ref().map(|proxy| {
        Layout::compose(&[
            LayoutPart {
                layout: proxy,
                role: PartRole::Proxy,
            },
            LayoutPart {
                layout: &shared,
                role: PartRole::Implementation,
            },
        ])
        .unwrap()
    });
    assert_ne!(joined[0].id(), joined[1].id());
    let assign = |evidence: Option<LayoutEnvelope>| {
        LayoutSet::empty()
            .assign(first, 0, joined[0].clone(), evidence)
            .unwrap()
            .assign(second, 0, joined[1].clone(), None)
            .unwrap()
    };
    let named = |value: u64, layouts: &LayoutSet| {
        let slots = |flag: u64| [(U256::ZERO, U256::from(flag)), (U256::ONE, U256::ONE)];
        let input = simulated(
            vec![writes(first, &slots(value)), writes(second, &slots(1))],
            vec![TxView::default()],
        );
        let stream = decode(&input, layouts, &HintSet::default(), &Prestate::empty());
        // It also reaches one that is asked about alone.
        for asked in [first, second] {
            let hints = HintSet::default();
            let alone = prepare_for(&input, layouts, &hints, &[asked]);
            let alone = alone.decode(&Prestate::empty());
            let of_asked = |fact: &&Fact| fact.account == asked;
            assert!(alone.facts.iter().eq(stream.facts.iter().filter(of_asked)));
            assert_eq!(alone.contradictions, stream.contradictions);
        }
        for (account, label) in [(first, "own_a"), (second, "own_b")] {
            assert!(is_entry(storage(&stream, account, U256::ONE), label));
        }
        let shown: Vec<_> = stream
            .contradictions
            .iter()
            .map(|(file, _)| *file)
            .collect();
        let flags = [first, second]
            .map(|account| naming_of(storage(&stream, account, U256::ZERO)).is_some());
        (flags, shown)
    };
    assert_eq!(named(1, &assign(None)), ([true, true], vec![]));
    assert_eq!(
        named(0x1ff, &assign(None)),
        ([false, false], vec![shared.id()])
    );
    let known = LayoutEnvelope::empty(shared.id(), B256::ZERO, PartRole::Implementation)
        .record(&Observation::twin(&ethm_eip8317::EntryPath::named("flag")));
    assert_eq!(named(1, &assign(Some(known))), ([false, false], vec![]));
}

/// A caller with only a node's word for the block hash says so, and then no
/// value anywhere in the Stream has the `chain` grade. The places and names
/// do not depend on it.
#[test]
fn nothing_is_chain_in_a_block_nobody_vouches_for() {
    let input = block(SEPOLIA_GETH).input();
    let trusted = with(&input, &[BONDING_CURVE, TEST_DOLLAR]);
    let unverified = with(&input.clone().untrusted(), &[BONDING_CURVE, TEST_DOLLAR]);
    assert!(
        trusted
            .facts
            .iter()
            .all(|fact| fact.value == ValueGrade::Chain)
    );
    assert!(
        unverified
            .facts
            .iter()
            .all(|fact| fact.value == ValueGrade::Unverified)
    );
    assert_eq!(trusted.header.coverage, unverified.header.coverage);
    for (one, other) in trusted.facts.iter().zip(&unverified.facts) {
        assert_eq!(one.kind, other.kind);
    }
}

/// A Fact counted from another old value is the Fact a decode with that old
/// value gives.
#[test]
fn a_fact_counted_from_an_earlier_value_reads_as_if_decoded_with_it() {
    let input = block(SEPOLIA_GETH).input();
    let (dollar_layout, _) = layout(TEST_DOLLAR);
    let dollar = address!("4eef93356089c7997528b764cbd937416c259d61");
    let layouts = layouts(&[TEST_DOLLAR], &input);
    let empty = decode(&input, &layouts, &HintSet::default(), &Prestate::empty());
    let mut compared = 0;
    for fact in empty.facts.iter().filter(|fact| fact.old.is_none()) {
        let Some(slot) = slot_of(fact) else { continue };
        let old = fact.new ^ U256::from(0x1234);
        let prestate = Prestate::empty().with_slot(fact.account, slot, old);
        let used = (fact.account == dollar).then_some(&dollar_layout);
        if used.is_none() && compared % 20 != 0 {
            compared += 1;
            continue;
        }
        let expected = decode(&input, &layouts, &HintSet::default(), &prestate);
        let expected = expected
            .facts
            .iter()
            .find(|other| {
                (other.account, slot_of(other), other.at.idx)
                    == (fact.account, Some(slot), fact.at.idx)
            })
            .unwrap();
        assert_eq!(&fact.clone().since(Some(old), used), expected);
        compared += 1;
        if compared > 60 {
            break;
        }
    }
    assert!(compared > 20, "{compared}");
}
