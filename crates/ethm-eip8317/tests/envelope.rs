//! Which evidence earns which name grade, and how a contradiction takes
//! every one of them away.

mod common;

use alloy_primitives::{Address, B256, U256, address};
use common::{parse, solidity};
use ethm_eip8317::{
    ContradictionKind, Decoded, EntryPath, EnvelopeError, Finding, HashOrder, Layout,
    LayoutEnvelope, NameGrade, NameGrades, Observation, PartRole, Seen, SlotPath, Status, Strength,
    TESTED_BLOCKS, TESTED_WRITES,
};
use serde_json::{Value, json};

const TOKEN: Address = address!("1519199eeb1bcc4b09b3ed5ed65a03280d6ceb53");

fn layout() -> Layout {
    parse(&solidity(
        json!([
            { "label": "paused", "slot": "0", "type": "t_bool" },
            { "label": "owner", "slot": "0", "offset": 1, "type": "t_address" },
            { "label": "supply", "slot": "1", "type": "t_uint256" },
            { "label": "limits", "type": "t_uint256",
              "baseSlotDerivation": { "scheme": "erc7201", "namespaceId": "example.main" } }
        ]),
        json!({}),
    ))
}

fn envelope(layout: &Layout, extra: Value) -> LayoutEnvelope {
    let mut file = json!({
        "envelope": 1,
        "layout": format!("{:#x}", layout.id().0),
        "code_hash": format!("{:#x}", B256::repeat_byte(0xaa)),
        "part": "account",
        "status": "active",
    });
    for (key, value) in extra.as_object().unwrap() {
        file[key] = value.clone();
    }
    LayoutEnvelope::parse(&serde_json::to_vec(&file).unwrap()).unwrap()
}

fn build(layout: &Layout, quality: &str) -> LayoutEnvelope {
    envelope(
        layout,
        json!({ "build": { "source": "sourcify", "match": quality, "hand_written": ["limits"] } }),
    )
}

/// One write to `slot` in `block`, as the layout reads it.
fn write(layout: &Layout, block: u64, slot: u64, new: U256, old: Option<U256>) -> Observation {
    let located = layout.locate(U256::from(slot), None);
    let decoded = layout.decode(&located, new, old);
    let at = Seen {
        chain_id: 1,
        block,
        idx: 3,
        account: TOKEN,
        slot: U256::from(slot),
    };
    Observation::of_write(at, &located, &decoded, old.is_some())
}

fn grades(envelope: &LayoutEnvelope, name: &str) -> NameGrades {
    envelope.name_grades(name)
}

#[test]
fn a_file_with_no_evidence_earns_no_name_grade() {
    let layout = layout();
    let bare = LayoutEnvelope::empty(layout.id(), B256::ZERO, PartRole::Account);

    assert!(grades(&bare, "owner").is_empty());
    assert_eq!(bare.status(), Status::Active);
    bare.check(&layout).unwrap();
}

#[test]
fn an_exact_source_match_gives_build_to_what_the_compiler_emitted() {
    let layout = layout();
    let exact = build(&layout, "exact");
    exact.check(&layout).unwrap();

    assert_eq!(grades(&exact, "owner"), NameGrades::of(&[NameGrade::Build]));
    // A person added the namespaced entry, so the compiler vouches for nothing.
    assert!(grades(&exact, "limits").is_empty());
    // Anything short of exact is no evidence about names.
    assert!(grades(&build(&layout, "match"), "owner").is_empty());
}

#[test]
fn an_envelope_is_refused_for_another_file_or_for_claims_the_file_rules_out() {
    let layout = layout();
    let other = parse(&solidity(
        json!([{ "label": "x", "slot": "0", "type": "t_uint256" }]),
        json!({}),
    ));
    assert!(matches!(
        build(&layout, "exact").check(&other),
        Err(EnvelopeError::OtherLayout { .. })
    ));

    // `limits` has a baseSlotDerivation, which the EIP forbids on
    // compiler-assigned slots: build evidence must list it as hand-written.
    let overclaiming = envelope(
        &layout,
        json!({ "build": { "source": "sourcify", "match": "exact" } }),
    );
    assert_eq!(
        overclaiming.check(&layout),
        Err(EnvelopeError::DerivedEntry("limits".into()))
    );
}

#[test]
fn a_getter_that_returns_the_slot_gives_getter() {
    let layout = layout();
    let with = |kind: &str| {
        envelope(
            &layout,
            json!({ "entries": { "supply": { "getter": { "selector": "0x18160ddd", "kind": kind, "probed_at": 100 } } } }),
        )
    };

    assert_eq!(
        grades(&with("identity"), "supply"),
        NameGrades::of(&[NameGrade::Getter])
    );
    assert!(grades(&with("derived"), "supply").is_empty());
    assert!(grades(&with("identity"), "owner").is_empty());
}

#[test]
fn tested_takes_twenty_explained_writes_with_known_old_values_from_five_blocks() {
    let layout = layout();
    let start = LayoutEnvelope::empty(layout.id(), B256::ZERO, PartRole::Account);
    // `paused` goes on and off beside an owner that stays.
    let run = |slot: u64, writes: u64, blocks: u64, old_known: bool| {
        (0..writes).fold(start.clone(), |envelope, n| {
            let block = 100 + n * blocks / writes;
            let (new, old) = match slot {
                0 => (U256::from((n + 1) % 2), U256::from(n % 2)),
                _ => (U256::from(n + 1), U256::from(n)),
            };
            envelope.record(&write(&layout, block, slot, new, old_known.then_some(old)))
        })
    };

    assert_eq!((TESTED_WRITES, TESTED_BLOCKS), (20, 5));
    assert_eq!(
        grades(&run(0, 20, 5, true), "paused"),
        NameGrades::of(&[NameGrade::Tested])
    );
    assert!(grades(&run(0, 19, 5, true), "paused").is_empty());
    assert!(grades(&run(0, 20, 4, true), "paused").is_empty());
    // A write whose old value is unknown cannot show that the layout
    // explains the change, so it does not count.
    assert!(grades(&run(0, 40, 10, false), "paused").is_empty());
    // Evidence for one entry says nothing about another in the same slot.
    assert!(grades(&run(0, 20, 5, true), "owner").is_empty());
    // A plain number agrees with whatever is written.
    assert!(grades(&run(1, 1_000, 100, true), "supply").is_empty());
}

#[test]
fn only_a_write_that_could_have_shown_a_value_wrong_tells() {
    let map = |key: &str, value: &str| json!({ "encoding": "mapping", "label": "m", "numberOfBytes": "32", "key": key, "value": value });
    let layout = parse(&solidity(
        json!([
            { "label": "paused", "slot": "0", "type": "t_bool" },
            { "label": "owner", "slot": "0", "offset": 1, "type": "t_address" },
            { "label": "supply", "slot": "1", "type": "t_uint256" },
            { "label": "balances", "slot": "2", "type": "t_balances" },
            { "label": "blobs", "slot": "3", "type": "t_blobs" },
            { "label": "name", "slot": "4", "type": "t_string" },
            { "label": "delegates", "slot": "5", "type": "t_delegates" },
        ]),
        json!({
            "t_balances": map("t_address", "t_uint256"),
            "t_blobs": map("t_uint256", "t_uint256"),
            "t_delegates": map("t_address", "t_address"),
        }),
    ));
    let who = U256::from_be_slice(TOKEN.as_slice());
    let telling = |path: SlotPath, new: U256, old: U256| {
        let slot = path.eval();
        let located = layout.locate(slot, Some(&path));
        let decoded = layout.decode(&located, new, Some(old));
        match Observation::of_write(Seen::default(), &located, &decoded, true).finding {
            Finding::Explained { telling, .. } => telling,
            other => panic!("{other:?}"),
        }
    };
    let at = |slot: u64| SlotPath::slot(U256::from(slot));
    let keyed = |slot: u64, key: U256| at(slot).word_key(key, HashOrder::KeySlot);
    let (zero, one) = (U256::ZERO, U256::from(1));

    assert_eq!(telling(at(0), one, zero), ["paused"]);
    // Every number of up to 160 bits passes for an address, so one never tells,
    // and the key before it says nothing of it.
    let amount = U256::from(12_345) * U256::from(10).pow(U256::from(18));
    for value in [who, amount, U256::from(7)] {
        assert!(telling(at(0), value << 8, zero).is_empty());
        assert!(telling(at(0), zero, value << 8).is_empty());
        assert!(telling(keyed(5, who), value, zero).is_empty());
    }
    assert!(telling(at(1), who, zero).is_empty());
    assert_eq!(telling(keyed(2, who), one, zero), ["balances"]);
    // The most an amount or an id used as a key is expected to be.
    let widest = (one << 128) - one;
    for number in [one, amount, widest] {
        assert!(telling(keyed(2, number), one, zero).is_empty());
    }
    assert_eq!(telling(keyed(2, widest + one), one, zero), ["balances"]);
    assert!(telling(keyed(3, who), one, zero).is_empty());
    let mut text = [0u8; 32];
    text[..10].copy_from_slice(b"Tether USD");
    text[31] = 20;
    assert_eq!(telling(at(4), U256::from_be_bytes(text), zero), ["name"]);
    // One that says it is long can be any odd number.
    assert!(telling(at(4), U256::from(101), zero).is_empty());
}

#[test]
fn a_new_run_replaces_the_counts_and_forgets_no_contradiction() {
    let layout = layout();
    let start = LayoutEnvelope::empty(layout.id(), B256::ZERO, PartRole::Account);
    let on = |block| write(&layout, block, 0, U256::from(1), Some(U256::ZERO));
    let wrong = write(&layout, 100, 0, U256::from(2), Some(U256::ZERO));
    let old = build(&layout, "exact").record(&on(99)).record(&wrong);
    let run = start.record(&on(99)).record(&on(101));

    let both = old.clone().retested(&run);
    assert_eq!(both.contradictions(), old.contradictions());
    assert_eq!(both.build_match(), Some("exact"));
    let file: Value = serde_json::from_slice(&both.to_json()).unwrap();
    assert_eq!(file["entries"]["paused"]["live"]["writes"], 2);
    assert_eq!(file["live"]["from"], 99);
    // The same run again changes nothing.
    assert_eq!(both.clone().retested(&run), both);
}

#[test]
fn grades_are_a_set_and_each_is_earned_alone() {
    let layout = layout();
    let all = envelope(
        &layout,
        json!({
            "build": { "source": "sourcify", "match": "exact", "hand_written": ["limits"] },
            "entries": { "supply": {
                "getter": { "selector": "0x18160ddd", "kind": "identity", "probed_at": 100 },
                "live": { "writes": 20, "blocks": 5, "contradictions": 0, "last_block": 104 }
            } }
        }),
    );

    let earned: Vec<NameGrade> = grades(&all, "supply").iter().collect();
    assert_eq!(
        earned,
        [NameGrade::Build, NameGrade::Getter, NameGrade::Tested]
    );
    assert_eq!(grades(&all, "owner"), NameGrades::of(&[NameGrade::Build]));
}

/// One wrong offset is wrong in every write of a mapping. The first write
/// says what to fix, and the count says how often it was seen.
#[test]
fn a_mistake_seen_again_is_counted_and_not_listed_again() {
    let layout = layout();
    let stray =
        |block, bit: usize| write(&layout, block, 0, U256::from(1) << bit, Some(U256::ZERO));
    let after = build(&layout, "exact")
        .record(&stray(100, 200))
        .record(&stray(101, 201))
        .record(&stray(102, 202));
    let listed: Vec<(&str, u64)> = after
        .contradictions()
        .iter()
        .map(|c| (c.entry.as_str(), c.block))
        .collect();
    assert_eq!(listed, [("paused", 100), ("owner", 100)]);
    let file: serde_json::Value = serde_json::from_slice(&after.to_json()).unwrap();
    assert_eq!(file["entries"]["owner"]["live"]["contradictions"], 3);
    // Reading the file back gives the same evidence.
    assert_eq!(LayoutEnvelope::parse(&after.to_json()).unwrap(), after);
}

#[test]
fn a_changed_bit_no_value_covers_is_a_contradiction_that_clears_every_grade() {
    let layout = layout();
    // Slot 0 holds `paused` and `owner`, 21 bytes. Bit 200 is neither.
    let stray = write(&layout, 100, 0, U256::from(1) << 200, Some(U256::ZERO));
    let after = build(&layout, "exact").record(&stray);

    assert!(grades(&after, "owner").is_empty());
    assert!(grades(&after, "paused").is_empty());
    // An entry at another slot keeps what it earned.
    assert_eq!(
        grades(&after, "supply"),
        NameGrades::of(&[NameGrade::Build])
    );
    assert_eq!(after.status(), Status::Contradicted);

    let recorded: Vec<(ContradictionKind, &str, u64, U256)> = after
        .contradictions()
        .iter()
        .map(|c| (c.kind, c.entry.as_str(), c.block, c.mask))
        .collect();
    assert_eq!(
        recorded,
        [
            (
                ContradictionKind::UnexplainedBits,
                "paused",
                100,
                U256::from(1) << 200
            ),
            (
                ContradictionKind::UnexplainedBits,
                "owner",
                100,
                U256::from(1) << 200
            ),
        ]
    );
}

#[test]
fn a_value_that_is_not_of_its_type_is_a_contradiction() {
    let layout = layout();
    let after =
        build(&layout, "exact").record(&write(&layout, 100, 0, U256::from(2), Some(U256::ZERO)));

    assert_eq!(
        after.contradictions()[0].kind,
        ContradictionKind::InvalidValue
    );
    assert_eq!(after.contradictions()[0].mask, U256::from(0xff));
    assert!(grades(&after, "paused").is_empty());
}

#[test]
fn a_set_bit_outside_every_value_contradicts_even_with_no_old_value() {
    let layout = layout();
    let after = build(&layout, "exact").record(&write(&layout, 100, 0, U256::from(1) << 200, None));

    assert_eq!(
        after.contradictions()[0].kind,
        ContradictionKind::UnexplainedBits
    );
}

#[test]
fn bits_two_values_both_claim_are_a_contradiction() {
    let layout = layout();
    let located = layout.locate(U256::from(1), None);
    let decoded = Decoded {
        double_explained: U256::from(0xf0),
        ..layout.decode(&located, U256::from(0xff), Some(U256::ZERO))
    };
    let seen = Observation::of_write(Seen::default(), &located, &decoded, true);
    let after = build(&layout, "exact").record(&seen);

    assert_eq!(
        after.contradictions()[0].kind,
        ContradictionKind::DoubleExplained
    );
    assert_eq!(after.contradictions()[0].mask, U256::from(0xf0));
    assert!(grades(&after, "supply").is_empty());
}

#[test]
fn a_getter_mismatch_or_a_twin_that_disagrees_clears_the_entry() {
    let layout = layout();
    let supply = EntryPath::named("supply");

    let mismatch =
        build(&layout, "exact").record(&Observation::getter_mismatch(Seen::default(), &supply));
    assert_eq!(
        mismatch.contradictions()[0].kind,
        ContradictionKind::GetterMismatch
    );
    assert!(grades(&mismatch, "supply").is_empty());

    let twin = build(&layout, "exact").record(&Observation::twin(&supply));
    assert_eq!(twin.contradictions()[0].kind, ContradictionKind::Twin);
    assert!(grades(&twin, "supply").is_empty());
    assert_eq!(grades(&twin, "owner"), NameGrades::of(&[NameGrade::Build]));
}

#[test]
fn a_write_the_layout_says_nothing_about_is_no_contradiction() {
    let layout = layout();
    let after =
        build(&layout, "exact").record(&write(&layout, 100, 77, U256::from(5), Some(U256::ZERO)));

    assert!(after.contradictions().is_empty());
    assert_eq!(after.status(), Status::Active);
    let file: Value = serde_json::from_slice(&after.to_json()).unwrap();
    assert_eq!(
        file["live"],
        json!({ "chain_id": 1, "from": 100, "to": 100, "writes": 1, "named": 0, "uncovered": 1, "contradictions": 0 })
    );
}

#[test]
fn the_same_observations_give_the_same_file_and_the_file_reads_back() {
    let layout = layout();
    let fold = || {
        build(&layout, "exact")
            .record(&write(&layout, 100, 1, U256::from(9), Some(U256::from(4))))
            .record(&write(&layout, 101, 0, U256::from(2), Some(U256::ZERO)))
            .record(&write(&layout, 102, 55, U256::from(1), None))
    };
    let once = fold();

    assert_eq!(once.to_json(), fold().to_json());
    assert_eq!(once.digest(), fold().digest());
    assert_eq!(LayoutEnvelope::parse(&once.to_json()).unwrap(), once);
    assert_ne!(once.digest(), build(&layout, "exact").digest());
    assert_eq!(once.layout(), layout.id());
}

#[test]
fn an_envelope_file_with_a_member_or_a_value_it_does_not_define_is_refused() {
    let layout = layout();
    let good = serde_json::from_slice::<Value>(&build(&layout, "exact").to_json()).unwrap();
    let refused = |change: fn(&mut Value)| {
        let mut file = good.clone();
        change(&mut file);
        LayoutEnvelope::parse(&serde_json::to_vec(&file).unwrap()).unwrap_err()
    };

    for change in [
        (|f| f["grade"] = json!("build")) as fn(&mut Value),
        |f| f["envelope"] = json!(2),
        |f| f["status"] = json!("fine"),
        |f| f["part"] = json!("facet"),
        |f| f["layout"] = json!("0x12"),
        |f| f["build"]["verified"] = json!(true),
        |f| {
            f["contradictions"] = json!([{ "kind": "vibes", "entry": "a", "block": 1, "idx": 0,
            "account": "0x1519199eeb1bcc4b09b3ed5ed65a03280d6ceb53", "slot": "0x0", "mask": "0x1" }])
        },
    ] {
        assert!(matches!(refused(change), EnvelopeError::Json(_)));
    }
}

/// `layout()` with `supply` one slot further on and nothing else changed.
fn twin() -> Layout {
    parse(&solidity(
        json!([
            { "label": "paused", "slot": "0", "type": "t_bool" },
            { "label": "owner", "slot": "0", "offset": 1, "type": "t_address" },
            { "label": "supply", "slot": "2", "type": "t_uint256" },
            { "label": "limits", "type": "t_uint256",
              "baseSlotDerivation": { "scheme": "erc7201", "namespaceId": "example.main" } }
        ]),
        json!({}),
    ))
}

#[test]
fn twins_lose_only_the_entries_they_disagree_on() {
    let (one, other) = (layout(), twin());
    assert_eq!(one.differing(&other).collect::<Vec<_>>(), ["supply"]);
    let told = build(&one, "exact").with_twins(&one, &[&other]);
    assert_eq!(
        told.name_grades("owner"),
        NameGrades::of(&[NameGrade::Build])
    );
    assert_eq!(told.name_grades("supply"), NameGrades::none());
    let kinds: Vec<_> = told.contradictions().iter().map(|one| one.kind).collect();
    assert_eq!(kinds, [ContradictionKind::Twin]);
    // It survives the file, and being told again changes nothing.
    let read = LayoutEnvelope::parse(&told.to_json()).unwrap();
    assert_eq!(read.clone().with_twins(&one, &[&other, &one]), read);
    assert_eq!(read, told);
    // The twin is gone, and so is what it said.
    assert_eq!(read.with_twins(&one, &[]), build(&one, "exact"));
    // A layout is no twin of itself.
    let alone = build(&one, "exact");
    assert_eq!(alone.clone().with_twins(&one, &[&one]), alone);
}

/// The order of the selection rule, strongest first.
#[test]
fn a_layout_stands_by_the_strongest_claim_it_has_left() {
    let layout = layout();
    let getter = json!({ "entries": { "owner": {
        "getter": { "selector": "0x8da5cb5b", "kind": "identity", "probed_at": 1 } } } });
    let live = |contradictions: u64| {
        json!({ "chain_id": 1, "from": 1, "to": 9, "writes": 40, "named": 30,
                "uncovered": 0, "contradictions": contradictions })
    };
    let compiled = json!({ "source": "sourcify", "match": "exact", "hand_written": ["limits"] });
    let tested = json!({ "entries": { "owner": {
        "live": { "writes": TESTED_WRITES, "blocks": TESTED_BLOCKS, "contradictions": 0 } } } });
    let against = |kind: &str| {
        json!([{ "kind": kind, "entry": "supply", "block": 0, "idx": 0,
            "account": Address::ZERO, "slot": "0x0", "mask": "0x0" }])
    };
    let standing = |extra: Value| envelope(&layout, extra).standing(&layout);
    let order = [
        standing(json!({ "build": compiled, "live": live(0) })),
        standing(json!({ "build": compiled })),
        standing(getter),
        standing(tested),
        standing(json!({ "build": compiled, "live": live(1) })),
        None,
    ];
    assert!(order.windows(2).all(|two| two[0] > two[1]), "{order:?}");
    // No live write is against it, and a twin or a getter is.
    for kind in ["twin", "getter_mismatch"] {
        let doubted = standing(json!({
            "build": compiled, "live": live(0), "contradictions": against(kind) }));
        assert_eq!(doubted.unwrap().best, Strength::BuildInDoubt, "{kind}");
        assert!(doubted < order[3], "{kind}");
    }
    // A partial match, a file that was replaced, and one with nothing to say
    // name nothing.
    assert_eq!(build(&layout, "partial").standing(&layout), None);
    assert_eq!(
        standing(json!({ "build": compiled, "status": "superseded" })),
        None
    );
    assert_eq!(standing(json!({})), None);
}
