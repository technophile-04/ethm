//! The evidence envelope that sits beside a Layout File.
//!
//! A Layout File is EIP-8317 verbatim, and its schema refuses extra members.
//! So everything known about how far a file can be trusted lives here: where
//! it came from, what each entry has earned, and every time a live write
//! contradicted it. This module owns which evidence gives which name grade.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    string::{String, ToString},
    vec::Vec,
};

use alloy_primitives::{Address, B256, U256, hex, keccak256};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    jcs,
    layout::{Layout, LayoutId, PartRole},
    locate::{Decoded, EntryPath, Hit, Located, ValueKind, ones},
    path::Step,
};

/// Telling writes with a known old value that an entry must explain to earn
/// `tested`: see [`Finding::Explained`].
pub const TESTED_WRITES: u64 = 20;
/// Distinct blocks those writes must come from.
pub const TESTED_BLOCKS: u64 = 5;

/// A claim about a name, each earned by its own check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NameGrade {
    /// Name and type from source that recompiles to the code hash.
    Build,
    /// Name from a public read function that returns this one slot.
    Getter,
    /// Structure that agrees with every live write seen, among them enough
    /// that could have shown it wrong.
    Tested,
}

/// The name grades of one layout entry: any subset of the three, never
/// blended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NameGrades(u8);

impl NameGrades {
    const ALL: [NameGrade; 3] = [NameGrade::Build, NameGrade::Getter, NameGrade::Tested];

    /// No grade: the name is not printed as a name.
    pub const fn none() -> Self {
        Self(0)
    }

    /// The set of the given grades.
    pub fn of(grades: &[NameGrade]) -> Self {
        grades
            .iter()
            .fold(Self::none(), |set, grade| set.with(*grade))
    }

    /// The set with `grade` in it.
    pub fn with(self, grade: NameGrade) -> Self {
        Self(self.0 | 1 << grade as u8)
    }

    /// Whether the set holds `grade`.
    pub fn contains(self, grade: NameGrade) -> bool {
        self.0 & (1 << grade as u8) != 0
    }

    /// The grades both sets hold.
    pub fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Whether the set is empty.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The grades in the set, in print order.
    pub fn iter(self) -> impl Iterator<Item = NameGrade> {
        Self::ALL
            .into_iter()
            .filter(move |grade| self.contains(*grade))
    }
}

/// The ways a layout entry can be shown wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContradictionKind {
    /// A write changed bits of a covered slot that no value explains.
    UnexplainedBits,
    /// A write changed bits that two values both claim.
    DoubleExplained,
    /// A value is not a value of its type, such as a `bool` of 2.
    InvalidValue,
    /// A getter the entry is named after returned something else.
    GetterMismatch,
    /// Another layout for the same code hash describes the entry differently.
    Twin,
}

impl ContradictionKind {
    const NAMES: [(Self, &'static str); 5] = [
        (Self::UnexplainedBits, "unexplained_bits"),
        (Self::DoubleExplained, "double_explained"),
        (Self::InvalidValue, "invalid_value"),
        (Self::GetterMismatch, "getter_mismatch"),
        (Self::Twin, "twin"),
    ];

    /// The name used in the envelope file.
    pub fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(kind, _)| *kind == self)
            .map_or("", |(_, name)| name)
    }
}

/// One recorded contradiction.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Contradiction {
    /// What went wrong.
    pub kind: ContradictionKind,
    /// The top-level label of the entry it counts against.
    pub entry: String,
    /// The block of the write.
    pub block: u64,
    /// The block access index of the write.
    pub idx: u32,
    /// The account that was written.
    pub account: Address,
    /// The slot that was written.
    pub slot: U256,
    /// The bits in question.
    pub mask: U256,
}

/// Whether an envelope's file is still in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// No contradiction is recorded.
    Active,
    /// At least one entry was contradicted.
    Contradicted,
    /// A newer file replaced this one.
    Superseded,
}

/// Where one live write happened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The chain.
    pub chain_id: u64,
    /// The block number.
    pub block: u64,
    /// The block access index.
    pub idx: u32,
    /// The account that was written.
    pub account: Address,
    /// The slot that was written.
    pub slot: U256,
}

/// What one look at live data showed about a layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    /// Where it was seen.
    pub at: Seen,
    /// What it showed.
    pub finding: Finding,
}

/// The result of holding a layout against one write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// The layout says nothing about the slot. A layout may be partial, so
    /// this counts toward completeness and is no contradiction.
    Uncovered,
    /// Every changed bit was explained by exactly one valid value.
    Explained {
        /// The names of the values at the slot.
        entries: Vec<String>,
        /// Those among them that another write of this kind could have shown
        /// wrong. A plain number, raw bytes or an address agree with nearly
        /// whatever is written, so a file of nothing else would explain every bit and say nothing.
        telling: Vec<String>,
        /// Whether the old slot value was known. Only telling writes with one
        /// count toward `tested`.
        old_known: bool,
    },
    /// The layout is wrong about the slot.
    Contradicted {
        /// How.
        kind: ContradictionKind,
        /// The names of the values at the slot.
        entries: Vec<String>,
        /// The bits in question.
        mask: U256,
    },
}

impl Decoded {
    /// How these values show their layout wrong, and the bits in question.
    /// `None` when every changed bit has exactly one valid value.
    pub fn contradiction(&self) -> Option<(ContradictionKind, U256)> {
        if !self.double_explained.is_zero() {
            return Some((ContradictionKind::DoubleExplained, self.double_explained));
        }
        if let Some(value) = self.values.iter().find(|value| !value.valid) {
            let mask = ones(value.bits) << usize::from(value.lo);
            return Some((ContradictionKind::InvalidValue, mask));
        }
        (!self.unexplained.is_zero())
            .then_some((ContradictionKind::UnexplainedBits, self.unexplained))
    }
}

impl Decoded {
    /// The names whose type the write could have shown wrong and did not.
    ///
    /// Either an address or text is the key of the value, or the value has a
    /// form that few words have and it changed: a `bool`, or text.
    ///
    /// A value that is said to be an address never tells, under any key. Every
    /// number below 2^160 is one, and the amounts of most tokens are below
    /// that. As a key a number has to be above 2^128 to pass for an address,
    /// for the slot is hashed from it and few numbers used as keys are.
    fn telling(&self, located: &Located) -> Vec<String> {
        let keys: Vec<&[u8]> = located
            .path
            .iter()
            .flat_map(|path| path.steps())
            .filter_map(|step| match step {
                Step::Key { key, .. } => Some(&key[..]),
                _ => None,
            })
            .collect();
        let tells = |hit: &&Hit| {
            if hit.kind == ValueKind::Address {
                return false;
            }
            let keyed = hit.keys.iter().zip(&keys).any(|(kind, key)| match kind {
                ValueKind::Address => is_wide(key),
                ValueKind::String | ValueKind::Bytes => key.len() != 32,
                _ => false,
            });
            let value = self
                .values
                .iter()
                .find(|value| value.lo == hit.lo && value.label == hit.label);
            keyed
                || value.is_some_and(|value| {
                    let either = |of: fn(&[u8]) -> bool| {
                        of(&value.new) || value.old.as_ref().is_some_and(|old| of(old))
                    };
                    value.changed == Some(true)
                        && match value.kind {
                            ValueKind::Bool => true,
                            ValueKind::String | ValueKind::Bytes => {
                                hit.is_text() && either(|text| text.len() > 8)
                            }
                            _ => false,
                        }
                })
        };
        let hits = located.hits.iter().filter(tells);
        hits.map(Hit::name).collect()
    }
}

/// The names of the values at a slot.
fn names(located: &Located) -> Vec<String> {
    located.hits.iter().map(Hit::name).collect()
}

/// Whether a big-endian number needs more than 128 bits.
fn is_wide(bytes: &[u8]) -> bool {
    let end = bytes.len().saturating_sub(16);
    bytes[..end].iter().any(|byte| *byte != 0)
}

impl Observation {
    /// Holds a layout's reading of one write against the write itself.
    ///
    /// With no known old value the changed bits are the non-zero bits of the
    /// new value, so a set bit that the layout leaves unnamed in a slot it
    /// claims to describe is a contradiction either way.
    pub fn of_write(at: Seen, located: &Located, decoded: &Decoded, old_known: bool) -> Self {
        let finding = match decoded.contradiction() {
            _ if located.hits.is_empty() => Finding::Uncovered,
            Some((kind, mask)) => return Self::wrong(at, kind, mask, located),
            None => Finding::Explained {
                entries: names(located),
                telling: decoded.telling(located),
                old_known,
            },
        };
        Self { at, finding }
    }

    /// A write showed every value at a slot wrong, in the way
    /// [`Decoded::contradiction`] says.
    pub fn wrong(at: Seen, kind: ContradictionKind, mask: U256, located: &Located) -> Self {
        Self {
            at,
            finding: Finding::Contradicted {
                kind,
                entries: names(located),
                mask,
            },
        }
    }

    /// A getter the entry is named after did not return the entry's slot.
    pub fn getter_mismatch(at: Seen, entry: &EntryPath) -> Self {
        Self {
            at,
            finding: Finding::Contradicted {
                kind: ContradictionKind::GetterMismatch,
                entries: [entry.name()].into(),
                mask: U256::ZERO,
            },
        }
    }

    /// Another layout for the same code hash describes the entry differently.
    pub fn twin(entry: &EntryPath) -> Self {
        Self {
            at: Seen::default(),
            finding: Finding::Contradicted {
                kind: ContradictionKind::Twin,
                entries: [entry.name()].into(),
                mask: U256::ZERO,
            },
        }
    }
}

/// The top-level label of a name.
fn top_label(name: &str) -> &str {
    name.split('.').next().unwrap_or_default()
}

/// Why bytes are not an envelope, or why an envelope does not belong to a
/// layout.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EnvelopeError {
    /// Not JSON, or not the shape of an envelope.
    #[error("not a layout envelope: {0}")]
    Json(String),
    /// The envelope names another Layout File.
    #[error("the envelope is for layout {expected}, the file given is {found}")]
    OtherLayout {
        /// The id in the envelope.
        expected: B256,
        /// The id of the file.
        found: B256,
    },
    /// The envelope claims compiler evidence for an entry a compiler cannot
    /// have emitted.
    #[error(
        "entry `{0}` has a baseSlotDerivation, so no compiler emitted it: list it under build.hand_written"
    )]
    DerivedEntry(String),
}

/// The strongest claim an envelope still makes, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Strength {
    /// Compiler output of which some entry was shown wrong, by a live write,
    /// a getter or a twin. The other entries keep their grade.
    BuildInDoubt,
    /// Structure that agrees with every live write seen.
    Tested,
    /// Names from public read functions.
    Getter,
    /// Compiler output that nothing disagrees with.
    Build,
}

/// What an envelope is worth next to another for the same code. The larger
/// one is the better evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Standing {
    /// The strongest claim.
    pub best: Strength,
    /// The live writes the layout explained.
    pub named: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Build {
    source: String,
    /// The match quality the source reports. Only `exact` gives a grade.
    quality: String,
    twins: Vec<B256>,
    /// Entries a person added to the compiler's output.
    hand_written: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Getter {
    selector: [u8; 4],
    kind: String,
    probed_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct EntryEvidence {
    getter: Option<Getter>,
    writes: u64,
    blocks: u64,
    contradictions: u64,
    last_block: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Live {
    chain_id: u64,
    from: u64,
    to: u64,
    writes: u64,
    named: u64,
    uncovered: u64,
    contradictions: u64,
}

/// The evidence for one Layout File: what each entry has earned and every
/// contradiction recorded against it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutEnvelope {
    layout: LayoutId,
    code_hash: B256,
    part: PartRole,
    build: Option<Build>,
    entries: BTreeMap<String, EntryEvidence>,
    live: Option<Live>,
    contradictions: Vec<Contradiction>,
    superseded: bool,
}

impl LayoutEnvelope {
    /// An envelope with no evidence in it, for a file nothing is known about.
    pub fn empty(layout: LayoutId, code_hash: B256, part: PartRole) -> Self {
        Self {
            layout,
            code_hash,
            part,
            build: None,
            entries: BTreeMap::new(),
            live: None,
            contradictions: Vec::new(),
            superseded: false,
        }
    }

    /// An envelope for the same file with none of the evidence.
    pub fn without_evidence(&self) -> Self {
        Self::empty(self.layout, self.code_hash, self.part)
    }

    /// The same evidence, for this part of an account.
    #[must_use]
    pub fn with_part(self, part: PartRole) -> Self {
        Self { part, ..self }
    }

    /// Parses an envelope file.
    pub fn parse(json: &[u8]) -> Result<Self, EnvelopeError> {
        let raw: RawEnvelope =
            serde_json::from_slice(json).map_err(|error| EnvelopeError::Json(error.to_string()))?;
        raw.check().map_err(EnvelopeError::Json)
    }

    /// The Layout File this evidence is about.
    pub fn layout(&self) -> LayoutId {
        self.layout
    }

    /// The code this evidence was gathered for.
    pub fn code_hash(&self) -> B256 {
        self.code_hash
    }

    /// How well the source matched the code, when a compiler made the file.
    pub fn build_match(&self) -> Option<&str> {
        self.build.as_ref().map(|build| build.quality.as_str())
    }

    /// Notes which other layouts a compiler gave for the same code, and takes
    /// the grades from the entries of `layout` that any of them describes
    /// differently. The others keep theirs.
    ///
    /// `twins` are all there are now, so what was noted of one that is no
    /// longer among them is dropped. The same twins give the same envelope,
    /// in whatever order they were found.
    pub fn with_twins(mut self, layout: &Layout, twins: &[&Layout]) -> Self {
        let Some(build) = &mut self.build else {
            return self;
        };
        let twins: BTreeMap<B256, &Layout> = twins
            .iter()
            .map(|twin| (twin.id().0, *twin))
            .filter(|(id, _)| *id != layout.id().0)
            .collect();
        build.twins = twins.keys().copied().collect();
        self.contradictions
            .retain(|known| known.kind != ContradictionKind::Twin);
        twins
            .values()
            .flat_map(|twin| layout.differing(twin))
            .collect::<BTreeSet<&str>>()
            .into_iter()
            .fold(self, |envelope, entry| {
                envelope.record(&Observation::twin(&EntryPath::named(entry)))
            })
    }

    /// What the evidence as a whole is worth next to that for another layout
    /// of the same code. `None` when no entry of `layout` has a grade left,
    /// or a newer file replaced this one: then it names nothing.
    pub fn standing(&self, layout: &Layout) -> Option<Standing> {
        if self.superseded {
            return None;
        }
        let of = |names: &mut dyn Iterator<Item = &str>| {
            names.fold(NameGrades::none(), |all, name| {
                self.name_grades(name).iter().fold(all, NameGrades::with)
            })
        };
        let grades = of(&mut layout
            .labels()
            .chain(self.entries.keys().map(String::as_str)));
        let live = self.live.unwrap_or_default();
        let sound = self.contradictions.is_empty() && live.contradictions == 0;
        let best = if grades.contains(NameGrade::Build) && sound {
            Strength::Build
        } else if grades.contains(NameGrade::Getter) {
            Strength::Getter
        } else if grades.contains(NameGrade::Tested) {
            Strength::Tested
        } else if grades.contains(NameGrade::Build) {
            Strength::BuildInDoubt
        } else {
            return None;
        };
        Some(Standing {
            best,
            named: live.named,
        })
    }

    /// The same evidence with the live writes of `run` in place of those it
    /// had, for they can be the same writes. What was ever shown wrong stays.
    pub fn retested(mut self, run: &Self) -> Self {
        for evidence in self.entries.values_mut() {
            *evidence = EntryEvidence {
                getter: evidence.getter.take(),
                contradictions: evidence.contradictions,
                ..EntryEvidence::default()
            };
        }
        for (name, new) in &run.entries {
            let evidence = self.entries.entry(name.clone()).or_default();
            evidence.writes = new.writes;
            evidence.blocks = new.blocks;
            evidence.last_block = new.last_block;
            evidence.contradictions = evidence.contradictions.max(new.contradictions);
        }
        self.live = run.live;
        for new in &run.contradictions {
            let is_known =
                |known: &Contradiction| known.kind == new.kind && known.entry == new.entry;
            if !self.contradictions.iter().any(is_known) {
                self.contradictions.push(new.clone());
            }
        }
        self
    }

    /// Checks that the envelope belongs to `layout`, or to one of the files
    /// it was joined from, and claims nothing that file rules out.
    pub fn check(&self, layout: &Layout) -> Result<(), EnvelopeError> {
        if !layout.parts().contains(&self.layout) {
            return Err(EnvelopeError::OtherLayout {
                expected: self.layout.0,
                found: layout.id().0,
            });
        }
        if let Some(build) = &self.build {
            // The EIP forbids `baseSlotDerivation` on compiler-assigned
            // slots, so an entry that has one was written by hand.
            if let Some(entry) = layout
                .derived_entries(self.layout)
                .find(|entry| !build.hand_written.iter().any(|listed| listed == entry))
            {
                return Err(EnvelopeError::DerivedEntry(entry.into()));
            }
        }
        Ok(())
    }

    /// Whether an exact build gave the top-level entry with this label. It
    /// can still have no grade: see [`Self::name_grades`].
    pub fn is_built(&self, label: &str) -> bool {
        self.build.as_ref().is_some_and(|build| {
            build.quality == "exact" && !build.hand_written.iter().any(|listed| listed == label)
        })
    }

    /// The name grades a value has earned, by its labels joined with `.`. One
    /// contradiction against its top-level entry clears all of them.
    pub fn name_grades(&self, name: &str) -> NameGrades {
        let top = top_label(name);
        if self
            .contradictions
            .iter()
            .any(|contradiction| contradiction.entry == top)
        {
            return NameGrades::none();
        }
        let mut grades = NameGrades::none();
        if self.is_built(top) {
            grades = grades.with(NameGrade::Build);
        }
        if let Some(evidence) = self.entries.get(name) {
            if evidence
                .getter
                .as_ref()
                .is_some_and(|getter| getter.kind == "identity")
            {
                grades = grades.with(NameGrade::Getter);
            }
            if evidence.writes >= TESTED_WRITES
                && evidence.blocks >= TESTED_BLOCKS
                && evidence.contradictions == 0
            {
                grades = grades.with(NameGrade::Tested);
            }
        }
        grades
    }

    /// Folds one observation into the evidence. The fold is pure: the same
    /// observations in the same order give the same envelope.
    ///
    /// Every contradiction is counted against its entries, and the first of
    /// each kind against each top-level entry is kept as the example. One is
    /// enough to take an entry's grades away, so the list stays as short as
    /// the layout however many writes disagree with it.
    pub fn record(mut self, seen: &Observation) -> Self {
        let at = seen.at;
        let is_write = !matches!(
            seen.finding,
            Finding::Contradicted {
                kind: ContradictionKind::Twin | ContradictionKind::GetterMismatch,
                ..
            }
        );
        if is_write {
            let live = self.live.get_or_insert(Live {
                chain_id: at.chain_id,
                from: at.block,
                to: at.block,
                ..Live::default()
            });
            live.from = live.from.min(at.block);
            live.to = live.to.max(at.block);
            live.writes += 1;
            match &seen.finding {
                Finding::Uncovered => live.uncovered += 1,
                Finding::Explained { .. } => live.named += 1,
                Finding::Contradicted { .. } => live.contradictions += 1,
            }
        }
        match &seen.finding {
            Finding::Uncovered => {}
            Finding::Explained {
                telling, old_known, ..
            } => {
                for entry in telling.iter().filter(|_| *old_known) {
                    let evidence = self.entries.entry(entry.clone()).or_default();
                    evidence.writes += 1;
                    if evidence.last_block != Some(at.block) {
                        evidence.blocks += 1;
                        evidence.last_block = Some(at.block);
                    }
                }
            }
            Finding::Contradicted {
                kind,
                entries,
                mask,
            } => {
                for entry in entries {
                    // A twin is no live write, and it can go away again.
                    if *kind != ContradictionKind::Twin {
                        self.entries
                            .entry(entry.clone())
                            .or_default()
                            .contradictions += 1;
                    }
                    let top = top_label(entry);
                    let known = self
                        .contradictions
                        .iter()
                        .any(|known| known.kind == *kind && known.entry == top);
                    if known {
                        continue;
                    }
                    self.contradictions.push(Contradiction {
                        kind: *kind,
                        entry: top.into(),
                        block: at.block,
                        idx: at.idx,
                        account: at.account,
                        slot: at.slot,
                        mask: *mask,
                    });
                }
            }
        }
        self
    }

    /// The first contradiction of each kind against each top-level entry,
    /// oldest first.
    pub fn contradictions(&self) -> &[Contradiction] {
        &self.contradictions
    }

    /// Whether the file is still in use.
    pub fn status(&self) -> Status {
        if self.superseded {
            Status::Superseded
        } else if self.contradictions.is_empty() {
            Status::Active
        } else {
            Status::Contradicted
        }
    }

    /// The envelope file, as RFC 8785 canonical JSON.
    pub fn to_json(&self) -> Vec<u8> {
        let entries: serde_json::Map<String, Value> = self
            .entries
            .iter()
            .map(|(name, evidence)| {
                let mut entry = json!({ "live": {
                    "writes": evidence.writes,
                    "blocks": evidence.blocks,
                    "contradictions": evidence.contradictions,
                    "last_block": evidence.last_block,
                } });
                if let Some(getter) = &evidence.getter {
                    entry["getter"] = json!({
                        "selector": hex::encode_prefixed(getter.selector),
                        "kind": getter.kind,
                        "probed_at": getter.probed_at,
                    });
                }
                (name.clone(), entry)
            })
            .collect();
        let contradictions: Vec<Value> = self
            .contradictions
            .iter()
            .map(|contradiction| {
                json!({
                    "kind": contradiction.kind.name(),
                    "entry": contradiction.entry,
                    "block": contradiction.block,
                    "idx": contradiction.idx,
                    "account": format!("{:#x}", contradiction.account),
                    "slot": format!("{:#x}", contradiction.slot),
                    "mask": format!("{:#x}", contradiction.mask),
                })
            })
            .collect();
        let mut envelope = json!({
            "envelope": 1,
            "layout": format!("{:#x}", self.layout.0),
            "code_hash": format!("{:#x}", self.code_hash),
            "part": match self.part {
                PartRole::Account => "account",
                PartRole::Proxy => "proxy",
                PartRole::Implementation => "implementation",
            },
            "entries": entries,
            "contradictions": contradictions,
            "status": match self.status() {
                Status::Active => "active",
                Status::Contradicted => "contradicted",
                Status::Superseded => "superseded",
            },
        });
        if let Some(build) = &self.build {
            envelope["build"] = json!({
                "source": build.source,
                "match": build.quality,
                "twins": build.twins.iter().map(|twin| format!("{twin:#x}")).collect::<Vec<_>>(),
                "hand_written": build.hand_written,
            });
        }
        if let Some(live) = &self.live {
            envelope["live"] = json!({
                "chain_id": live.chain_id,
                "from": live.from,
                "to": live.to,
                "writes": live.writes,
                "named": live.named,
                "uncovered": live.uncovered,
                "contradictions": live.contradictions,
            });
        }
        jcs::canonical(&envelope)
    }

    /// `keccak256` of [`LayoutEnvelope::to_json`]: what a Stream header pins
    /// when grades were read from this envelope.
    pub fn digest(&self) -> B256 {
        keccak256(self.to_json())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEnvelope {
    envelope: u64,
    layout: String,
    code_hash: String,
    part: String,
    build: Option<RawBuild>,
    #[serde(default)]
    entries: BTreeMap<String, RawEntryEvidence>,
    live: Option<RawLive>,
    #[serde(default)]
    contradictions: Vec<RawContradiction>,
    status: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBuild {
    source: String,
    #[serde(rename = "match")]
    quality: String,
    #[serde(default)]
    twins: Vec<String>,
    #[serde(default)]
    hand_written: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntryEvidence {
    getter: Option<RawGetter>,
    live: Option<RawEntryLive>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGetter {
    selector: String,
    kind: String,
    probed_at: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEntryLive {
    writes: u64,
    blocks: u64,
    contradictions: u64,
    last_block: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLive {
    chain_id: u64,
    from: u64,
    to: u64,
    writes: u64,
    named: u64,
    uncovered: u64,
    contradictions: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawContradiction {
    kind: String,
    entry: String,
    block: u64,
    idx: u32,
    account: String,
    slot: String,
    mask: String,
}

fn fixed<const N: usize>(text: &str, what: &str) -> Result<[u8; N], String> {
    let mut out = [0u8; N];
    text.strip_prefix("0x")
        .filter(|digits| digits.len() == 2 * N)
        .and_then(|digits| hex::decode_to_slice(digits, &mut out).ok())
        .map(|()| out)
        .ok_or_else(|| {
            format!(
                "`{what}` must be 0x and {} hex digits, found `{text}`",
                2 * N
            )
        })
}

fn quantity(text: &str, what: &str) -> Result<U256, String> {
    text.strip_prefix("0x")
        .and_then(|digits| U256::from_str_radix(digits, 16).ok())
        .ok_or_else(|| format!("`{what}` must be a 0x hex number, found `{text}`"))
}

impl RawEnvelope {
    fn check(self) -> Result<LayoutEnvelope, String> {
        if self.envelope != 1 {
            return Err(format!("`envelope` must be 1, found {}", self.envelope));
        }
        let part = match self.part.as_str() {
            "account" => PartRole::Account,
            "proxy" => PartRole::Proxy,
            "implementation" => PartRole::Implementation,
            other => {
                return Err(format!(
                    "`part` must be account, proxy or implementation, found `{other}`"
                ));
            }
        };
        let superseded = match self.status.as_str() {
            "active" | "contradicted" => false,
            "superseded" => true,
            other => {
                return Err(format!(
                    "`status` must be active, contradicted or superseded, found `{other}`"
                ));
            }
        };
        let build = self
            .build
            .map(|build| {
                Ok::<_, String>(Build {
                    source: build.source,
                    quality: build.quality,
                    twins: build
                        .twins
                        .iter()
                        .map(|twin| fixed::<32>(twin, "twins").map(B256::from))
                        .collect::<Result<_, _>>()?,
                    hand_written: build.hand_written,
                })
            })
            .transpose()?;
        let entries = self
            .entries
            .into_iter()
            .map(|(name, raw)| {
                let live = raw.live.unwrap_or(RawEntryLive {
                    writes: 0,
                    blocks: 0,
                    contradictions: 0,
                    last_block: None,
                });
                let getter = raw
                    .getter
                    .map(|getter| {
                        Ok::<_, String>(Getter {
                            selector: fixed::<4>(&getter.selector, "selector")?,
                            kind: getter.kind,
                            probed_at: getter.probed_at,
                        })
                    })
                    .transpose()?;
                Ok((
                    name,
                    EntryEvidence {
                        getter,
                        writes: live.writes,
                        blocks: live.blocks,
                        contradictions: live.contradictions,
                        last_block: live.last_block,
                    },
                ))
            })
            .collect::<Result<_, String>>()?;
        let contradictions = self
            .contradictions
            .into_iter()
            .map(|raw| {
                let kind = ContradictionKind::NAMES
                    .iter()
                    .find(|(_, name)| *name == raw.kind)
                    .map(|(kind, _)| *kind)
                    .ok_or_else(|| format!("unknown contradiction kind `{}`", raw.kind))?;
                Ok(Contradiction {
                    kind,
                    entry: raw.entry,
                    block: raw.block,
                    idx: raw.idx,
                    account: Address::from(fixed::<20>(&raw.account, "account")?),
                    slot: quantity(&raw.slot, "slot")?,
                    mask: quantity(&raw.mask, "mask")?,
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(LayoutEnvelope {
            layout: LayoutId(B256::from(fixed::<32>(&self.layout, "layout")?)),
            code_hash: B256::from(fixed::<32>(&self.code_hash, "code_hash")?),
            part,
            build,
            entries,
            live: self.live.map(|live| Live {
                chain_id: live.chain_id,
                from: live.from,
                to: live.to,
                writes: live.writes,
                named: live.named,
                uncovered: live.uncovered,
                contradictions: live.contradictions,
            }),
            contradictions,
            superseded,
        })
    }
}
