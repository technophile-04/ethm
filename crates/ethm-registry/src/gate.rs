//! Whether a layout nobody compiled may have the grade `tested`.
//!
//! Anybody can propose a layout, a program too. So nothing it says of itself
//! counts: the evidence is made here, from real writes. Which write is
//! evidence is decided by [`ethm_eip8317::Finding::Explained`]. This module
//! owns what a file may not be, however many writes it explains: one that
//! was made to explain every bit instead of to say what the bits are.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::{Address, B256, U256, keccak256};
use ethm_core::{BlockInput, Fact, HintSet, LayoutSet, NeedSet, Prestate, prepare};
use ethm_eip8317::{
    Contradiction, Finding, Layout, LayoutEnvelope, NameGrade, Observation, PartRole, Root, Seen,
    Status, Step, TESTED_BLOCKS, TESTED_WRITES,
};
use ethm_state::{Block, DelegationRules, ProofBudget, State, StateError};
use serde_json::Value;

use crate::{
    choose::{ChooseError, nothing},
    names::{NameCheck, Said},
    registry::Pinned,
    tree::{LocalTree, RegistryError},
};

/// The most elements of plain numbers or bytes an array in place can have.
/// A longer one is a range of slots with one name.
const MOST_PLAIN: u64 = 256;
/// Words that say a slot is there and not what it is.
const FILLER: [&str; 12] = [
    "slot",
    "storage",
    "stor",
    "var",
    "variable",
    "field",
    "unknown",
    "unnamed",
    "placeholder",
    "map",
    "mapping",
    "todo",
];
/// Words that are fillers only with a number after them, or the name of a
/// type and its size.
const NUMBERED: [&str; 18] = [
    "data", "value", "val", "word", "entry", "item", "member", "param", "arg", "v", "x", "uint",
    "int", "bytes", "address", "bool", "string", "array",
];

/// Why a layout does not get the grade.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Reason {
    /// It is not a Layout File, or breaks a rule of the format.
    #[error("not a valid layout: {0}")]
    Layout(String),
    /// The evidence beside it is not an envelope, or is not for it.
    #[error("the envelope is not for this layout: {0}")]
    Envelope(String),
    /// It says for no code what it describes, or for several.
    #[error("context.codeHashes names {0} codes: name the one it was tested on")]
    Codes(usize),
    /// A newer file replaced it.
    #[error("a newer layout replaced it")]
    Superseded,
    /// It was shown wrong before.
    #[error("`{}` was shown wrong before: {} in block {}", .0.entry, .0.kind.name(), .0.block)]
    Known(Box<Contradiction>),
    /// A label says nothing.
    #[error("`{0}` is no name: say what the slot is for, or leave it out")]
    Filler(String),
    /// One label covers a range of slots with plain values.
    #[error("`{label}` gives {elements} plain slots one name: describe what is in them")]
    Range {
        /// The entry.
        label: String,
        /// The elements it has.
        elements: u64,
    },
    /// A write showed it wrong.
    #[error(
        "`{}` is wrong: {} at slot {:#x} of {} in block {}, bits {:#x}",
        .0.entry, .0.kind.name(), .0.slot, .0.account, .0.block, .0.mask
    )]
    Wrong(Box<Contradiction>),
    /// A write went through an entry in a way its type does not have.
    #[error(
        "`{entry}` does not have the right type: slot {slot:#x} of {account}, written in block {block}, is hashed from its slot and the type does not lead there"
    )]
    Unreached {
        /// The entry at the slot the hash starts from.
        entry: String,
        /// The account that was written.
        account: Address,
        /// The slot that was written.
        slot: U256,
        /// The block.
        block: u64,
    },
    /// Space the file says is not used was written.
    #[error("`{0}` is a gap, and it was written")]
    Gap(String),
    /// The contract's own getter says otherwise.
    #[error("`{entry}` is not what {function} returns: that is slot {slot:#x}, bits {lo} to {hi}")]
    Name {
        /// The entry.
        entry: String,
        /// The getter.
        function: String,
        /// The slot it returns.
        slot: U256,
        /// The lowest bit it returns.
        lo: u16,
        /// The highest.
        hi: u16,
    },
    /// No block had a write of a contract that runs the code.
    #[error("no contract with this code was written in {0} blocks")]
    Unseen(u64),
    /// It says nothing of what was written.
    #[error("it explains none of the writes of its code")]
    Unexplained,
    /// Every write it explains would agree with any layout.
    #[error(
        "none of the {0} writes it explains could have shown it wrong: plain numbers, raw bytes and addresses agree with nearly every write"
    )]
    Vacuous(u64),
    /// Too little was seen.
    #[error(
        "too few writes: `{entry}` has the most that count, {writes} in {blocks} blocks, and {TESTED_WRITES} in {TESTED_BLOCKS} are needed"
    )]
    Few {
        /// The entry with the most.
        entry: String,
        /// Its writes that count.
        writes: u64,
        /// The blocks they are in.
        blocks: u64,
    },
}

/// A layout somebody proposes, with what is against it from before.
#[derive(Clone, Debug)]
pub struct Proposal {
    file: Vec<u8>,
    layout: Layout,
    code_hash: B256,
    against: Vec<Reason>,
}

impl Proposal {
    /// Reads a Layout File and, when there is one, the evidence beside it.
    /// Of that only what is against the layout is believed.
    ///
    /// The error is why it cannot be tried at all.
    pub fn read(file: &[u8], envelope: Option<&[u8]>) -> Result<Self, Reason> {
        let layout = Layout::parse(file).map_err(|error| Reason::Layout(error.to_string()))?;
        let code_hash = match layout.code_hashes() {
            Some([one]) => *one,
            codes => return Err(Reason::Codes(codes.map_or(0, <[B256]>::len))),
        };
        let mut against = said(file);
        if let Some(envelope) = envelope {
            let wrong = |error: &dyn ToString| Reason::Envelope(error.to_string());
            let envelope = LayoutEnvelope::parse(envelope).map_err(|error| wrong(&error))?;
            envelope.check(&layout).map_err(|error| wrong(&error))?;
            if envelope.code_hash() != code_hash {
                return Err(wrong(&"it is for other code"));
            }
            against.extend(before(&envelope));
        }
        Ok(Self {
            file: file.to_vec(),
            layout,
            code_hash,
            against,
        })
    }

    /// The layout.
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// The code it is for.
    pub fn code_hash(&self) -> B256 {
        self.code_hash
    }
}

/// What earlier evidence has against its layout.
fn before(envelope: &LayoutEnvelope) -> Vec<Reason> {
    let mut all: Vec<Reason> = envelope
        .contradictions()
        .iter()
        .cloned()
        .map(|one| Reason::Known(Box::new(one)))
        .collect();
    if envelope.status() == Status::Superseded {
        all.push(Reason::Superseded);
    }
    all
}

/// What the text of a valid file has against it.
fn said(file: &[u8]) -> Vec<Reason> {
    let file: Value = serde_json::from_slice(file).unwrap_or_default();
    let types = &file["types"];
    let label = |of: &Value| of["label"].as_str().unwrap_or_default().to_owned();
    let list = |of: &Value| of.as_array().cloned().unwrap_or_default();
    let of = |entry: &Value| types[entry["type"].as_str().unwrap_or_default()].clone();
    // The parts of a value have names of their own, and then its name may be
    // as short as `slot0`.
    let has_parts = |ty: &Value| ty["members"].is_array() || ty["bitranges"].is_array();
    let mut named: Vec<(String, Value)> = Vec::new();
    for entry in list(&file["storage"]) {
        named.push((label(&entry), of(&entry)));
    }
    for ty in types.as_object().into_iter().flat_map(|all| all.values()) {
        for part in list(&ty["members"]).iter().chain(&list(&ty["bitranges"])) {
            named.push((label(part), of(part)));
        }
    }
    let mut all = Vec::new();
    for (label, ty) in named {
        if is_filler(&label) && !has_parts(&ty) {
            all.push(Reason::Filler(label.clone()));
        }
        // An array of arrays is as long as all of them.
        let (mut elements, mut inner) = (1u64, ty);
        while let Some(length) = inner["length"].as_u64() {
            elements = elements.saturating_mul(length);
            let of = inner["value"].as_str().unwrap_or_default();
            inner = types[of].clone();
        }
        let is_plain = matches!(inner["decodeAs"].as_str(), Some("uint" | "int" | "bytes"));
        if elements > MOST_PLAIN && is_plain && !has_parts(&inner) {
            all.push(Reason::Range { label, elements });
        }
    }
    all.dedup();
    all
}

/// Whether a label only counts slots or repeats a type: `slot7`, `var_3`,
/// `unknown`, `mapping2`, `uint256`, `field_0x1f`.
fn is_filler(label: &str) -> bool {
    let label = label.trim_matches('_').to_ascii_lowercase();
    // A number, or hex with a digit in it: `data_feed` is a name.
    let is_count = |tail: &str| {
        let tail = tail.trim_start_matches('_');
        let tail = tail.strip_prefix("0x").unwrap_or(tail);
        tail.chars().all(|c| c.is_ascii_hexdigit() || c == '_')
            && tail.contains(|c: char| c.is_ascii_digit())
    };
    let after = |stems: &[&str], or_none: bool| {
        stems.iter().any(|stem| {
            label
                .strip_prefix(stem)
                .is_some_and(|tail| is_count(tail) || (or_none && tail.is_empty()))
        })
    };
    let is_number = label.starts_with("0x") && is_count(&label)
        || label.chars().all(|c| c.is_ascii_digit() || c == '_');
    is_number || after(&FILLER, true) || after(&NUMBERED, false)
}

/// An entry that explains writes and has no grade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Untested {
    /// The labels of the value, joined by `.`.
    pub entry: String,
    /// The writes it explains.
    pub writes: u64,
    /// Those that could have shown it wrong and had a known old value.
    pub telling: u64,
}

/// What a layout came to.
#[derive(Clone, Debug)]
pub struct Judged {
    /// The evidence, with that of the tree in it.
    pub envelope: LayoutEnvelope,
    /// Why it does not pass. Empty when it does.
    pub reasons: Vec<Reason>,
    /// The values that are `tested`.
    pub tested: Vec<String>,
    /// The others with a write. Their names get no grade from this.
    pub untested: Vec<Untested>,
}

/// The writes one value explains.
#[derive(Clone, Debug, Default)]
struct Explained {
    writes: u64,
    /// Those that count toward `tested`, and the blocks they are in.
    telling: u64,
    blocks: BTreeSet<u64>,
}

/// Holds one proposed layout against blocks.
pub struct Gate<'a> {
    proposal: &'a Proposal,
    registry: Option<&'a Pinned>,
    rules: DelegationRules,
    run: LayoutEnvelope,
    reasons: Vec<Reason>,
    explained: BTreeMap<String, Explained>,
    /// The chain and number of each block held so far.
    blocks: BTreeSet<(u64, u64)>,
    /// The last block, and the last value of each slot written so far in the
    /// stretch it ends.
    last: Option<B256>,
    values: BTreeMap<(Address, U256), U256>,
    ran: BTreeSet<Address>,
}

impl<'a> Gate<'a> {
    /// Starts with no evidence. The recipes and Key Hints of `registry` place
    /// writes the blocks alone do not.
    pub fn new(proposal: &'a Proposal, registry: Option<&'a Pinned>) -> Self {
        Self {
            run: LayoutEnvelope::empty(proposal.layout.id(), proposal.code_hash, PartRole::Account),
            proposal,
            registry,
            rules: registry.map_or_else(DelegationRules::default, |all| all.rules().clone()),
            reasons: Vec::new(),
            explained: BTreeMap::new(),
            blocks: BTreeSet::new(),
            last: None,
            values: BTreeMap::new(),
            ran: BTreeSet::new(),
        }
    }

    /// The accounts seen so far with the code, which a getter can be asked of.
    pub fn ran(&self) -> impl Iterator<Item = Address> {
        self.ran.iter().copied()
    }

    /// Whether this is the first block with its number. A write counts once,
    /// however often its block is given, and two blocks of one number are
    /// branches with mostly the same transactions.
    fn is_new(&mut self, block: &BlockInput) -> bool {
        self.blocks.insert((block.chain_id(), block.number()))
    }

    /// Holds the layout against a block, with the state before it. Of
    /// `accounts` those that run its code are read. A block whose number was
    /// held before is left out.
    pub fn block(
        &mut self,
        state: &State,
        block: &Block,
        accounts: &[Address],
    ) -> Result<(), ChooseError> {
        if !self.is_new(&block.input) {
            return Ok(());
        }
        let mut runs = Vec::new();
        for account in accounts {
            for (from, identity) in state.code_timeline(*account, block, &self.rules)? {
                let running = identity.running();
                let is_it = running.is_some_and(|(_, code)| code == self.proposal.code_hash);
                if is_it && running.is_some_and(|(address, _)| address != *account) {
                    // Behind a proxy it is the implementation's part.
                    self.change(|run| run.with_part(PartRole::Implementation));
                }
                runs.push((*account, from, is_it));
            }
        }
        let parent = block.header.parent_hash();
        self.hold(&block.input, Some(parent), &runs, |needs| {
            let of_runs = |(account, _): &(Address, U256)| accounts.contains(account);
            let needs = NeedSet {
                slots: needs.slots.iter().copied().filter(of_runs).collect(),
                codes: Vec::new(),
            };
            state.prestate(block, &needs, accounts, ProofBudget::ASKED)
        })
    }

    /// Holds the layout against a block with no state but the code in
    /// `codes`, which is what each account runs. An old value is then only
    /// known from an earlier write of the same block, or of the blocks before
    /// it when they were held in order: `parent` says which one that is. A
    /// block whose number was held before is left out.
    pub fn alone(
        &mut self,
        input: &BlockInput,
        parent: Option<B256>,
        codes: &Prestate,
    ) -> Result<(), ChooseError> {
        if !self.is_new(input) {
            return Ok(());
        }
        let accounts = input.change_list().accounts().iter();
        let runs: Vec<(Address, u32, bool)> = accounts
            .filter_map(|changed| {
                let code = codes.code(changed.address)?;
                let is_it = keccak256(code) == self.proposal.code_hash;
                is_it.then_some((changed.address, 0, true))
            })
            .collect();
        self.hold(input, parent, &runs, |_| Ok(Prestate::empty()))
    }

    fn hold(
        &mut self,
        input: &BlockInput,
        parent: Option<B256>,
        runs: &[(Address, u32, bool)],
        before: impl FnOnce(&NeedSet) -> Result<Prestate, StateError>,
    ) -> Result<(), ChooseError> {
        if parent.is_none() || self.last != parent {
            self.values.clear();
        }
        self.last = Some(input.hash());
        let proposal = self.proposal;
        let mut layouts = LayoutSet::empty();
        for (account, from, is_it) in runs {
            let layout = if *is_it {
                self.ran.insert(*account);
                proposal.layout.clone()
            } else {
                nothing(B256::ZERO)
            };
            layouts = layouts
                .assign(*account, *from, layout, [])
                .expect("no envelope is given, so none is for another file");
        }
        if layouts.is_empty() {
            return Ok(());
        }
        let none = HintSet::default();
        let mut prepared = prepare(input, &layouts, &none);
        if let Some(registry) = self.registry {
            let supplied = registry
                .supplied(&prepared.unplaced())
                .map_err(ChooseError::Registry)?;
            prepared = prepared.hinted(supplied);
        }
        // What the last block left there is not asked for again.
        let mut needs = prepared.needs();
        needs.slots.retain(|slot| !self.values.contains_key(slot));
        let mut prestate = before(&needs)?;
        for ((account, slot), value) in &self.values {
            prestate = prestate.with_slot(*account, *slot, *value);
        }
        for fact in &prepared.decode(&prestate).facts {
            let used = layouts.at(fact.account, fact.at.idx);
            if used.is_some_and(|used| used.id() == proposal.layout.id()) {
                self.write(fact);
            }
            if let Some(storage) = fact.storage()
                && runs.iter().any(|(account, ..)| *account == fact.account)
            {
                self.values.insert((fact.account, storage.slot), fact.new);
            }
        }
        Ok(())
    }

    /// Holds the layout against one write.
    fn write(&mut self, fact: &Fact) {
        let Some(storage) = fact.storage() else {
            return;
        };
        let layout = &self.proposal.layout;
        let path = storage.path.as_ref();
        let located = layout.locate(storage.slot, path);
        let decoded = layout.decode(&located, fact.new, fact.old);
        let at = Seen {
            chain_id: fact.at.chain_id,
            block: fact.at.block_number,
            idx: fact.at.idx,
            account: fact.account,
            slot: storage.slot,
        };
        let seen = Observation::of_write(at, &located, &decoded, fact.old.is_some());
        match &seen.finding {
            Finding::Uncovered => {
                // A small key and a slot pass for each other, so a hash of
                // one says nothing of the other.
                let is_small = |step: &Step| match step {
                    Step::Key { key, .. } => key.len() == 32 && key[..24].iter().all(|b| *b == 0),
                    _ => false,
                };
                if let Some(path) = path.filter(|path| path.has_hash_step())
                    && let Root::Slot(root) = path.root()
                    && let Some(entry) = layout.label_at(*root)
                    && !path.steps().iter().any(is_small)
                {
                    self.reasons.push(Reason::Unreached {
                        entry: entry.into(),
                        account: fact.account,
                        slot: storage.slot,
                        block: fact.at.block_number,
                    });
                }
            }
            Finding::Explained {
                entries,
                telling,
                old_known,
            } => {
                for entry in entries {
                    let counts = self.explained.entry(entry.clone()).or_default();
                    counts.writes += 1;
                    if *old_known && telling.contains(entry) {
                        counts.telling += 1;
                        counts.blocks.insert(fact.at.block_number);
                    }
                    let top = entry.split('.').next().unwrap_or_default();
                    if top.trim_matches('_').eq_ignore_ascii_case("gap") {
                        self.reasons.push(Reason::Gap(top.into()));
                    }
                }
            }
            Finding::Contradicted { .. } => {}
        }
        self.change(|run| run.record(&seen));
    }

    fn change(&mut self, with: impl FnOnce(LayoutEnvelope) -> LayoutEnvelope) {
        let empty = self.run.without_evidence();
        self.run = with(std::mem::replace(&mut self.run, empty));
    }

    /// Adds what the getters of a contract with the code said.
    pub fn names(&mut self, checks: &[NameCheck]) {
        for check in checks {
            if let Said::Differs(getter) = &check.said {
                self.reasons.push(Reason::Name {
                    entry: check.entry.clone(),
                    function: check.function.clone(),
                    slot: getter.slot,
                    lo: getter.lo,
                    hi: getter.lo + getter.bits - 1,
                });
            }
        }
    }

    /// The outcome, with the evidence `tree` has for the same file.
    pub fn judge(self, tree: &LocalTree) -> Result<Judged, RegistryError> {
        let proposal = self.proposal;
        let known = tree
            .candidates(proposal.code_hash)?
            .into_iter()
            .find(|one| one.layout.id() == proposal.layout.id());
        let mut reasons = proposal.against.clone();
        if let Some(known) = &known {
            reasons.extend(before(&known.envelope));
        }
        reasons.extend(
            self.run
                .contradictions()
                .iter()
                .cloned()
                .map(|one| Reason::Wrong(Box::new(one))),
        );
        reasons.extend(self.reasons);

        let is_tested = |entry: &&String| self.run.name_grades(entry).contains(NameGrade::Tested);
        let tested: Vec<String> = self.explained.keys().filter(is_tested).cloned().collect();
        let most = self.explained.iter().max_by_key(|(_, all)| all.telling);
        if self.ran.is_empty() {
            reasons.push(Reason::Unseen(self.blocks.len() as u64));
        } else if tested.is_empty() && self.run.contradictions().is_empty() {
            reasons.push(match most {
                Some((entry, all)) if all.telling > 0 => Reason::Few {
                    entry: entry.clone(),
                    writes: all.telling,
                    blocks: all.blocks.len() as u64,
                },
                Some(_) => Reason::Vacuous(self.explained.values().map(|all| all.writes).sum()),
                None => Reason::Unexplained,
            });
        }
        let mut seen: Vec<Reason> = Vec::new();
        for reason in reasons {
            // One write of a kind is enough to act on.
            let same = |one: &Reason| match (one, &reason) {
                (Reason::Unreached { entry: a, .. }, Reason::Unreached { entry: b, .. }) => a == b,
                (Reason::Known(a) | Reason::Wrong(a), Reason::Known(b) | Reason::Wrong(b)) => {
                    (a.kind, &a.entry) == (b.kind, &b.entry)
                }
                (one, other) => one == other,
            };
            if !seen.iter().any(same) {
                seen.push(reason);
            }
        }
        let untested = self
            .explained
            .iter()
            .filter(|(entry, _)| !tested.contains(entry))
            .map(|(entry, all)| Untested {
                entry: entry.clone(),
                writes: all.writes,
                telling: all.telling,
            })
            .collect();
        Ok(Judged {
            envelope: match known {
                Some(known) => known.envelope.retested(&self.run),
                None => self.run,
            },
            reasons: seen,
            tested,
            untested,
        })
    }
}

impl Judged {
    /// Whether the layout may have the grade.
    pub fn passes(&self) -> bool {
        self.reasons.is_empty()
    }

    /// Puts a layout that passed into a tree with its evidence. Gives whether
    /// anything changed.
    ///
    /// # Panics
    ///
    /// When it did not pass.
    pub fn keep(&self, tree: &LocalTree, proposal: &Proposal) -> Result<bool, RegistryError> {
        assert!(self.passes(), "only a layout that passed is kept");
        tree.replace(&proposal.file, &proposal.layout, &self.envelope)
    }
}

#[cfg(test)]
mod tests {
    use super::is_filler;

    #[test]
    fn a_filler_is_told_from_a_name() {
        for label in [
            "slot7",
            "_slot_7",
            "var_3",
            "unknown",
            "mapping",
            "mapping2",
            "map_0x1f",
            "uint256",
            "field_1a",
            "data1",
            "value_12",
            "0x05",
            "17",
            "__",
            "storage3",
            "address_2",
        ] {
            assert!(is_filler(label), "{label}");
        }
        for label in [
            "token0",
            "reserve1",
            "price0CumulativeLast",
            "data_feed",
            "_value",
            "data",
            "values",
            "slots",
            "variance",
            "mapped",
            "fieldOperator",
            "fee1",
            "unknownRecipient",
            "decade1",
            "balances",
            "owner",
            "k",
            "x",
            "address",
            "varsity",
        ] {
            assert!(!is_filler(label), "{label}");
        }
    }
}
