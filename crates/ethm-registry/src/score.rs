//! How much of a block can be read, and what it would take to read more.
//!
//! A row counts the storage writes of one block. It says which snapshot of
//! which registry it was made with, so anyone can make it again: the same
//! block, snapshot and chain state give the same bytes.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use alloy_primitives::{Address, B256, U256};
use ethm_core::{
    BlockInput, Class, FIXED_BELOW, FactStream, HintSet, LayoutSet, NeedSet, PlaceGrade, Prestate,
    ValueGrade, decode, prepare,
};
use ethm_eip8317::NameGrade;
use ethm_state::{Block, State, StatePoint, in_parallel};
use serde::{Deserialize, Serialize};

use crate::{
    choose::{ChooseError, Layouts},
    registry::Pinned,
    snapshot::SnapshotId,
    tree::{LocalTree, RegistryError, path},
};

/// The writes that have a place with one more kind of help than the tier
/// before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tier {
    /// A checked hash leads to the slot.
    pub hashed: u64,
    /// The slot is one of the low ones a compiler numbers variables with.
    pub fixed: u64,
}

impl Tier {
    fn of(stream: &FactStream) -> (Self, BTreeSet<U256>) {
        let mut tier = Self::default();
        let mut unplaced = BTreeSet::new();
        for storage in stream.facts.iter().filter_map(|fact| fact.storage()) {
            if storage.place() == PlaceGrade::Hash {
                tier.hashed += 1;
            } else if storage.slot < U256::from(FIXED_BELOW) {
                tier.fixed += 1;
            } else {
                unplaced.insert(storage.slot);
            }
        }
        (tier, unplaced)
    }

    /// All of them.
    pub fn placed(self) -> u64 {
        self.hashed + self.fixed
    }
}

/// The writes a graded name explains in full, by the best grade of the name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameCounts {
    /// Compiler output.
    pub build: u64,
    /// Public read functions.
    pub getter: u64,
    /// Structure that was tested on live writes.
    pub tested: u64,
}

impl NameCounts {
    /// All of them.
    pub fn total(self) -> u64 {
        self.build + self.getter + self.tested
    }
}

/// An account with writes no name explains.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dark {
    /// The code that decides what its storage means. `None` when it was not
    /// read.
    pub code_hash: Option<B256>,
    /// The account. In a [`worklist`], the one with most of them.
    pub account: Address,
    /// The writes.
    pub writes: u64,
    /// Of those, how many have no place either.
    pub unplaced: u64,
}

/// One block of the scoreboard.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    /// The version of this form.
    pub row: u32,
    /// The chain.
    pub chain_id: u64,
    /// The block's number.
    pub block: u64,
    /// The block's hash.
    pub block_hash: B256,
    /// The snapshot that was used. `None` when there was no registry.
    pub snapshot: Option<SnapshotId>,
    /// `named and checked`, or `named (unverified)` when the header does not
    /// commit to the writes or nobody vouches for the header.
    pub names: String,
    /// Every storage write.
    pub writes: u64,
    /// Placed with the block alone.
    pub generic: Tier,
    /// Placed with the code of the accounts too. `None` when no state was
    /// read.
    pub bytecode: Option<Tier>,
    /// Placed with recipes for contracts that compute their slots too. There
    /// are none yet.
    pub recipes: Option<Tier>,
    /// Placed with the registry's Key Hints too. `None` with no registry.
    pub hints: Option<Tier>,
    /// Named with the registry's layouts. `None` when no state was read: a
    /// layout is for code, and what an account runs is state.
    pub named: Option<NameCounts>,
    /// The accounts whose code or state no node served. With any, another
    /// node can give a better row.
    pub unread: u64,
    /// The hash of the Stream with everything above.
    pub stream: B256,
    /// Every account with unnamed writes, most first.
    pub unnamed: Vec<Dark>,
}

impl Row {
    /// Writes the row to its place in a tree.
    pub fn keep(&self, tree: &LocalTree) -> Result<(), RegistryError> {
        let mut bytes = serde_json::to_vec(self).expect("a row is numbers, hashes and words");
        bytes.push(b'\n');
        tree.write(&path::score(self.chain_id, self.block), &bytes)
    }
}

/// Scores a block with the state before it: which code each account runs, and
/// so which layout is for it.
pub fn score(
    state: &State,
    registry: Option<&Arc<Pinned>>,
    block: &Block,
) -> Result<Row, ChooseError> {
    let input = &block.input;
    let before = StatePoint::end(block.header.parent_hash());
    let accounts: Vec<Address> = wrote(input);
    let read = in_parallel(&accounts, |account| {
        let identity = match state.code_identity(*account, before) {
            Err(error) if error.is_missing() => return Ok(None),
            identity => identity?,
        };
        Ok(Some(identity.running()))
    });
    let mut running: BTreeMap<Address, Option<(Address, B256)>> = BTreeMap::new();
    let mut unread = 0;
    for (account, read) in accounts.iter().zip(read) {
        match read.map_err(ChooseError::State)? {
            Some(runs) => drop(running.insert(*account, runs)),
            None => unread += 1,
        }
    }

    // The bases a proxy's storage hangs off are in its implementation's code.
    let (nothing, none) = (LayoutSet::empty(), HintSet::default());
    let NeedSet { codes, .. } = prepare(input, &nothing, &none).needs();
    let code = in_parallel(&codes, |account| {
        let Some(Some((address, _))) = running.get(account) else {
            return Ok(None);
        };
        match state.code(*address, before) {
            Err(error) if error.is_missing() => Ok(None),
            code => code.map(Some),
        }
    });
    let mut prestate = Prestate::empty();
    for (account, code) in codes.into_iter().zip(code) {
        match code.map_err(ChooseError::State)? {
            Some(code) if !code.is_empty() => prestate = prestate.with_code(account, code),
            Some(_) => {}
            // One with no state was counted before.
            None if running.get(&account).is_some_and(Option::is_some) => unread += 1,
            None => {}
        }
    }

    let mut row = placed(input, Some(&prestate), registry)?;
    let (layouts, hints) = match registry {
        Some(registry) => {
            let chooser = Layouts::new(state, Vec::new(), Some(registry.clone()));
            let named = chooser.registered_in(block, usize::MAX)?;
            let layouts = chooser.assign(block, &[], &named)?;
            (layouts, all_hints(input, registry)?)
        }
        None => (LayoutSet::empty(), HintSet::default()),
    };
    let stream = decode(input, &layouts, &hints, &prestate);
    let mut named = NameCounts::default();
    for storage in stream.facts.iter().filter_map(|fact| fact.storage()) {
        if storage.class() == Class::Named {
            let grades = storage.name_grades();
            if grades.contains(NameGrade::Build) {
                named.build += 1;
            } else if grades.contains(NameGrade::Getter) {
                named.getter += 1;
            } else {
                named.tested += 1;
            }
        }
    }
    let code_hash = |account: &Address| Some(running.get(account)?.as_ref()?.1);
    row.named = Some(named);
    row.unread = unread;
    row.stream = stream.hash();
    row.unnamed = unnamed(&stream, code_hash);
    Ok(row)
}

/// Scores a block with no state but the code in `codes`. No layout is used,
/// for nothing says which code an account runs.
pub fn score_alone(
    input: &BlockInput,
    codes: Option<&Prestate>,
    registry: Option<&Arc<Pinned>>,
) -> Result<Row, ChooseError> {
    placed(input, codes, registry)
}

/// The accounts with a storage write, in the order of the block.
fn wrote(input: &BlockInput) -> Vec<Address> {
    let accounts = input.change_list().accounts().iter();
    accounts
        .filter(|changed| !changed.storage_changes.is_empty())
        .map(|changed| changed.address)
        .collect()
}

fn all_hints(input: &BlockInput, registry: &Pinned) -> Result<HintSet, ChooseError> {
    let nothing = (LayoutSet::empty(), HintSet::default());
    let stream = decode(input, &nothing.0, &nothing.1, &Prestate::empty());
    let (_, unplaced) = Tier::of(&stream);
    let slots: Vec<U256> = unplaced.into_iter().collect();
    registry
        .hints(input.chain_id(), input.hash(), &slots)
        .map_err(ChooseError::Registry)
}

/// The tiers that need no layout, each with all the help of those before it.
fn placed(
    input: &BlockInput,
    codes: Option<&Prestate>,
    registry: Option<&Arc<Pinned>>,
) -> Result<Row, ChooseError> {
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let prepared = prepare(input, &layouts, &none);
    let mut stream = prepared.decode(&Prestate::empty());
    let (generic, _) = Tier::of(&stream);
    let mut bytecode = None;
    if let Some(codes) = codes {
        stream = prepared.decode(codes);
        bytecode = Some(Tier::of(&stream).0);
    }
    let mut hints = None;
    if let Some(registry) = registry {
        let supplied = all_hints(input, registry)?;
        stream = decode(
            input,
            &layouts,
            &supplied,
            codes.unwrap_or(&Prestate::empty()),
        );
        hints = Some(Tier::of(&stream).0);
    }
    Ok(Row {
        row: 1,
        chain_id: input.chain_id(),
        block: input.number(),
        block_hash: input.hash(),
        snapshot: registry.map(|registry| registry.snapshot().id()),
        names: match input.value() {
            ValueGrade::Chain => "named and checked",
            ValueGrade::Unverified => "named (unverified)",
        }
        .into(),
        writes: stream.header.coverage.writes,
        generic,
        bytecode,
        recipes: None,
        hints,
        named: None,
        unread: 0,
        stream: stream.hash(),
        unnamed: unnamed(&stream, |_| None),
    })
}

fn unnamed(stream: &FactStream, code_hash: impl Fn(&Address) -> Option<B256>) -> Vec<Dark> {
    let mut by_account: BTreeMap<Address, (u64, u64)> = BTreeMap::new();
    for fact in &stream.facts {
        let Some(storage) = fact.storage() else {
            continue;
        };
        if storage.class() != Class::Named {
            let counts = by_account.entry(fact.account).or_default();
            counts.0 += 1;
            let fixed = storage.slot < U256::from(FIXED_BELOW);
            counts.1 += u64::from(storage.place() == PlaceGrade::None && !fixed);
        }
    }
    let mut all: Vec<Dark> = by_account
        .into_iter()
        .map(|(account, (writes, unplaced))| Dark {
            code_hash: code_hash(&account),
            account,
            writes,
            unplaced,
        })
        .collect();
    all.sort_by_key(|dark| (u64::MAX - dark.writes, dark.account));
    all
}

/// The code with the most unnamed writes over some rows, most first: a layout
/// for the first of them names the most. An account whose code was not read
/// stands for itself.
pub fn worklist(rows: &[Row]) -> Vec<Dark> {
    let mut all: BTreeMap<(Option<B256>, Option<Address>), (Dark, u64)> = BTreeMap::new();
    for dark in rows.iter().flat_map(|row| &row.unnamed) {
        let alone = dark.code_hash.is_none().then_some(dark.account);
        let (sum, most) = all.entry((dark.code_hash, alone)).or_insert_with(|| {
            let none = Dark {
                writes: 0,
                unplaced: 0,
                ..dark.clone()
            };
            (none, 0)
        });
        sum.writes += dark.writes;
        sum.unplaced += dark.unplaced;
        if dark.writes > *most {
            *most = dark.writes;
            sum.account = dark.account;
        }
    }
    let mut all: Vec<Dark> = all.into_values().map(|(dark, _)| dark).collect();
    all.sort_by_key(|dark| (u64::MAX - dark.writes, dark.code_hash, dark.account));
    all
}
