//! From a block to its Facts.
//!
//! `decode` is total: it never fails on a block. Whatever it cannot place or
//! name becomes a dark write, and a dark write is still a Fact.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::String,
    vec::Vec,
};

use alloy_primitives::{Address, B256, U256, keccak256};
use ethm_eip8317::{
    Contradiction, Decoded, EntryPath, Layout, LayoutEnvelope, LayoutId, Located, NameGrade,
    NameGrades, Observation, PartRole, Seen, SlotPath, Step,
};

use crate::{
    canon::fact_order,
    fact::{
        Coord, Coverage, FORMAT, Fact, FactStream, Grades, KeyOrigin, NamedValue, Naming,
        PlaceGrade, StreamHeader, Subject,
    },
    hints::HintSet,
    input::BlockInput,
    search::{Found, search},
    sets::{LayoutSet, Prestate},
    standards::cross_check,
};

/// Prior values that would sharpen a block's Facts. `decode` works with any
/// subset of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NeedSet {
    /// Slots whose value before the block is unknown: every written slot,
    /// and the length slot of every array or string a write lands in.
    pub slots: Vec<(Address, U256)>,
    /// Accounts whose code would give the search more positions to try.
    pub codes: Vec<Address>,
}

/// What each layout's entries showed, write by write, keyed by where the
/// write sits so the fold is in block order.
type Observed = BTreeMap<LayoutId, Vec<((u32, Address, U256), Observation)>>;

/// Lists the prior values that would sharpen the answer for this block.
pub fn needs(input: &BlockInput, layouts: &LayoutSet) -> NeedSet {
    let found = search(input, layouts, &Prestate::empty());
    let mut slots: BTreeSet<(Address, U256)> = BTreeSet::new();
    let mut codes = Vec::new();
    for account in input.change_list().accounts() {
        if !account.storage_changes.is_empty() {
            codes.push(account.address);
        }
        for change in &account.storage_changes {
            slots.insert((account.address, change.slot));
            let Some(path) = found.path(account.address, change.slot) else {
                continue;
            };
            // The slot before a deref holds the length of what follows it.
            for (position, step) in path.steps().iter().enumerate() {
                if matches!(step, Step::Deref)
                    && let Ok(before) =
                        SlotPath::new(path.root().clone(), path.steps()[..position].to_vec())
                {
                    slots.insert((account.address, before.eval()));
                }
            }
        }
    }
    NeedSet {
        slots: slots.into_iter().collect(),
        codes,
    }
}

/// One storage write on its way to a Fact.
struct Write {
    fact: Fact,
    /// The name of each value and the Layout File it was read from, for the
    /// name grades. Evidence is kept per file, so a value is graded by the
    /// envelope of its own file and no other.
    names: Vec<(LayoutId, EntryPath)>,
    /// The layout the names come from, as assigned.
    layout: Option<LayoutId>,
    /// The same write as it reads with no layout at all, kept for a write a
    /// layout names: it is what the Fact falls back to when the block shows
    /// the layout wrong about one of those names.
    bare: Option<Fact>,
}

fn changed_bits(new: U256, old: Option<U256>) -> U256 {
    old.map_or(new, |old| old ^ new)
}

fn naming(located: &Located, decoded: &Decoded) -> (Naming, Vec<(LayoutId, EntryPath)>) {
    let hits = &located.hits;
    let shared = hits.iter().all(|hit| hit.entry == hits[0].entry);
    let mut names = Vec::with_capacity(hits.len());
    let values = hits
        .iter()
        .zip(&decoded.values)
        .map(|(hit, value)| {
            let mut label = Vec::with_capacity(1 + hit.labels.len());
            label.push(hit.entry.clone());
            label.extend(hit.labels.iter().cloned());
            names.push((
                hit.layout,
                EntryPath {
                    labels: label.clone(),
                    ..EntryPath::default()
                },
            ));
            NamedValue {
                label,
                kind: value.kind,
                lo: value.lo,
                bits: value.bits,
                new: value.new.clone(),
                old: value.old.clone(),
                changed: value.changed,
                valid: value.valid,
            }
        })
        .collect();
    let naming = Naming {
        layout: hits[0].layout,
        entry: if shared {
            hits[0].entry.clone()
        } else {
            String::new()
        },
        keys: hits[0].keys.clone(),
        indices: hits[0].indices.clone(),
        values,
    };
    (naming, names)
}

/// Turns a block into its Facts: one per entry of the Change List.
///
/// - `layouts` name what they describe. A name is graded only by the
///   evidence in the envelope of its own Layout File. One contradiction in
///   this block takes the entry out of every Fact: each write it named reads
///   as it would with no layout, located or dark, so a name the block shows
///   wrong reaches no reader. The stream's contradictions say what was
///   taken.
/// - `hints` place slots the search did not. A slot the search placed keeps
///   its own path, so a hint never changes a Fact that did not need it.
/// - `prestate` gives old values. A slot with none has `old: None`.
///
/// The same four inputs always give the same bytes.
pub fn decode(
    input: &BlockInput,
    layouts: &LayoutSet,
    hints: &HintSet,
    prestate: &Prestate,
) -> FactStream {
    let found = search(input, layouts, prestate);
    let coord = |idx: u64| Coord {
        chain_id: input.chain_id(),
        block_number: input.number(),
        block_hash: input.hash(),
        idx: u32::try_from(idx).unwrap_or(u32::MAX),
    };
    let plain = Grades {
        value: input.value(),
        place: PlaceGrade::None,
        name: NameGrades::none(),
        key_origin: KeyOrigin::None,
    };

    let mut facts: Vec<Fact> = Vec::new();
    let mut writes: Vec<Write> = Vec::new();
    // What each layout was shown, in Fact order, for its contradictions.
    let mut observed: Observed = BTreeMap::new();

    for account in input.change_list().accounts() {
        let address = account.address;
        for slot in &account.storage_changes {
            let mut changes: Vec<_> = slot.changes.iter().collect();
            changes.sort_by_key(|change| change.block_access_index.0);
            let mut old = prestate.slot(address, slot.slot);
            for change in changes {
                let at = coord(change.block_access_index.0);
                let write = storage_write(
                    at,
                    address,
                    slot.slot,
                    change.new_value,
                    old,
                    plain,
                    &found,
                    hints,
                    layouts,
                    &mut observed,
                );
                writes.push(write);
                old = Some(change.new_value);
            }
        }
        let mut other = |idx: u64, subject: Subject, new: U256, old: Option<U256>| {
            facts.push(Fact {
                at: coord(idx),
                account: address,
                subject,
                new,
                old,
                path: None,
                naming: None,
                unexplained: U256::ZERO,
                grades: plain,
            });
        };
        let mut balances: Vec<_> = account.balance_changes.iter().collect();
        balances.sort_by_key(|change| change.block_access_index.0);
        let mut old = None;
        for change in balances {
            other(
                change.block_access_index.0,
                Subject::Balance,
                change.post_balance,
                old,
            );
            old = Some(change.post_balance);
        }
        let mut nonces: Vec<_> = account.nonce_changes.iter().collect();
        nonces.sort_by_key(|change| change.block_access_index.0);
        let mut old = None;
        for change in nonces {
            let new = U256::from(change.new_nonce);
            other(change.block_access_index.0, Subject::Nonce, new, old);
            old = Some(new);
        }
        for change in &account.code_changes {
            let hash = U256::from_be_bytes(keccak256(change.new_code()).0);
            other(change.block_access_index.0, Subject::Code, hash, None);
        }
    }

    // A contradiction fails closed: the entry leaves every Fact of the
    // stream, wherever the layout is used.
    let mut contradicted: BTreeSet<(LayoutId, String)> = BTreeSet::new();
    let mut contradictions: Vec<(LayoutId, Contradiction)> = Vec::new();
    for (layout, mut seen) in observed {
        seen.sort_by_key(|(order, _)| *order);
        let folded = seen.iter().fold(
            LayoutEnvelope::empty(layout, B256::ZERO, PartRole::Account),
            |envelope, (_, observation)| envelope.record(observation),
        );
        for contradiction in folded.contradictions() {
            contradicted.insert((layout, contradiction.entry.clone()));
            contradictions.push((layout, contradiction.clone()));
        }
    }
    for mut write in writes {
        if let (Some(layout), Some(naming)) = (write.layout, &write.fact.naming) {
            let clear = naming
                .values
                .iter()
                .any(|value| contradicted.contains(&(layout, value.label[0].clone())));
            if clear {
                facts.extend(write.bare);
                continue;
            }
            write.fact.grades.name = shared_grades(&write.names, |part| {
                layouts.envelope(write.fact.account, write.fact.at.idx, part)
            });
        }
        facts.push(write.fact);
    }

    facts.sort_by_key(fact_order);
    let checks = cross_check(input, &facts);
    FactStream {
        header: StreamHeader {
            format: FORMAT,
            chain_id: input.chain_id(),
            block_number: input.number(),
            block_hash: input.hash(),
            value: input.value(),
            change_list: input.change_list().hash(),
            layout_set: layouts.root(),
            hint_set: hints.root(),
            prestate: prestate.root(),
            coverage: Coverage::of(&facts),
            checks,
        },
        facts,
        contradictions,
    }
}

/// The name grades every value in a slot has earned. A Fact states all its
/// names at once, so it can claim only what holds for each of them. Each name
/// is graded by the envelope of the Layout File it was read from, and a file
/// with no envelope has earned nothing.
fn shared_grades<'a>(
    names: &[(LayoutId, EntryPath)],
    envelope: impl Fn(LayoutId) -> Option<&'a LayoutEnvelope>,
) -> NameGrades {
    let all = [NameGrade::Build, NameGrade::Getter, NameGrade::Tested];
    let shared: Vec<NameGrade> = all
        .into_iter()
        .filter(|grade| {
            !names.is_empty()
                && names.iter().all(|(part, name)| {
                    envelope(*part)
                        .is_some_and(|envelope| envelope.name_grades(name).contains(*grade))
                })
        })
        .collect();
    NameGrades::of(&shared)
}

#[allow(clippy::too_many_arguments)]
fn storage_write(
    at: Coord,
    account: Address,
    slot: U256,
    new: U256,
    old: Option<U256>,
    plain: Grades,
    found: &Found,
    hints: &HintSet,
    layouts: &LayoutSet,
    observed: &mut Observed,
) -> Write {
    // The search's own path first, so a hint never changes a Fact that did
    // not need one. Both kinds of path hash to the slot: the search keeps no
    // other and a Key Hint is checked when it is read.
    let (path, key_origin) = match (found.path(account, slot), hints.path(slot)) {
        (Some(path), _) => (Some(path.clone()), KeyOrigin::Committed),
        (None, Some(path)) => (Some(path.clone()), KeyOrigin::Supplied),
        (None, None) => (None, KeyOrigin::None),
    };
    let mut fact = placed(
        Fact {
            at,
            account,
            subject: Subject::Storage(slot),
            new,
            old,
            path,
            naming: None,
            unexplained: changed_bits(new, old),
            grades: plain,
        },
        key_origin,
    );
    let mut write_names = Vec::new();
    let mut write_layout = None;
    let mut bare = None;

    if let Some(layout) = layouts.at(account, at.idx) {
        let located = locate(layout, slot, fact.path.as_ref());
        let decoded = layout.decode(&located, new, old);
        let seen = Seen {
            chain_id: at.chain_id,
            block: at.block_number,
            idx: at.idx,
            account,
            slot,
        };
        observed.entry(layout.id()).or_default().push((
            (at.idx, account, slot),
            Observation::of_write(seen, &located, &decoded, old.is_some()),
        ));
        if !located.hits.is_empty() {
            bare = Some(fact.clone());
            let (naming, names) = naming(&located, &decoded);
            fact.naming = Some(naming);
            fact.unexplained = decoded.unexplained | decoded.double_explained;
            // A layout may place a slot at a fixed position the search never
            // looks at.
            fact.path = located.path.clone();
            write_names = names;
            write_layout = Some(layout.id());
        }
    }
    Write {
        fact: placed(fact, key_origin),
        names: write_names,
        layout: write_layout,
        bare,
    }
}

/// Grades the place of a write by its path: `hash` when a hashing step ties
/// the path to the slot, and nothing otherwise. Only a hashed path has keys
/// that came from somewhere.
fn placed(mut fact: Fact, key_origin: KeyOrigin) -> Fact {
    let hashed = fact.path.as_ref().is_some_and(SlotPath::has_hash_step);
    fact.grades.place = if hashed {
        PlaceGrade::Hash
    } else {
        PlaceGrade::None
    };
    fact.grades.key_origin = if hashed { key_origin } else { KeyOrigin::None };
    fact
}

/// What a layout says about a slot: at the path found for it, and failing
/// that at a fixed position.
fn locate(layout: &Layout, slot: U256, path: Option<&SlotPath>) -> Located {
    if let Some(path) = path {
        let located = layout.locate(slot, Some(path));
        if !located.hits.is_empty() {
            return located;
        }
    }
    layout.locate(slot, None)
}
