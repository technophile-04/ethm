//! From a block to its Facts.
//!
//! [`prepare`] runs the key search, which is nearly all of the work and
//! needs no value from outside the block. A [`PreparedBlock`] then says which
//! prior values would sharpen the answer, and decodes with whichever of them
//! the caller got. So a caller that asks and then decodes searches once.
//!
//! [`prepare_for`] is the same for a few accounts. It may stop as soon as
//! their writes have a place, and its [`AccountFacts`] hold what the whole
//! stream says of those accounts, byte for byte.
//!
//! Decoding is total: it never fails on a block. Whatever it cannot place or
//! name becomes a dark write, and a dark write is still a Fact.

use alloc::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use alloy_eip7928::AccountChanges;
use alloy_primitives::{Address, B256, U256, keccak256};
use ethm_eip8317::{
    Contradiction, Hit, LayoutEnvelope, LayoutId, Located, NameGrade, NameGrades, NamedValue,
    Observation, PartRole, Seen, SlotPath, Step,
};

use crate::{
    canon::fact_order,
    fact::{
        Coord, Coverage, CrossCheck, FORMAT, Fact, FactKind, FactStream, KeyOrigin, Naming,
        PlaceGrade, StorageFact, StreamHeader,
    },
    hints::HintSet,
    input::BlockInput,
    keys::Keys,
    recipe::Recipes,
    search::{Found, Scope, Search},
    sets::{Assignment, LayoutSet, Prestate},
    standards::cross_check,
};

/// Prior values that would sharpen a block's Facts. Decoding works with any
/// subset of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NeedSet {
    /// Slots whose value before the block is unknown: every written slot,
    /// and the length slot of every array or string a write lands in.
    pub slots: Vec<(Address, U256)>,
    /// Accounts with a write nothing has placed yet, whose code would give
    /// the search more positions to try.
    pub codes: Vec<Address>,
}

/// A block whose key search is done.
pub struct PreparedBlock<'a> {
    input: &'a BlockInput,
    layouts: &'a LayoutSet,
    hints: Cow<'a, HintSet>,
    search: Search<'a>,
    found: Found,
}

/// Searches a block for the place of every write.
///
/// - `layouts` win: an account's own layout says where its storage starts
///   and what its keys are, so nothing about the place is guessed.
/// - `hints` place what the layouts did not, before anything the search
///   finds. The Fact of such a write says that the place was supplied.
///
/// Neither changes what the search finds for any other write.
pub fn prepare<'a>(
    input: &'a BlockInput,
    layouts: &'a LayoutSet,
    hints: &'a HintSet,
) -> PreparedBlock<'a> {
    search(input, layouts, hints, Scope::Block)
}

/// [`prepare`] for the writes of `accounts` alone, which is far less work
/// when their layouts or an early stage place all of them.
pub fn prepare_for<'a>(
    input: &'a BlockInput,
    layouts: &'a LayoutSet,
    hints: &'a HintSet,
    accounts: &[Address],
) -> PreparedAccounts<'a> {
    let asked: BTreeSet<Address> = accounts.iter().copied().collect();
    // A write of another account can show a layout wrong, and that takes
    // names away from these.
    let scope = asked.iter().copied().chain(layouts.accounts()).collect();
    PreparedAccounts {
        block: search(input, layouts, hints, Scope::Accounts(scope)),
        asked,
    }
}

fn search<'a>(
    input: &'a BlockInput,
    layouts: &'a LayoutSet,
    hints: &'a HintSet,
    scope: Scope,
) -> PreparedBlock<'a> {
    let (search, found) = Search::run(input, layouts, hints, scope);
    PreparedBlock {
        input,
        layouts,
        hints: Cow::Borrowed(hints),
        search,
        found,
    }
}

/// A block whose key search is done for some accounts, see [`prepare_for`].
pub struct PreparedAccounts<'a> {
    block: PreparedBlock<'a>,
    asked: BTreeSet<Address>,
}

/// What a [`FactStream`] says of some accounts. It is no stream: it has no
/// header, no digest and no encoding, so nobody can take it for the block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountFacts {
    /// Their Facts, in the order of the stream.
    pub facts: Vec<Fact>,
    /// Everything the block showed wrong, as in the stream. The write can be
    /// another account's.
    pub contradictions: Vec<(LayoutId, Contradiction)>,
    /// The checks of their events, in the order of the stream.
    pub checks: Vec<CrossCheck>,
}

/// The writes of a block that nothing gave a place. [`hinted`] takes the
/// hints that do.
///
/// [`hinted`]: PreparedBlock::hinted
pub struct Unplaced<'a> {
    input: &'a BlockInput,
    keys: &'a Keys<'a>,
    slots: Vec<(Address, U256)>,
}

impl Unplaced<'_> {
    /// The block.
    pub fn input(&self) -> &BlockInput {
        self.input
    }

    /// The written slots, with who wrote them.
    pub fn slots(&self) -> &[(Address, U256)] {
        &self.slots
    }

    /// The places `recipes` find for them, each checked by its own hash.
    pub fn recipe_hints(&self, recipes: &Recipes) -> HintSet {
        recipes.hints(self.input, self.keys, &self.slots)
    }
}

impl PreparedAccounts<'_> {
    /// The writes of the whole block that have no place yet, or none when
    /// those of these accounts all have one. So the hints for them are those
    /// for the block, whichever of its accounts somebody asks about.
    pub fn unplaced(&self) -> Unplaced<'_> {
        self.block.unplaced()
    }

    /// See [`PreparedBlock::hinted`].
    #[must_use]
    pub fn hinted(self, hints: HintSet) -> Self {
        Self {
            block: self.block.hinted(hints),
            ..self
        }
    }

    /// The part of [`PreparedBlock::needs`] that is about these accounts.
    pub fn needs(&self) -> NeedSet {
        let mut needs = self.block.needs();
        needs
            .slots
            .retain(|(account, _)| self.asked.contains(account));
        needs.codes.retain(|account| self.asked.contains(account));
        needs
    }

    /// What [`PreparedBlock::decode`] says of these accounts with the same
    /// prior values.
    pub fn decode(&self, prestate: &Prestate) -> AccountFacts {
        let holds = |account: Address| self.asked.contains(&account);
        let (mut facts, contradictions) = self.block.facts(prestate);
        facts.retain(|fact| holds(fact.account));
        AccountFacts {
            checks: cross_check(self.block.input, &facts, holds),
            facts,
            contradictions,
        }
    }
}

/// [`prepare`] and [`PreparedBlock::decode`] in one step, for a caller that
/// has its prior values already.
pub fn decode(
    input: &BlockInput,
    layouts: &LayoutSet,
    hints: &HintSet,
    prestate: &Prestate,
) -> FactStream {
    prepare(input, layouts, hints).decode(prestate)
}

/// One Fact on its way into the stream.
struct Draft {
    fact: Fact,
    /// The position of the reading that named it.
    named_by: Option<usize>,
}

/// What a layout says of one slot. It holds for every write of the slot
/// under one assignment.
struct Reading<'a> {
    assignment: &'a Assignment,
    located: Located,
    grades: NameGrades,
    key_origin: KeyOrigin,
    /// The place the search or a hint gave the slot. The layout may have
    /// named it at another.
    place: Option<(&'a SlotPath, KeyOrigin)>,
}

impl<'a> PreparedBlock<'a> {
    /// What the Change List has of the accounts in scope.
    fn accounts(&self) -> impl Iterator<Item = &AccountChanges> {
        let accounts = self.input.change_list().accounts().iter();
        accounts.filter(|account| self.search.scope().holds(account.address))
    }

    /// Lists the prior values that would sharpen the answer for this block.
    pub fn needs(&self) -> NeedSet {
        let mut slots: BTreeSet<(Address, U256)> = BTreeSet::new();
        for account in self.accounts() {
            for change in &account.storage_changes {
                slots.insert((account.address, change.slot));
                let Some((path, _)) = self.place(&self.found, account.address, change.slot) else {
                    continue;
                };
                // The slot before a deref holds the length of what follows.
                let mut at = path.root().eval();
                for step in path.steps() {
                    if matches!(step, Step::Deref) {
                        slots.insert((account.address, at));
                    }
                    at = step.apply(at);
                }
            }
        }
        NeedSet {
            slots: slots.into_iter().collect(),
            codes: self.search.unplaced_accounts(&self.found),
        }
    }

    /// The block.
    pub fn input(&self) -> &'a BlockInput {
        self.input
    }

    /// The writes that have no place yet.
    pub fn unplaced(&self) -> Unplaced<'_> {
        Unplaced {
            input: self.input,
            keys: self.search.keys(),
            slots: self.search.unplaced(&self.found),
        }
    }

    /// Adds hints to those the block was prepared with, without a second
    /// search. It is the same as [`prepare`] with all of them: of two for one
    /// slot the one it was prepared with stays.
    #[must_use]
    pub fn hinted(mut self, hints: HintSet) -> Self {
        if hints.hints().is_empty() {
            return self;
        }
        self.search.give(&hints, &mut self.found);
        self.hints = Cow::Owned(self.hints.with(hints));
        self
    }

    /// Turns the block into its Facts: one per entry of the Change List.
    ///
    /// A name is graded only by the evidence in the envelope of its own
    /// Layout File. One contradiction, in this block or in a supplied
    /// envelope, takes the entry of that file out of every Fact: each write
    /// it named keeps the place a hash proves and shows a raw value, so a
    /// name shown wrong reaches no reader. The stream's contradictions say
    /// what this block showed.
    ///
    /// `prestate` gives old values. A slot with none has `old: None`.
    ///
    /// The same block, layouts, hints and prior values always give the same
    /// bytes.
    pub fn decode(&self, prestate: &Prestate) -> FactStream {
        let (facts, contradictions) = self.facts(prestate);
        FactStream {
            header: StreamHeader {
                format: FORMAT,
                chain_id: self.input.chain_id(),
                block_number: self.input.number(),
                block_hash: self.input.hash(),
                value: self.input.value(),
                change_list: self.input.change_list().hash(),
                layout_set: self.layouts.root(),
                hint_set: self.hints.root(),
                prestate: prestate.root(),
                coverage: Coverage::of(&facts),
                checks: cross_check(self.input, &facts, |_| true),
            },
            facts,
            contradictions,
        }
    }

    /// The Facts of the accounts in scope, and what their writes show wrong.
    fn facts(&self, prestate: &Prestate) -> (Vec<Fact>, Vec<(LayoutId, Contradiction)>) {
        let found: Cow<'_, Found> = self.search.with_code(&self.found, prestate);
        let mut drafts: Vec<Draft> = Vec::new();
        // What each layout was shown wrong about, by layout and Fact order.
        let mut wrong: Vec<((LayoutId, u32, Address, U256), Observation)> = Vec::new();
        let mut readings: Vec<Reading<'_>> = Vec::new();
        for account in self.accounts() {
            let address = account.address;
            for slot in &account.storage_changes {
                let place = self.place(&found, address, slot.slot);
                let mut old = prestate.slot(address, slot.slot);
                let mut changes: Vec<_> = slot.changes.iter().collect();
                changes.sort_by_key(|change| change.block_access_index.0);
                let mut current: Option<usize> = None;
                for change in changes {
                    let idx = change.block_access_index.0;
                    if let Some(assignment) = self.layouts.assigned(address, index(idx))
                        && current.is_none_or(|at| {
                            readings[at].assignment.from_idx != assignment.from_idx
                        })
                    {
                        current = Some(readings.len());
                        readings.push(reading(assignment, slot.slot, place));
                    }
                    let mut storage = StorageFact {
                        slot: slot.slot,
                        path: place.map(|(path, _)| path.clone()),
                        key_origin: place.map_or(KeyOrigin::None, |(_, origin)| origin),
                        naming: None,
                        unexplained: changed_bits(change.new_value, old),
                    };
                    let named_by = current.filter(|at| !readings[*at].located.hits.is_empty());
                    if let Some(at) = named_by {
                        let Reading {
                            assignment,
                            located,
                            grades,
                            key_origin,
                            ..
                        } = &readings[at];
                        let decoded = assignment.layout.decode(located, change.new_value, old);
                        if let Some((kind, mask)) = decoded.contradiction() {
                            let seen = Seen {
                                chain_id: self.input.chain_id(),
                                block: self.input.number(),
                                idx: index(idx),
                                account: address,
                                slot: slot.slot,
                            };
                            // Held against each file with a value here.
                            for (file, of_file) in by_file(located) {
                                wrong.push((
                                    (file, index(idx), address, slot.slot),
                                    Observation::wrong(seen, kind, mask, &of_file),
                                ));
                            }
                        }
                        storage.unexplained = decoded.unexplained | decoded.double_explained;
                        storage.naming = Some(naming(located, *grades, decoded.values));
                        // A layout may place a slot at a fixed position the
                        // search never looks at.
                        storage.path = located.path.clone();
                        storage.key_origin = *key_origin;
                    }
                    drafts.push(Draft {
                        fact: self.fact(
                            address,
                            idx,
                            change.new_value,
                            old,
                            FactKind::Storage(storage),
                        ),
                        named_by,
                    });
                    old = Some(change.new_value);
                }
            }
            let mut other = |mut changes: Vec<(u64, U256)>, chained: bool, kind: FactKind| {
                changes.sort_unstable_by_key(|(idx, _)| *idx);
                let mut old = None;
                for (idx, new) in changes {
                    drafts.push(Draft {
                        fact: self.fact(address, idx, new, old, kind.clone()),
                        named_by: None,
                    });
                    old = chained.then_some(new);
                }
            };
            other(
                account
                    .balance_changes
                    .iter()
                    .map(|change| (change.block_access_index.0, change.post_balance))
                    .collect(),
                true,
                FactKind::Balance,
            );
            other(
                account
                    .nonce_changes
                    .iter()
                    .map(|change| (change.block_access_index.0, U256::from(change.new_nonce)))
                    .collect(),
                true,
                FactKind::Nonce,
            );
            other(
                account
                    .code_changes
                    .iter()
                    .map(|change| {
                        let hash = keccak256(change.new_code());
                        (change.block_access_index.0, U256::from_be_bytes(hash.0))
                    })
                    .collect(),
                false,
                FactKind::Code,
            );
        }

        let contradictions = contradictions(wrong);
        // A contradiction fails closed: the entry leaves every Fact of the
        // stream, wherever the layout is used.
        let contradicted: BTreeSet<(LayoutId, &str)> = contradictions
            .iter()
            .map(|(file, contradiction)| (*file, contradiction.entry.as_str()))
            .chain(self.layouts.contradicted())
            .collect();
        if !contradicted.is_empty() {
            for draft in &mut drafts {
                if let Some(at) = draft.named_by {
                    draft.clear_names(&readings[at], &contradicted);
                }
            }
        }
        let mut facts: Vec<Fact> = drafts.into_iter().map(|draft| draft.fact).collect();
        facts.sort_by_key(fact_order);
        (facts, contradictions)
    }

    /// The place the search found for a slot an account wrote.
    fn place<'f>(
        &self,
        found: &'f Found,
        account: Address,
        slot: U256,
    ) -> Option<(&'f SlotPath, KeyOrigin)> {
        found.place(self.search.target(account, slot)?)
    }

    fn fact(
        &self,
        account: Address,
        idx: u64,
        new: U256,
        old: Option<U256>,
        kind: FactKind,
    ) -> Fact {
        Fact {
            at: Coord {
                chain_id: self.input.chain_id(),
                block_number: self.input.number(),
                block_hash: self.input.hash(),
                idx: index(idx),
            },
            account,
            new,
            old,
            value: self.input.value(),
            kind,
        }
    }
}

/// Asks a layout about a slot: at the place found for it, and failing that at
/// a fixed position. The names it gives share the grades every one of them
/// has earned, each from the envelope of its own Layout File. A file with no
/// envelope has earned nothing.
fn reading<'a>(
    assignment: &'a Assignment,
    slot: U256,
    place: Option<(&'a SlotPath, KeyOrigin)>,
) -> Reading<'a> {
    let layout = &assignment.layout;
    let at_place = place
        .map(|(path, origin)| (layout.locate(slot, Some(path)), origin))
        .filter(|(located, _)| !located.hits.is_empty());
    let (located, key_origin) = at_place.unwrap_or_else(|| {
        // The layout's own position, which no hint supplied.
        let located = layout.locate(slot, None);
        let origin = KeyOrigin::of(located.path.as_ref(), false);
        (located, origin)
    });
    let every = NameGrades::of(&[NameGrade::Build, NameGrade::Getter, NameGrade::Tested]);
    let grades = located.hits.iter().fold(every, |shared, hit| {
        let earned = assignment
            .envelope(hit.layout)
            .map_or(NameGrades::none(), |envelope| {
                envelope.name_grades(&hit.name())
            });
        shared.and(earned)
    });
    Reading {
        assignment,
        located,
        grades,
        key_origin,
        place,
    }
}

/// The values of a slot by the file they were read from. A joined layout may
/// pack values of two files in one slot.
fn by_file(located: &Located) -> BTreeMap<LayoutId, Located> {
    let mut files: BTreeMap<LayoutId, Located> = BTreeMap::new();
    for hit in &located.hits {
        files
            .entry(hit.layout)
            .or_insert_with(|| Located {
                path: located.path.clone(),
                hits: Vec::new(),
            })
            .hits
            .push(hit.clone());
    }
    files
}

impl Draft {
    /// Takes the names out when any of them is contradicted. The write goes
    /// back to the place found for it. With none, the layout's own position
    /// stays when it is a hash.
    fn clear_names(&mut self, by: &Reading<'_>, contradicted: &BTreeSet<(LayoutId, &str)>) {
        let is_wrong = |hit: &Hit| contradicted.contains(&(hit.layout, hit.label[0].as_str()));
        let FactKind::Storage(storage) = &mut self.fact.kind else {
            return;
        };
        if !by.located.hits.iter().any(is_wrong) {
            return;
        }
        storage.naming = None;
        storage.unexplained = changed_bits(self.fact.new, self.fact.old);
        if let Some((path, origin)) = by.place {
            storage.path = Some(path.clone());
            storage.key_origin = origin;
        } else if storage.place() == PlaceGrade::None {
            storage.path = None;
        }
    }
}

/// A block access index as a Fact holds it. A Change List with one that does
/// not fit is refused when it is read.
fn index(idx: u64) -> u32 {
    u32::try_from(idx).unwrap_or(u32::MAX)
}

fn changed_bits(new: U256, old: Option<U256>) -> U256 {
    old.map_or(new, |old| old ^ new)
}

fn naming(located: &Located, grades: NameGrades, values: Vec<NamedValue>) -> Naming {
    let first = &located.hits[0];
    Naming {
        layout: first.layout,
        grades,
        keys: first.keys.clone(),
        indices: first.indices.clone(),
        values,
    }
}

/// What the writes of a block showed wrong, each layout's in Fact order.
fn contradictions(
    mut wrong: Vec<((LayoutId, u32, Address, U256), Observation)>,
) -> Vec<(LayoutId, Contradiction)> {
    wrong.sort_by_key(|(order, _)| *order);
    let mut envelopes: BTreeMap<LayoutId, LayoutEnvelope> = BTreeMap::new();
    for ((layout, ..), observation) in &wrong {
        let envelope = envelopes
            .remove(layout)
            .unwrap_or_else(|| LayoutEnvelope::empty(*layout, B256::ZERO, PartRole::Account));
        envelopes.insert(*layout, envelope.record(observation));
    }
    envelopes
        .into_iter()
        .flat_map(|(layout, envelope)| {
            envelope
                .contradictions()
                .iter()
                .map(|contradiction| (layout, contradiction.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
}
