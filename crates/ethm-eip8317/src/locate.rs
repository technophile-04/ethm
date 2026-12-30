//! The slot formulas in both directions, and value decoding.
//!
//! [`Layout::slot_of`] goes from a name to a place, [`Layout::locate`] from a
//! place to the innermost values that sit there, and [`Layout::decode`] reads
//! those values out of a slot and says which bits they explain.

use alloc::{string::String, vec::Vec};

use alloy_primitives::{Bytes, U256};

use crate::{
    layout::{Family, Kind, Layout, LayoutId, Scalar},
    path::{HashOrder, KeyEnc, SlotPath, Step, hash_key, hash_slot},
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
    /// An index is past the end of a fixed array.
    #[error("index {index} is past the {length} elements of the array")]
    Index {
        /// The index given.
        index: U256,
        /// The array's `length`.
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
    /// The top-level label.
    pub entry: String,
    /// Struct member and bit range labels below the entry.
    pub labels: Vec<String>,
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
        let mut name = self.entry.clone();
        for label in &self.labels {
            name.push('.');
            name.push_str(label);
        }
        name
    }
}

/// How a hit's value is read out of its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    /// `bits` bits from bit `lo`.
    Field,
    /// A Vyper `intN`, sign-extended to the whole slot.
    VyperInt,
    /// The whole slot as a length.
    Length,
    /// The base slot of a Solidity `string` or `bytes`.
    SolidityHead,
    /// One 32-byte slot of string or bytes content.
    Data,
}

/// The values of one slot write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    /// One value per hit, sorted by lowest bit.
    pub values: Vec<DecodedValue>,
    /// Changed bits that exactly one value covers.
    pub explained: U256,
    /// Changed bits that no value covers.
    pub unexplained: U256,
    /// Changed bits that more than one value covers.
    pub double_explained: U256,
}

/// One value read out of a slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedValue {
    /// The top-level label, then the labels below it.
    pub name: String,
    /// The labels below the entry.
    pub labels: Vec<String>,
    /// How the value is shown.
    pub kind: ValueKind,
    /// The lowest bit of the value in the slot.
    pub lo: u16,
    /// The width of the value in bits.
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

/// A mapping that can be reached without hashing, which is where a key search
/// starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappingRoot {
    /// The Slot Path of the mapping's own slot.
    pub path: SlotPath,
    /// The order the mapping hashes its key and slot in.
    pub order: HashOrder,
    /// How a key enters the hash.
    pub enc: KeyEnc,
    /// How a key is shown.
    pub key: ValueKind,
    /// The width of a value-type key in bytes.
    pub key_bytes: u8,
}

impl MappingRoot {
    /// Whether `key` is a 32-byte word the mapping can be keyed by: a value
    /// of its key type, padded as `abi.encode` pads it. A mapping keyed by a
    /// byte string takes no word.
    ///
    /// This is the check [`Layout::locate`] applies to a path, so a search
    /// that asks first never hashes a key the layout would then refuse.
    pub fn takes(&self, key: U256) -> bool {
        let decode = match self.key {
            ValueKind::Uint => Scalar::Uint,
            ValueKind::Int => Scalar::Int,
            ValueKind::Address => Scalar::Address,
            ValueKind::Bool => Scalar::Bool,
            ValueKind::Bytes => Scalar::Bytes,
            ValueKind::String | ValueKind::Length => return false,
        };
        self.enc == KeyEnc::Word && is_padded(decode, u64::from(self.key_bytes), key)
    }
}

/// The most mappings and arrays [`Layout::roots`] returns.
pub const ROOT_LIMIT: usize = 1024;
/// The most types [`Layout::roots`] walks into. Nested fixed arrays multiply,
/// so a file of a few lines can describe billions of places.
const VISIT_LIMIT: usize = 8192;

/// Where a layout's hashed storage starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roots {
    /// Every mapping reachable without a hash.
    pub mappings: Vec<MappingRoot>,
    /// The slot of every dynamic array whose data sits behind a hash.
    pub arrays: Vec<SlotPath>,
}

fn ones(bits: u16) -> U256 {
    if bits >= 256 {
        U256::MAX
    } else {
        (U256::from(1) << usize::from(bits)) - U256::from(1)
    }
}

fn kind_of(decode: Scalar) -> ValueKind {
    match decode {
        Scalar::Uint => ValueKind::Uint,
        Scalar::Int => ValueKind::Int,
        Scalar::Address => ValueKind::Address,
        Scalar::Bool => ValueKind::Bool,
        Scalar::Bytes => ValueKind::Bytes,
    }
}

/// Whether `word` is how `abi.encode` pads a value of this type.
fn is_padded(decode: Scalar, bytes: u64, word: U256) -> bool {
    let width = (bytes * 8) as usize;
    if width >= 256 {
        return decode != Scalar::Bool || word <= U256::from(1);
    }
    match decode {
        Scalar::Uint | Scalar::Address => word >> width == U256::ZERO,
        Scalar::Bool => word <= U256::from(1),
        Scalar::Int => {
            let high = word >> (width - 1);
            high == U256::ZERO || high == U256::MAX >> (width - 1)
        }
        Scalar::Bytes => word << width == U256::ZERO,
    }
}

impl Layout {
    /// How a mapping of this family hashes a key of type `key`.
    fn key_form(&self, key: usize, family: Family) -> (HashOrder, KeyEnc, ValueKind) {
        let order = match family {
            Family::Solidity => HashOrder::KeySlot,
            Family::Vyper | Family::VyperLegacy => HashOrder::SlotKey,
        };
        match &self.types[key].kind {
            Kind::Inplace { decode, .. } => (order, KeyEnc::Word, kind_of(*decode)),
            Kind::Bytes { string } => (
                order,
                // Solidity hashes the bytes as they are, Vyper their hash.
                if family == Family::Solidity {
                    KeyEnc::Raw
                } else {
                    KeyEnc::Hashed
                },
                if *string {
                    ValueKind::String
                } else {
                    ValueKind::Bytes
                },
            ),
            // `Layout::parse` allows no other key type.
            _ => (order, KeyEnc::Word, ValueKind::Bytes),
        }
    }

    fn key_fits(&self, key: usize, bytes: &[u8]) -> bool {
        match &self.types[key].kind {
            Kind::Inplace { decode, .. } => {
                bytes.len() == 32
                    && is_padded(*decode, self.types[key].bytes, U256::from_be_slice(bytes))
            }
            _ => true,
        }
    }

    /// The slot of element `index` relative to the start of an array's data,
    /// and its byte offset there.
    fn element(&self, elem: usize, family: Family, index: U256) -> Option<(U256, u8)> {
        let elem_bytes = self.types[elem].bytes;
        Some(match family {
            Family::Solidity if elem_bytes <= 32 => {
                let per_slot = U256::from(32 / elem_bytes);
                let offset = (index % per_slot).to::<u64>() * elem_bytes;
                (index / per_slot, offset as u8)
            }
            Family::VyperLegacy => (index, 0),
            _ => (index.checked_mul(U256::from(elem_bytes.div_ceil(32)))?, 0),
        })
    }

    /// Forward: the Slot Path of the slot where a named value starts.
    ///
    /// The name may stop at a struct, an array or a mapping, and the path is
    /// then the place where that begins. A dynamic array with no index gives
    /// its length slot, and a `string` or `bytes` value gives the slot that
    /// holds its length or its short content.
    pub fn slot_of(&self, entry: &EntryPath) -> Result<SlotPath, PathError> {
        let mut labels = entry.labels.iter();
        let top = labels.next().map(String::as_str).unwrap_or_default();
        let found = self
            .entries
            .iter()
            .find(|candidate| candidate.label == top)
            .ok_or_else(|| PathError::UnknownLabel(top.into()))?;
        let family = found.family;
        let mut path = found.path();
        let mut ty = found.ty;
        let mut keys = entry.keys.iter().enumerate();
        let mut indices = entry.indices.iter();
        loop {
            match &self.types[ty].kind {
                Kind::Inplace { .. } => break,
                Kind::Bytes { .. } => {
                    // Before Vyper 0.2.13 the declared slot holds nothing:
                    // the length sits behind its hash.
                    if family == Family::VyperLegacy {
                        path = path.deref();
                    }
                    break;
                }
                Kind::Bitfield { ranges } => {
                    if let Some(label) = labels.next()
                        && !ranges.iter().any(|range| range.label == *label)
                    {
                        return Err(PathError::UnknownLabel(label.clone()));
                    }
                    break;
                }
                Kind::Struct { members } => {
                    let Some(label) = labels.next() else { break };
                    let member = members
                        .iter()
                        .find(|member| member.label == *label)
                        .ok_or_else(|| PathError::UnknownLabel(label.clone()))?;
                    if family == Family::VyperLegacy {
                        path = path.deref();
                    }
                    path = path.plus(U256::from(member.slot));
                    ty = member.ty;
                }
                Kind::Array { elem, length } => {
                    let Some(index) = indices.next() else { break };
                    if *index >= U256::from(*length) {
                        return Err(PathError::Index {
                            index: *index,
                            length: *length,
                        });
                    }
                    if family == Family::VyperLegacy {
                        path = path.deref();
                    }
                    let (slot, _) = self.element(*elem, family, *index).unwrap_or_default();
                    path = path.plus(slot);
                    ty = *elem;
                }
                Kind::Mapping { key, value } => {
                    let Some((position, bytes)) = keys.next() else {
                        break;
                    };
                    if !self.key_fits(*key, bytes) {
                        return Err(PathError::Key(position));
                    }
                    let (order, enc, _) = self.key_form(*key, family);
                    path = match enc.bytes() {
                        None => path.word_key(U256::from_be_slice(bytes), order),
                        Some(enc) => path.bytes_key(bytes, enc, order),
                    };
                    ty = *value;
                }
                Kind::DynArray { elem } => {
                    let Some(index) = indices.next() else { break };
                    let (slot, _) = self
                        .element(*elem, family, *index)
                        .ok_or(PathError::LeftOver("an index past the last storage slot"))?;
                    path = if family == Family::Solidity {
                        path.deref().plus(slot)
                    } else {
                        // Vyper keeps the length first and the data after it.
                        path.plus(U256::from(1)).plus(slot)
                    };
                    ty = *elem;
                }
            }
        }
        if labels.next().is_some() {
            return Err(PathError::LeftOver("labels"));
        }
        if indices.next().is_some() {
            return Err(PathError::LeftOver("indices"));
        }
        let used = keys
            .next()
            .map_or(entry.keys.len(), |(position, _)| position);
        if used != entry.keys.len() {
            return Err(PathError::Keys {
                given: entry.keys.len(),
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
        let mut walk = Walk {
            layout: self,
            hits: Vec::new(),
            trail: Trail::default(),
        };
        let (target, steps) = match path {
            None => (slot, &[][..]),
            Some(path) if path.eval() == slot => match path.steps().split_first() {
                Some((Step::Add(n), rest)) => (path.root().eval().wrapping_add(*n), rest),
                _ => (path.root().eval(), path.steps()),
            },
            Some(_) => {
                return Located {
                    path: None,
                    hits: Vec::new(),
                };
            }
        };
        let mut fixed = None;
        for (index, entry) in self.entries.iter().enumerate() {
            let size = U256::from(self.slots(entry.ty, entry.family));
            if target < entry.slot || target - entry.slot >= size {
                continue;
            }
            walk.trail.entry = index;
            let before = walk.hits.len();
            walk.visit(
                entry.ty,
                entry.family,
                entry.slot,
                entry.offset,
                target,
                steps,
            );
            if fixed.is_none() && walk.hits.len() > before {
                fixed = Some(entry.path().plus(target - entry.slot));
            }
        }
        walk.hits.sort_by_key(|hit| hit.lo);
        let hashed = path.filter(|path| path.has_hash_step());
        Located {
            path: hashed.cloned().or(fixed).or_else(|| path.cloned()),
            hits: walk.hits,
        }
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
            values.push(DecodedValue {
                name: hit.name(),
                labels: hit.labels.clone(),
                kind,
                lo: hit.lo,
                bits: hit.bits,
                changed: old.map(|old| (old ^ new) & hit.mask != U256::ZERO),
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

    /// Where the layout's hashed storage starts: every mapping and every
    /// hashed dynamic array that sits at a position known from the file alone.
    ///
    /// The walk is in file order and stops at [`ROOT_LIMIT`] roots, so the
    /// same file always gives the same roots and no file gives more.
    pub fn roots(&self) -> Roots {
        let mut roots = Roots::default();
        let mut visits = VISIT_LIMIT;
        for entry in &self.entries {
            self.collect_roots(
                entry.ty,
                entry.family,
                entry.path(),
                0,
                &mut visits,
                &mut roots,
            );
        }
        roots
    }

    fn collect_roots(
        &self,
        ty: usize,
        family: Family,
        path: SlotPath,
        depth: u8,
        visits: &mut usize,
        out: &mut Roots,
    ) {
        /// Fixed arrays are walked this far, so one huge array of mappings
        /// cannot flood a search.
        const ELEMENTS: u64 = 16;
        // One budget for the whole walk: a limit per array or per level
        // multiplies through nested arrays.
        let full = out.mappings.len() + out.arrays.len() >= ROOT_LIMIT;
        if depth > 8 || full || *visits == 0 {
            return;
        }
        *visits -= 1;
        let inner = |path: SlotPath| {
            if family == Family::VyperLegacy {
                path.deref()
            } else {
                path
            }
        };
        match &self.types[ty].kind {
            Kind::Mapping { key, .. } => {
                let (order, enc, kind) = self.key_form(*key, family);
                out.mappings.push(MappingRoot {
                    path,
                    order,
                    enc,
                    key: kind,
                    key_bytes: self.types[*key].bytes.min(32) as u8,
                });
            }
            Kind::DynArray { .. } if family == Family::Solidity => out.arrays.push(path),
            Kind::Struct { members } => {
                for member in members {
                    let at = inner(path.clone()).plus(U256::from(member.slot));
                    self.collect_roots(member.ty, family, at, depth + 1, visits, out);
                }
            }
            Kind::Array { elem, length } => {
                for index in 0..(*length).min(ELEMENTS) {
                    if let Some((slot, _)) = self.element(*elem, family, U256::from(index)) {
                        let at = inner(path.clone()).plus(slot);
                        self.collect_roots(*elem, family, at, depth + 1, visits, out);
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct Trail {
    entry: usize,
    labels: Vec<String>,
    keys: Vec<ValueKind>,
    indices: Vec<U256>,
}

struct Walk<'a> {
    layout: &'a Layout,
    hits: Vec<Hit>,
    trail: Trail,
}

/// The slot after an optional `Add` step, and the steps that remain.
fn after_hash(hash: U256, steps: &[Step]) -> (U256, &[Step]) {
    match steps.split_first() {
        Some((Step::Add(n), rest)) => (hash.wrapping_add(*n), rest),
        _ => (hash, steps),
    }
}

impl Walk<'_> {
    fn push(
        &mut self,
        kind: ValueKind,
        lo: u16,
        bits: u16,
        mask: U256,
        read: Read,
        enums: &[String],
    ) {
        let entry = &self.layout.entries[self.trail.entry];
        self.hits.push(Hit {
            layout: entry.source,
            entry: entry.label.clone(),
            labels: self.trail.labels.clone(),
            keys: self.trail.keys.clone(),
            indices: self.trail.indices.clone(),
            kind,
            lo,
            bits,
            enum_values: enums.to_vec(),
            mask,
            read,
        });
    }

    /// Before Vyper 0.2.13 a struct, an array or a string sits behind the
    /// hash of the slot where it is declared.
    fn relocate(start: U256, target: U256, steps: &[Step]) -> Option<(U256, U256, &[Step])> {
        match steps.split_first() {
            Some((Step::Deref, rest)) if target == start => {
                let base = hash_slot(start);
                let (target, rest) = after_hash(base, rest);
                Some((base, target, rest))
            }
            _ => None,
        }
    }

    /// Finds the innermost values of a value of type `ty` that starts at
    /// `start`, at the slot `target` and then through `steps`.
    fn visit(
        &mut self,
        ty: usize,
        family: Family,
        start: U256,
        offset: u8,
        target: U256,
        steps: &[Step],
    ) {
        let layout = self.layout;
        let declared = &layout.types[ty];
        let lo = u16::from(offset) * 8;
        let width = (declared.bytes.min(32) * 8) as u16;
        match &declared.kind {
            Kind::Inplace { decode, enums } => {
                if !steps.is_empty() || target != start {
                    return;
                }
                let kind = kind_of(*decode);
                match family {
                    Family::Solidity => {
                        self.push(
                            kind,
                            lo,
                            width,
                            ones(width) << usize::from(lo),
                            Read::Field,
                            enums,
                        );
                    }
                    // A Vyper value explains its whole slot. `bytesN` sits in
                    // the high bytes, everything else in the low bytes.
                    _ => {
                        let lo = if *decode == Scalar::Bytes {
                            256 - width
                        } else {
                            0
                        };
                        let read = if *decode == Scalar::Int {
                            Read::VyperInt
                        } else {
                            Read::Field
                        };
                        self.push(kind, lo, width, U256::MAX, read, enums);
                    }
                }
            }
            Kind::Bitfield { ranges } => {
                if !steps.is_empty() || target != start {
                    return;
                }
                for range in ranges {
                    self.trail.labels.push(range.label.clone());
                    let at = lo + range.lo;
                    self.push(
                        kind_of(range.decode),
                        at,
                        range.bits,
                        ones(range.bits) << usize::from(at),
                        Read::Field,
                        &[],
                    );
                    self.trail.labels.pop();
                }
            }
            Kind::Struct { members } => {
                let (base, target, steps) = if family == Family::VyperLegacy {
                    match Self::relocate(start, target, steps) {
                        Some(moved) => moved,
                        None => return,
                    }
                } else {
                    (start, target, steps)
                };
                let relative = target.wrapping_sub(base);
                for member in members {
                    let first = U256::from(member.slot);
                    let size = U256::from(layout.slots(member.ty, family));
                    if relative < first || relative - first >= size {
                        continue;
                    }
                    self.trail.labels.push(member.label.clone());
                    self.visit(
                        member.ty,
                        family,
                        base.wrapping_add(first),
                        member.offset,
                        target,
                        steps,
                    );
                    self.trail.labels.pop();
                }
            }
            Kind::Array { elem, length } => {
                let (base, target, steps) = if family == Family::VyperLegacy {
                    match Self::relocate(start, target, steps) {
                        Some(moved) => moved,
                        None => return,
                    }
                } else {
                    (start, target, steps)
                };
                self.elements(*elem, family, base, target, steps, Some(*length));
            }
            Kind::Mapping { key, value } => {
                let Some((
                    Step::Key {
                        key: bytes,
                        enc,
                        order,
                    },
                    rest,
                )) = steps.split_first()
                else {
                    return;
                };
                let (wanted_order, wanted_enc, kind) = layout.key_form(*key, family);
                if target != start
                    || *order != wanted_order
                    || *enc != wanted_enc
                    || !layout.key_fits(*key, bytes)
                {
                    return;
                }
                let hash = hash_key(start, bytes, *enc, *order);
                let (target, rest) = after_hash(hash, rest);
                self.trail.keys.push(kind);
                self.visit(*value, family, hash, 0, target, rest);
                self.trail.keys.pop();
            }
            Kind::DynArray { elem } => match family {
                Family::Solidity => {
                    if target != start {
                        return;
                    }
                    match steps.split_first() {
                        None => self.push(ValueKind::Length, 0, 256, U256::MAX, Read::Length, &[]),
                        Some((Step::Deref, rest)) => {
                            let data = hash_slot(start);
                            let (target, rest) = after_hash(data, rest);
                            self.elements(*elem, family, data, target, rest, None);
                        }
                        _ => {}
                    }
                }
                _ => {
                    if target == start {
                        if steps.is_empty() {
                            self.push(ValueKind::Length, 0, 256, U256::MAX, Read::Length, &[]);
                        }
                        return;
                    }
                    let elem_slots = layout.types[*elem].bytes.div_ceil(32);
                    let capacity = (declared.bytes / 32).saturating_sub(1) / elem_slots.max(1);
                    self.elements(
                        *elem,
                        family,
                        start.wrapping_add(U256::from(1)),
                        target,
                        steps,
                        Some(capacity),
                    );
                }
            },
            Kind::Bytes { string } => {
                let content = if *string {
                    ValueKind::String
                } else {
                    ValueKind::Bytes
                };
                let data = |walk: &mut Self| {
                    walk.push(ValueKind::Bytes, 0, 256, U256::MAX, Read::Data, &[])
                };
                let length = |walk: &mut Self| {
                    walk.push(ValueKind::Length, 0, 256, U256::MAX, Read::Length, &[])
                };
                match family {
                    Family::Solidity => {
                        if target != start {
                            return;
                        }
                        match steps {
                            [] => self.push(content, 0, 256, U256::MAX, Read::SolidityHead, &[]),
                            [Step::Deref] | [Step::Deref, Step::Add(_)] => data(self),
                            _ => {}
                        }
                    }
                    Family::Vyper => {
                        if !steps.is_empty() {
                            return;
                        }
                        if target == start {
                            length(self)
                        } else {
                            data(self)
                        }
                    }
                    Family::VyperLegacy => {
                        if target != start {
                            return;
                        }
                        match steps {
                            [Step::Deref] => length(self),
                            [Step::Deref, Step::Add(_)] => data(self),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    /// Visits the array elements with bits in `target`, for data that starts
    /// at `base`.
    fn elements(
        &mut self,
        elem: usize,
        family: Family,
        base: U256,
        target: U256,
        steps: &[Step],
        length: Option<u64>,
    ) {
        let layout = self.layout;
        let relative = target.wrapping_sub(base);
        let elem_bytes = layout.types[elem].bytes;
        let packed = family == Family::Solidity && elem_bytes <= 32;
        let (first, count, stride) = if packed {
            let per_slot = 32 / elem_bytes;
            match relative.checked_mul(U256::from(per_slot)) {
                Some(first) => (first, per_slot, U256::ZERO),
                None => return,
            }
        } else {
            let elem_slots = if family == Family::VyperLegacy {
                1
            } else {
                elem_bytes.div_ceil(32)
            };
            (relative / U256::from(elem_slots), 1, U256::from(elem_slots))
        };
        for position in 0..count {
            let index = first + U256::from(position);
            if length.is_some_and(|length| index >= U256::from(length)) {
                break;
            }
            let (at, offset) = if packed {
                (target, (position * elem_bytes) as u8)
            } else {
                (base.wrapping_add(index * stride), 0)
            };
            self.trail.indices.push(index);
            self.visit(elem, family, at, offset, target, steps);
            self.trail.indices.pop();
        }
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
                (
                    self.kind,
                    field(value, self.bits),
                    is_padded(Scalar::Int, u64::from(self.bits / 8), slot),
                )
            }
            Read::Length => (ValueKind::Length, Bytes::copy_from_slice(&word), true),
            Read::Data => (ValueKind::Bytes, Bytes::copy_from_slice(&word), true),
            Read::SolidityHead => {
                if word[31] & 1 == 1 {
                    // Long form: the slot holds 2 * length + 1.
                    let length: U256 = (slot - U256::from(1)) >> 1usize;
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
