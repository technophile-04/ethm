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
    BlockInput, Class, FIXED_BELOW, FactStream, HintSet, LayoutSet, NeedSet, PlaceGrade,
    PreparedBlock, Prestate, ValueGrade, decode, prepare,
};
use ethm_eip8317::NameGrade;
use ethm_providers::in_parallel;
use ethm_state::{Block, Chain, State, StatePoint};
use serde::{Deserialize, Serialize};

use crate::{
    choose::{ChooseError, Layouts},
    registry::{Pinned, Supplied},
    snapshot::SnapshotId,
    tree::{LocalTree, RegistryError, path},
};

/// What a row says when its header commits to the writes and somebody vouches
/// for the header.
pub const CHECKED: &str = "named and checked";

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
    fn of(stream: &FactStream) -> Self {
        let mut tier = Self::default();
        for storage in stream.facts.iter().filter_map(|fact| fact.storage()) {
            if storage.place() == PlaceGrade::Hash {
                tier.hashed += 1;
            } else if storage.slot < U256::from(FIXED_BELOW) {
                tier.fixed += 1;
            }
        }
        tier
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
    /// Whether the snapshot has the block with these very writes. Without
    /// that, a row of a block whose header does not commit to them says what
    /// one node served, and another node can give another row.
    pub archived: bool,
    /// `named and checked`, or `named (unverified)` when the header does not
    /// commit to the writes or nobody vouches for the header.
    pub names: String,
    /// Every storage write.
    pub writes: u64,
    /// Of those, the Dark Writes: with all the help below, no graded name
    /// explains them and no checked hash places them. One at a fixed slot is
    /// placed in the tiers and is dark here, for a small slot number proves
    /// nothing.
    pub dark: u64,
    /// Placed with the block alone.
    pub generic: Tier,
    /// Placed with the code of the accounts too. `None` when no state was
    /// read.
    pub bytecode: Option<Tier>,
    /// Placed with the registry's recipes for contracts that compute their
    /// slots too. `None` with no registry.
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

    /// Every row a tree has for a chain, by block.
    pub fn kept(tree: &LocalTree, chain: Chain) -> Result<Vec<Self>, RegistryError> {
        let mut rows: Vec<Self> = Vec::new();
        for file in tree.list(&path::scores(chain.chain_id()))? {
            let bytes = tree.read(&file)?.unwrap_or_default();
            let row = serde_json::from_slice(&bytes);
            rows.push(row.map_err(|error| RegistryError::invalid(&file, error))?);
        }
        rows.sort_by_key(|row| row.block);
        Ok(rows)
    }
}

/// Scores a block with the state before it: which code each account runs, and
/// so which layout is for it.
///
/// What no node serves is counted as `unread`. A block whose state is too old
/// for the node is an error, for then no account can be read. A file of the registry that
/// cannot be read is an error: a row without it would say less than the
/// snapshot it names.
pub fn score(
    state: &State,
    registry: Option<&Arc<Pinned>>,
    block: &Block,
) -> Result<Row, ChooseError> {
    let input = &block.input;
    let before = StatePoint::end(block.header.parent_hash());
    let accounts: Vec<Address> = wrote(input);
    let chooser = Layouts::new(state, Vec::new(), registry.cloned()).whole();
    let read = in_parallel(&accounts, |account| {
        let identity = match chooser.identity(*account, before) {
            Err(error) if error.is_missing() && !error.is_too_old() => return Ok(None),
            identity => identity?,
        };
        Ok(Some(identity.running()))
    });
    let mut running: BTreeMap<Address, Option<(Address, B256)>> = BTreeMap::new();
    let mut unread: BTreeSet<Address> = BTreeSet::new();
    for (account, read) in accounts.iter().zip(read) {
        match read.map_err(ChooseError::State)? {
            Some(runs) => drop(running.insert(*account, runs)),
            None => drop(unread.insert(*account)),
        }
    }

    // The bases a proxy's storage hangs off are in its implementation's code.
    let (nothing, none) = (LayoutSet::empty(), HintSet::default());
    let alone = prepare(input, &nothing, &none);
    let NeedSet { codes, .. } = alone.needs();
    let code = in_parallel(&codes, |account| {
        let Some(Some((address, _))) = running.get(account) else {
            return Ok(None);
        };
        match state.code(*address, before) {
            Err(error) if error.is_missing() && !error.is_too_old() => Ok(None),
            code => code.map(Some),
        }
    });
    let mut prestate = Prestate::empty();
    for (account, code) in codes.into_iter().zip(code) {
        match code.map_err(ChooseError::State)? {
            Some(code) if !code.is_empty() => prestate = prestate.with_code(account, code),
            None if running.get(&account).is_some_and(Option::is_some) => {
                unread.insert(account);
            }
            // It has no code, or it was counted before.
            Some(_) | None => {}
        }
    }

    let (mut row, hints) = placed(alone, Some(&prestate), registry)?;
    let known = chooser.registered_in(block, usize::MAX)?;
    unread.extend(known.unread);
    let layouts = chooser.assign(block, &[], &known.named)?;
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
    row.dark = stream.header.coverage.dark;
    row.unread = unread.len() as u64;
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
    let (nothing, none) = (LayoutSet::empty(), HintSet::default());
    let (row, _) = placed(prepare(input, &nothing, &none), codes, registry)?;
    Ok(row)
}

/// The accounts with a storage write, in the order of the block.
fn wrote(input: &BlockInput) -> Vec<Address> {
    let accounts = input.change_list().accounts().iter();
    accounts
        .filter(|changed| !changed.storage_changes.is_empty())
        .map(|changed| changed.address)
        .collect()
}

/// The tiers that need no layout, each with all the help of those before it,
/// and what the registry's recipes and Key Hints give for the writes the
/// block alone does not place. `block` is prepared with no help.
fn placed(
    block: PreparedBlock<'_>,
    codes: Option<&Prestate>,
    registry: Option<&Arc<Pinned>>,
) -> Result<(Row, HintSet), ChooseError> {
    let input = block.input();
    let known = codes.cloned().unwrap_or_else(Prestate::empty);
    let mut stream = block.decode(&Prestate::empty());
    let generic = Tier::of(&stream);
    let mut bytecode = None;
    if codes.is_some() {
        stream = block.decode(&known);
        bytecode = Some(Tier::of(&stream));
    }
    let (mut recipes, mut hints, mut archived) = (None, None, false);
    let mut supplied = HintSet::default();
    if let Some(registry) = registry {
        let Supplied { computed, kept } = registry
            .supplied_by(&block.unplaced())
            .map_err(ChooseError::Registry)?;
        let block = block.hinted(computed.clone());
        recipes = Some(Tier::of(&block.decode(&known)));
        supplied = computed.with(kept.clone());
        stream = block.hinted(kept).decode(&known);
        hints = Some(Tier::of(&stream));
        let kept = registry
            .block(input.chain_id(), input.number(), input.hash())
            .map_err(ChooseError::Registry)?;
        archived =
            kept.is_some_and(|(_, kept)| kept.change_list().hash() == input.change_list().hash());
    }
    let row = Row {
        row: 1,
        chain_id: input.chain_id(),
        block: input.number(),
        block_hash: input.hash(),
        snapshot: registry.map(|registry| registry.snapshot().id()),
        archived,
        names: match input.value() {
            ValueGrade::Chain => CHECKED,
            ValueGrade::Unverified => "named (unverified)",
        }
        .into(),
        writes: stream.header.coverage.writes,
        dark: stream.header.coverage.dark,
        generic,
        bytecode,
        recipes,
        hints,
        named: None,
        unread: 0,
        stream: stream.hash(),
        unnamed: unnamed(&stream, |_| None),
    };
    Ok((row, supplied))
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
