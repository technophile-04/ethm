//! The slot formulas in both directions, and value decoding.
//!
//! [`Layout::slot_of`] goes from a name to a place, [`Layout::locate`] from a
//! place to the innermost values that sit there, and [`Layout::decode`] reads
//! those values out of a slot and says which bits they explain. The rules
//! themselves are in the layout's compiled places; this module walks them.

use alloc::{string::String, vec::Vec};

use alloy_primitives::{Bytes, U256};

use crate::{
    layout::{Layout, LayoutId},
    path::{SlotPath, Step},
    place::{Behind, Leaf, Part, Place, Read, Stride, is_padded},
};

/// How a value is shown. The tags are part of the Fact format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ValueKind {
    /// An unsigned integer.
    Uint,
    /// A two's complement signed integer.
    Int,
    /// An address.
    Address,
    /// `false` or `true`.
    Bool,
    /// Raw bytes.
    Bytes,
    /// UTF-8 text.
    String,
    /// The length of a dynamic array, or of a string or bytes value whose
    /// content sits in other slots.
    Length,
}

/// The name of a value: labels from the top-level entry down, with the
/// mapping keys and array indices that select one element.
///
/// Keys and indices are counted separately, outermost first, as the EIP
/// counts `{key[N]}` and `{index[N]}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntryPath {
    /// The top-level label, then struct member and bit range labels.
    pub labels: Vec<String>,
    /// One key per mapping level: the 32-byte ABI word of a value-type key,
    /// or the bytes of a `string` or `bytes` key.
    pub keys: Vec<Bytes>,
    /// One index per array level.
    pub indices: Vec<U256>,
}

impl EntryPath {
    /// A path of labels only, as the EIP writes a storage reference:
    /// `spendingLimit.dailyLimit`.
    pub fn named(path: &str) -> Self {
        Self {
            labels: path.split('.').map(String::from).collect(),
            ..Self::default()
        }
    }

    /// Adds the key of the next mapping level.
    pub fn key(mut self, key: impl Into<Bytes>) -> Self {
        self.keys.push(key.into());
        self
    }

    /// Adds a value-type key as its 32-byte word.
    pub fn word_key(self, key: U256) -> Self {
        self.key(Bytes::copy_from_slice(&key.to_be_bytes::<32>()))
    }

    /// Adds the index of the next array level.
    pub fn index(mut self, index: u64) -> Self {
        self.indices.push(U256::from(index));
        self
    }

    /// The labels joined by `.`, which is the name evidence is kept under.
    pub fn name(&self) -> String {
        self.labels.join(".")
    }
}

/// Why a name has no place in a layout.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    /// The layout has no entry, member or bit range with this label.
    #[error("the layout has no `{0}`")]
    UnknownLabel(String),
    /// The name stops at a mapping or runs past the last one.
    #[error("the name gives {given} keys, and reaching the value takes {used}")]
    Keys {
        /// Keys in the name.
        given: usize,
        /// Mapping levels crossed.
        used: usize,
    },
    /// The name gives more labels or indices than the types use.
    #[error("the name has parts left over after its value: {0}")]
    LeftOver(&'static str),
    /// A key is not a valid value of the mapping's key type.
    #[error("key {0} is not a value of the mapping's key type")]
    Key(usize),
    /// An index is past the most elements the array can hold.
    #[error("index {index} is past the {length} elements of the array")]
    Index {
        /// The index given.
        index: U256,
        /// The most elements the array can hold.
        length: u64,
    },
}

/// The innermost values at one slot, as [`Layout::locate`] found them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    /// The Slot Path of the slot. `None` when the slot is not in the layout
    /// and no path was given.
    pub path: Option<SlotPath>,
    /// Every innermost value with bits in the slot. Empty when the layout
    /// says nothing about it.
    pub hits: Vec<Hit>,
}

/// One innermost value of a layout at a slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// The Layout File the entry was read from.
    pub layout: LayoutId,
    /// The labels from the top-level entry down to this value.
    pub label: Vec<String>,
    /// How to show each mapping key on the way, outermost first.
    pub keys: Vec<ValueKind>,
    /// The array indices on the way, outermost first.
    pub indices: Vec<U256>,
    /// How the value is shown.
    pub kind: ValueKind,
    /// The lowest bit of the value, counted from the least significant bit
    /// of the slot.
    pub lo: u16,
    /// The width of the value in bits.
    pub bits: u16,
    /// The enum member names of the value's type, in order from 0.
    pub enum_values: Vec<String>,
    /// The bits of the slot this value explains. Wider than the value itself
    /// in Vyper, where a value has its slot to itself.
    mask: U256,
    read: Read,
}

impl Hit {
    /// The labels joined by `.`: the name evidence is kept under.
    pub fn name(&self) -> String {
        self.label.join(".")
    }

    /// Whether the value is the start of a Solidity `string` or `bytes`,
    /// whose length and content have to fit each other.
    pub(crate) fn is_text(&self) -> bool {
        self.read == Read::SolidityHead
    }
}

/// The values of one slot write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    /// One value per hit, sorted by lowest bit.
    pub values: Vec<NamedValue>,
    /// Changed bits that exactly one value covers.
    pub explained: U256,
    /// Changed bits that no value covers.
    pub unexplained: U256,
    /// Changed bits that more than one value covers.
    pub double_explained: U256,
}

/// One named value read out of a slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedValue {
    /// The labels from the top-level entry down to this value.
    pub label: Vec<String>,
    /// How the value is shown.
    pub kind: ValueKind,
    /// The lowest bit, counted from the least significant bit of the slot.
    pub lo: u16,
    /// The width in bits.
    pub bits: u16,
    /// The new value, big-endian. For [`ValueKind::String`] and a short
    /// [`ValueKind::Bytes`] this is the content.
    pub new: Bytes,
    /// The old value, when the old slot value is known and holds one.
    pub old: Option<Bytes>,
    /// Whether the value changed. `None` when the old value is unknown.
    pub changed: Option<bool>,
    /// `false` when the bytes are not a value of the type, such as a `bool`
    /// of 2 or text that is not UTF-8. `new` then holds the stored bytes.
    pub valid: bool,
    /// The enum member name of the new value, when its type lists one.
    pub enum_name: Option<String>,
}

impl NamedValue {
    /// The labels joined by `.`: the name evidence is kept under.
    pub fn name(&self) -> String {
        self.label.join(".")
    }
}

pub(crate) fn ones(bits: u16) -> U256 {
    if bits >= 256 {
        U256::MAX
    } else {
        (U256::from(1) << usize::from(bits)) - U256::from(1)
    }
}

impl Layout {
    /// Forward: the Slot Path of the slot where a named value starts.
    ///
    /// The name may stop at a struct, an array or a mapping, and the path is
    /// then the place where that begins. A dynamic array with no index gives
    /// its length slot, and a `string` or `bytes` value gives the slot that
    /// holds its length or its short content.
    pub fn slot_of(&self, name: &EntryPath) -> Result<SlotPath, PathError> {
        let mut labels = name.labels.iter();
        let top = labels.next().map(String::as_str).unwrap_or_default();
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.label == top)
            .ok_or_else(|| PathError::UnknownLabel(top.into()))?;
        let mut path = entry.path();
        let mut place = &self.places[entry.place];
        let mut keys = name.keys.iter().enumerate();
        let mut indices = name.indices.iter();
        loop {
            if let Behind::Mapping { key, value } = &place.behind {
                let Some((position, bytes)) = keys.next() else {
                    break;
                };
                if !key.fits(bytes) {
                    return Err(PathError::Key(position));
                }
                path = match key.enc.bytes() {
                    None => path.word_key(U256::from_be_slice(bytes), key.order),
                    Some(enc) => path.bytes_key(bytes, enc, key.order),
                };
                place = &self.places[*value];
                continue;
            }
            let Some((parts, hashed)) = place.inside() else {
                // Where nothing is declared in place, the value starts behind
                // the hash.
                if matches!(&place.behind, Behind::Data(parts) if place.here.is_empty() && !parts.is_empty())
                {
                    path = path.deref();
                }
                if let Some(label) = labels.next()
                    && !place.has_leaf(label)
                {
                    return Err(match place.shares {
                        Some(_) if !place.is_scalar() => PathError::UnknownLabel(label.clone()),
                        _ => PathError::LeftOver("labels"),
                    });
                }
                break;
            };
            let (at, next) = match parts {
                Inside::Members(members) => {
                    let Some(label) = labels.next() else { break };
                    members
                        .iter()
                        .find_map(|part| match part {
                            Part::Member {
                                label: known,
                                slot,
                                place,
                                ..
                            } if known == label => Some((U256::from(*slot), *place)),
                            _ => None,
                        })
                        .ok_or_else(|| PathError::UnknownLabel(label.clone()))?
                }
                Inside::Elements {
                    first,
                    elem,
                    shape,
                    length,
                } => {
                    let Some(index) = indices.next() else { break };
                    if let Some(length) = length.filter(|length| *index >= U256::from(*length)) {
                        return Err(PathError::Index {
                            index: *index,
                            length,
                        });
                    }
                    let (slot, _) = shape
                        .at(*index)
                        .ok_or(PathError::LeftOver("an index past the last storage slot"))?;
                    (slot.wrapping_add(U256::from(first)), elem)
                }
            };
            if hashed {
                path = path.deref();
            }
            path = path.plus(at);
            place = &self.places[next];
        }
        if labels.next().is_some() {
            return Err(PathError::LeftOver("labels"));
        }
        if indices.next().is_some() {
            return Err(PathError::LeftOver("indices"));
        }
        if let Some((used, _)) = keys.next() {
            return Err(PathError::Keys {
                given: name.keys.len(),
                used,
            });
        }
        Ok(path)
    }

    /// Inverse: the innermost values that sit at `slot`.
    ///
    /// With no path, only values at fixed positions can be found. With a
    /// path, its keys and derefs are followed through the layout's types, and
    /// a path the layout does not agree with finds nothing.
    ///
    /// The path that comes back is the one given when a hash backs it. A path
    /// with no hash in it is a bare slot number, so the entry's own path takes
    /// its place: an entry the file roots at an ERC-7201 namespace is located
    /// there, and never at the number that namespace hashes to.
    pub fn locate(&self, slot: U256, path: Option<&SlotPath>) -> Located {
        let stops = path.map_or_else(|| [Stop::fixed(slot)].into(), stops);
        let mut found = Located {
            path: None,
            hits: Vec::new(),
        };
        // The path is hashed once, here, and the walk below only compares.
        let Some(first) = stops
            .first()
            .filter(|_| stops.last().is_some_and(|last| last.at == slot))
        else {
            return found;
        };
        let mut walk = Walk {
            layout: self,
            stops: &stops,
            hits: Vec::new(),
            entry: 0,
            labels: Vec::new(),
            keys: Vec::new(),
            indices: Vec::new(),
        };
        let mut fixed = None;
        for (index, entry) in self.entries.iter().enumerate() {
            let place = &self.places[entry.place];
            if first.at < entry.slot || first.at - entry.slot >= U256::from(place.slots) {
                continue;
            }
            walk.entry = index;
            let before = walk.hits.len();
            walk.visit(place, entry.slot, entry.offset, 0);
            if fixed.is_none() && walk.hits.len() > before {
                fixed = Some(entry.path().plus(first.at - entry.slot));
            }
        }
        walk.hits.sort_by_key(|hit| hit.lo);
        let hashed = path.filter(|path| path.has_hash_step());
        found.path = hashed.cloned().or(fixed).or_else(|| path.cloned());
        found.hits = walk.hits;
        found
    }

    /// The label of the top-level entry that is declared at or across a slot,
    /// also when it is one, such as a mapping, that stores nothing there.
    pub fn label_at(&self, slot: U256) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| {
                let slots = U256::from(self.places[entry.place].slots.max(1));
                slot >= entry.slot && slot - entry.slot < slots
            })
            .map(|entry| entry.label.as_str())
    }

    /// The slot of every value that sits at a fixed position outside an
    /// array: top-level entries, struct members and the lengths of dynamic
    /// arrays, sorted. It is what to read for the current state of a contract.
    ///
    /// Array elements are left out. Compilers reserve space with arrays of
    /// unused slots, and a long array is not one value to look at.
    pub fn scalar_slots(&self) -> Vec<U256> {
        let mut slots = Vec::new();
        let mut rest: Vec<(&Place, U256)> = self
            .entries
            .iter()
            .map(|entry| (&self.places[entry.place], entry.slot))
            .collect();
        while let Some((place, at)) = rest.pop() {
            for part in &place.here {
                match part {
                    Part::Leaf { first, .. } => slots.push(at.wrapping_add(U256::from(*first))),
                    Part::Member { slot, place, .. } => {
                        rest.push((&self.places[*place], at.wrapping_add(U256::from(*slot))))
                    }
                    Part::Elements { .. } => {}
                }
            }
        }
        slots.sort_unstable();
        slots.dedup();
        slots
    }

    /// Reads the values at a located slot out of its new value, and out of
    /// its old value when that is known.
    ///
    /// The changed bits are `old ^ new`, or the non-zero bits of `new` when
    /// the old value is unknown. `explained`, `unexplained` and
    /// `double_explained` split them with no bit in two of the three.
    pub fn decode(&self, at: &Located, new: U256, old: Option<U256>) -> Decoded {
        let changed = old.map_or(new, |old| old ^ new);
        let mut once = U256::ZERO;
        let mut twice = U256::ZERO;
        let mut values = Vec::with_capacity(at.hits.len());
        for hit in &at.hits {
            twice |= once & hit.mask;
            once |= hit.mask;
            let (kind, new_bytes, valid) = hit.read(new);
            let old_bytes = old.and_then(|old| {
                let (old_kind, bytes, _) = hit.read(old);
                (old_kind == kind).then_some(bytes)
            });
            let enum_name = (kind == ValueKind::Uint && valid)
                .then(|| usize::try_from(U256::from_be_slice(&new_bytes)).ok())
                .flatten()
                .and_then(|value| hit.enum_values.get(value).cloned());
            values.push(NamedValue {
                label: hit.label.clone(),
                kind,
                lo: hit.lo,
                bits: hit.bits,
                changed: old.map(|old| !((old ^ new) & hit.mask).is_zero()),
                new: new_bytes,
                old: old_bytes,
                valid,
                enum_name,
            });
        }
        Decoded {
            values,
            explained: changed & once & !twice,
            unexplained: changed & !once,
            double_explained: changed & twice,
        }
    }
}

/// What a name has to choose from inside a place.
enum Inside<'a> {
    Members(&'a [Part]),
    Elements {
        first: u64,
        elem: usize,
        shape: Stride,
        length: Option<u64>,
    },
}

impl Place {
    /// The members or the elements of the place, and whether they sit behind
    /// the hash of its slot. `None` for a value with neither.
    fn inside(&self) -> Option<(Inside<'_>, bool)> {
        let of = |parts| Self::choice(parts);
        let behind = match &self.behind {
            Behind::Data(parts) => of(parts),
            _ => None,
        };
        of(&self.here)
            .map(|inside| (inside, false))
            .or_else(|| behind.map(|inside| (inside, true)))
    }

    fn choice(parts: &[Part]) -> Option<Inside<'_>> {
        parts.iter().find_map(|part| match part {
            Part::Leaf { .. } => None,
            Part::Member { .. } => Some(Inside::Members(parts)),
            Part::Elements {
                first,
                elem,
                shape,
                length,
            } => Some(Inside::Elements {
                first: *first,
                elem: *elem,
                shape: *shape,
                length: *length,
            }),
        })
    }

    fn has_leaf(&self, label: &str) -> bool {
        self.here.iter().any(
            |part| matches!(part, Part::Leaf { leaf, .. } if leaf.label.as_deref() == Some(label)),
        )
    }
}

/// A slot on the way along a path: the root or a hash, then the slot an
/// `Add` step moves to from there.
struct Stop<'a> {
    /// The hashing step that led here. `None` at the root.
    step: Option<&'a Step>,
    start: U256,
    at: U256,
}

impl Stop<'_> {
    fn fixed(slot: U256) -> Self {
        Self {
            step: None,
            start: slot,
            at: slot,
        }
    }
}

/// Folds a path once, keeping every slot it passes.
fn stops(path: &SlotPath) -> Vec<Stop<'_>> {
    let mut last = Stop::fixed(path.root().eval());
    let mut all = Vec::with_capacity(path.steps().len() + 1);
    for step in path.steps() {
        let at = step.apply(last.at);
        if matches!(step, Step::Add(_)) {
            last.at = at;
        } else {
            all.push(core::mem::replace(
                &mut last,
                Stop {
                    step: Some(step),
                    start: at,
                    at,
                },
            ));
        }
    }
    all.push(last);
    all
}

struct Walk<'a> {
    layout: &'a Layout,
    stops: &'a [Stop<'a>],
    hits: Vec<Hit>,
    entry: usize,
    labels: Vec<&'a str>,
    keys: Vec<ValueKind>,
    indices: Vec<U256>,
}

impl<'a> Walk<'a> {
    /// Finds the innermost values of `place`, which starts at `start`, that
    /// sit at stop number `stop` or behind it.
    fn visit(&mut self, place: &'a Place, start: U256, offset: u8, stop: usize) {
        self.parts(&place.here, start, offset, stop);
        let (Some(next), true) = (self.stops.get(stop + 1), self.stops[stop].at == start) else {
            return;
        };
        match (&place.behind, next.step) {
            (Behind::Data(parts), Some(Step::Deref)) => {
                self.parts(parts, next.start, 0, stop + 1);
            }
            (
                Behind::Mapping { key, value },
                Some(Step::Key {
                    key: bytes,
                    enc,
                    order,
                }),
            ) if *enc == key.enc && *order == key.order && key.fits(bytes) => {
                self.keys.push(key.kind);
                self.visit(&self.layout.places[*value], next.start, 0, stop + 1);
                self.keys.pop();
            }
            _ => {}
        }
    }

    fn parts(&mut self, parts: &'a [Part], start: U256, offset: u8, stop: usize) {
        let layout = self.layout;
        let relative = self.stops[stop].at.wrapping_sub(start);
        let last = stop + 1 == self.stops.len();
        for part in parts {
            match part {
                Part::Leaf { first, slots, leaf } => {
                    let first = U256::from(*first);
                    let inside = relative >= first
                        && slots.is_none_or(|slots| relative - first < U256::from(slots));
                    if last && inside {
                        self.push(leaf, offset);
                    }
                }
                Part::Member {
                    label,
                    slot,
                    offset,
                    place,
                } => {
                    let first = U256::from(*slot);
                    let place = &layout.places[*place];
                    if relative < first || relative - first >= U256::from(place.slots) {
                        continue;
                    }
                    self.labels.push(label);
                    self.visit(place, start.wrapping_add(first), *offset, stop);
                    self.labels.pop();
                }
                Part::Elements {
                    first,
                    elem,
                    shape,
                    length,
                } => {
                    let first = U256::from(*first);
                    if relative < first {
                        continue;
                    }
                    self.elements(*elem, *shape, *length, start.wrapping_add(first), stop);
                }
            }
        }
    }

    /// Visits the array elements with bits in the slot, for data that starts
    /// at `base`.
    fn elements(
        &mut self,
        elem: usize,
        shape: Stride,
        length: Option<u64>,
        base: U256,
        stop: usize,
    ) {
        let relative = self.stops[stop].at.wrapping_sub(base);
        let (index, count) = match shape {
            Stride::Packed(bytes) => {
                let per_slot = U256::from(32 / bytes);
                match relative.checked_mul(per_slot) {
                    Some(index) => (index, 32 / bytes),
                    None => return,
                }
            }
            Stride::Slots(slots) => (relative / U256::from(slots.max(1)), 1),
        };
        for index in (0..count).map(|position| index + U256::from(position)) {
            if length.is_some_and(|length| index >= U256::from(length)) {
                break;
            }
            let Some((slot, offset)) = shape.at(index) else {
                break;
            };
            self.indices.push(index);
            self.visit(
                &self.layout.places[elem],
                base.wrapping_add(slot),
                offset,
                stop,
            );
            self.indices.pop();
        }
    }

    fn push(&mut self, leaf: &Leaf, offset: u8) {
        let entry = &self.layout.entries[self.entry];
        let labels = core::iter::once(entry.label.as_str())
            .chain(self.labels.iter().copied())
            .chain(leaf.label.as_deref());
        let lo = leaf.lo + u16::from(offset) * 8;
        self.hits.push(Hit {
            layout: entry.source,
            label: labels.map(String::from).collect(),
            keys: self.keys.clone(),
            indices: self.indices.clone(),
            kind: leaf.kind,
            lo,
            bits: leaf.bits,
            enum_values: leaf.enums.clone(),
            mask: if leaf.whole {
                U256::MAX
            } else {
                ones(leaf.bits) << usize::from(lo)
            },
            read: leaf.read,
        });
    }
}

impl Hit {
    /// Reads this hit's value out of a slot value: how it is shown, its
    /// bytes, and whether they are a value of the type.
    fn read(&self, slot: U256) -> (ValueKind, Bytes, bool) {
        let word = slot.to_be_bytes::<32>();
        let field = |value: U256, bits: u16| {
            let bytes = usize::from(bits.div_ceil(8));
            Bytes::copy_from_slice(&value.to_be_bytes::<32>()[32 - bytes..])
        };
        match self.read {
            Read::Field => {
                let value = (slot >> usize::from(self.lo)) & ones(self.bits);
                // A Vyper value owns its whole slot, so a set bit beside the
                // value means the slot does not hold a value of the type.
                let beside = slot & self.mask & !(ones(self.bits) << usize::from(self.lo));
                let valid =
                    beside.is_zero() && (self.kind != ValueKind::Bool || value <= U256::from(1));
                (self.kind, field(value, self.bits), valid)
            }
            Read::VyperInt => {
                let value = slot & ones(self.bits);
                let valid = is_padded(ValueKind::Int, (self.bits / 8) as u8, slot);
                (self.kind, field(value, self.bits), valid)
            }
            Read::Length => (ValueKind::Length, Bytes::copy_from_slice(&word), true),
            Read::Data => (ValueKind::Bytes, Bytes::copy_from_slice(&word), true),
            Read::SolidityHead => {
                if word[31] & 1 == 1 {
                    // Long form: the slot holds 2 * length + 1. Anything
                    // under 32 bytes is stored in the short form.
                    let length: U256 = slot >> 1usize;
                    if length < U256::from(32) {
                        return (self.kind, Bytes::copy_from_slice(&word), false);
                    }
                    return (
                        ValueKind::Length,
                        Bytes::copy_from_slice(&length.to_be_bytes::<32>()),
                        true,
                    );
                }
                let length = usize::from(word[31] / 2);
                let well_formed = length <= 31 && word[length..31].iter().all(|byte| *byte == 0);
                if !well_formed {
                    return (self.kind, Bytes::copy_from_slice(&word), false);
                }
                let content = &word[..length];
                let valid = self.kind != ValueKind::String || core::str::from_utf8(content).is_ok();
                (self.kind, Bytes::copy_from_slice(content), valid)
            }
        }
    }
}
