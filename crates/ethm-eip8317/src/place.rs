//! Where the values of a type sit: the slot rules of the EIP, written once.
//!
//! [`compile`] turns each type of a file into a [`Place`] for the compiler
//! family the file names. A place lists what sits in the slots where a value
//! is declared and what sits behind their hash. Going from a name to a slot,
//! going from a slot to its values, the overlap check and the
//! [`SearchPlan`] all read this one table, so the four can never disagree.

use alloc::{boxed::Box, collections::BTreeSet, string::String, vec, vec::Vec};

use alloy_primitives::U256;

use crate::{
    layout::{Entry, Family, Kind, Scalar, Type},
    locate::ValueKind,
    path::{HashOrder, KeyEnc, SlotPath},
};

/// The most hashed places a [`SearchPlan`] starts from.
pub const ROOT_LIMIT: usize = 1024;
/// The most places compiling one plan walks into. Nested fixed arrays
/// multiply, so a file of a few lines can describe billions of places.
const VISIT_LIMIT: usize = 8192;
/// Fixed arrays are walked this far, so one huge array of mappings cannot
/// flood a search.
const PLAN_ELEMENTS: u64 = 16;
/// How deep structs and arrays are walked for a plan.
const PLAN_DEPTH: u8 = 8;

/// The key type of a mapping, and how a key enters its hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyType {
    /// The order the mapping hashes its key and slot in.
    pub order: HashOrder,
    /// How a key enters the hash.
    pub enc: KeyEnc,
    /// How a key is shown.
    pub kind: ValueKind,
    /// The width of a value-type key in bytes.
    pub bytes: u8,
}

impl KeyType {
    /// Whether `key` is a 32-byte word the mapping can be keyed by: a value
    /// of its key type, padded as `abi.encode` pads it. A mapping keyed by a
    /// byte string takes no word.
    ///
    /// [`Layout::locate`](crate::Layout::locate) refuses every other key, so
    /// a search that asks first never hashes one the layout would refuse.
    pub fn takes(&self, key: U256) -> bool {
        self.enc == KeyEnc::Word && is_padded(self.kind, self.bytes, key)
    }

    /// Whether `bytes` are a key of this type as a path holds it.
    pub(crate) fn fits(&self, bytes: &[u8]) -> bool {
        self.enc != KeyEnc::Word || (bytes.len() == 32 && self.takes(U256::from_be_slice(bytes)))
    }
}

/// Whether `word` is how `abi.encode` pads a value of this type.
pub(crate) fn is_padded(kind: ValueKind, bytes: u8, word: U256) -> bool {
    let width = usize::from(bytes) * 8;
    match kind {
        ValueKind::Bool => word <= U256::from(1),
        _ if width >= 256 => true,
        ValueKind::Int => {
            let high = word >> (width - 1);
            high.is_zero() || high == U256::MAX >> (width - 1)
        }
        ValueKind::Bytes => (word << width).is_zero(),
        _ => (word >> width).is_zero(),
    }
}

/// How a value is read out of its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Read {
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

/// One innermost value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Leaf {
    /// The bit range label, when the value is one.
    pub(crate) label: Option<String>,
    pub(crate) kind: ValueKind,
    /// The lowest bit, before the byte offset of the value it is part of.
    pub(crate) lo: u16,
    pub(crate) bits: u16,
    /// Whether the value has its slot to itself, and so explains every bit.
    pub(crate) whole: bool,
    pub(crate) enums: Vec<String>,
    pub(crate) read: Read,
}

/// Something that sits at a fixed distance from where its place starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// An innermost value in each of `slots` slots from `first` on. `None`
    /// is as many as there are.
    Leaf {
        first: u64,
        slots: Option<u64>,
        leaf: Leaf,
    },
    Member {
        label: String,
        slot: u64,
        /// The byte offset in that slot.
        offset: u8,
        place: usize,
    },
    Elements {
        first: u64,
        elem: usize,
        shape: Stride,
        /// The number of elements. `None` is as many as there are.
        length: Option<u64>,
    },
}

/// How array elements follow each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stride {
    /// Several to a slot, each this many bytes wide.
    Packed(u8),
    /// One every so many slots.
    Slots(u64),
}

impl Stride {
    /// The rule of each family for elements of `bytes` bytes.
    pub(crate) fn of(bytes: u64, family: Family) -> Self {
        match family {
            Family::Solidity if bytes <= 32 => Self::Packed(bytes as u8),
            Family::VyperLegacy => Self::Slots(1),
            _ => Self::Slots(bytes.div_ceil(32)),
        }
    }

    /// The slots `length` elements take.
    pub(crate) fn span(self, length: u64) -> u128 {
        match self {
            Self::Packed(bytes) => u128::from(length.div_ceil(32 / u64::from(bytes))),
            Self::Slots(slots) => u128::from(length) * u128::from(slots),
        }
    }

    /// The slot of element `index` from the start of the data, and its byte
    /// offset there. `None` past the last storage slot.
    pub(crate) fn at(self, index: U256) -> Option<(U256, u8)> {
        match self {
            Self::Packed(bytes) => {
                let per_slot = U256::from(32 / bytes);
                let offset = (index % per_slot).to::<u8>() * bytes;
                Some((index / per_slot, offset))
            }
            Self::Slots(slots) => Some((index.checked_mul(U256::from(slots))?, 0)),
        }
    }
}

/// What a hash of a place's first slot leads to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Behind {
    Nothing,
    /// `keccak256(slot)`: the data of a dynamic array or a long string.
    Data(Vec<Part>),
    /// One mapping level.
    Mapping {
        key: KeyType,
        value: usize,
    },
}

/// Everything a type says about storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// Slots taken where the value is declared.
    pub(crate) slots: u128,
    /// Bytes taken in one slot, for a value that can share it.
    pub(crate) shares: Option<u8>,
    /// What sits in those slots.
    pub(crate) here: Vec<Part>,
    pub(crate) behind: Behind,
}

impl Place {
    /// The same place with every reference to another one moved by `by`, for
    /// a table that is appended to another.
    pub(crate) fn shifted(&self, by: usize) -> Self {
        let parts = |parts: &[Part]| {
            let mut parts = parts.to_vec();
            for part in &mut parts {
                match part {
                    Part::Leaf { .. } => {}
                    Part::Member { place, .. } => *place += by,
                    Part::Elements { elem, .. } => *elem += by,
                }
            }
            parts
        };
        Self {
            slots: self.slots,
            shares: self.shares,
            here: parts(&self.here),
            behind: match &self.behind {
                Behind::Nothing => Behind::Nothing,
                Behind::Data(data) => Behind::Data(parts(data)),
                Behind::Mapping { key, value } => Behind::Mapping {
                    key: *key,
                    value: value + by,
                },
            },
        }
    }

    /// Whether the place is one innermost value and nothing else.
    pub(crate) fn is_scalar(&self) -> bool {
        matches!(&self.here[..], [Part::Leaf { leaf, .. }] if leaf.label.is_none())
            && self.shares.is_some()
    }
}

/// Whether two places of two tables say the same of every slot. The name of a
/// struct's type is in no place, so two structs that differ only in that name
/// are the same here.
pub(crate) fn same(one: (&[Place], usize), other: (&[Place], usize)) -> bool {
    // A struct can hold a mapping to itself. A pair met again adds nothing.
    let mut met: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut next = vec![(one.1, other.1)];
    while let Some(pair) = next.pop() {
        if !met.insert(pair) {
            continue;
        }
        let (a, b) = (&one.0[pair.0], &other.0[pair.1]);
        // With its references taken out, a place is a value to compare.
        let bare = |place: &Place| {
            let mut to = Vec::new();
            let mut parts = |parts: &[Part]| {
                let mut parts = parts.to_vec();
                for part in &mut parts {
                    match part {
                        Part::Leaf { .. } => {}
                        Part::Member { place: at, .. } | Part::Elements { elem: at, .. } => {
                            to.push(core::mem::take(at));
                        }
                    }
                }
                parts
            };
            let here = parts(&place.here);
            let behind = match &place.behind {
                Behind::Nothing => Behind::Nothing,
                Behind::Data(data) => Behind::Data(parts(data)),
                Behind::Mapping { key, value } => {
                    to.push(*value);
                    Behind::Mapping {
                        key: *key,
                        value: 0,
                    }
                }
            };
            let bare = Place {
                slots: place.slots,
                shares: place.shares,
                here,
                behind,
            };
            (bare, to)
        };
        let ((a, to_a), (b, to_b)) = (bare(a), bare(b));
        if a != b {
            return false;
        }
        next.extend(to_a.into_iter().zip(to_b));
    }
    true
}

/// The number of slots a value of type `ty` holds where it is declared.
pub(crate) fn slots_of(ty: &Type, family: Family) -> u128 {
    let whole = u128::from(ty.bytes.div_ceil(32));
    match (&ty.kind, family) {
        (Kind::Inplace { .. } | Kind::Bitfield { .. } | Kind::Mapping { .. }, _) => 1,
        // Before Vyper 0.2.13 every variable takes one slot where it is
        // declared, and its contents sit behind a hash.
        (_, Family::VyperLegacy) => 1,
        (Kind::Struct { .. } | Kind::Array { .. }, _) => whole,
        // Solidity keeps one slot and moves the data behind a hash. Vyper
        // stores the length and then the data, in place.
        (Kind::DynArray { .. } | Kind::Bytes { .. }, Family::Solidity) => 1,
        (Kind::DynArray { .. } | Kind::Bytes { .. }, Family::Vyper) => whole,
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

fn key_type(key: &Type, family: Family) -> KeyType {
    let order = match family {
        Family::Solidity => HashOrder::KeySlot,
        Family::Vyper | Family::VyperLegacy => HashOrder::SlotKey,
    };
    let (enc, kind) = match &key.kind {
        Kind::Inplace { decode, .. } => (KeyEnc::Word, kind_of(*decode)),
        // Solidity hashes the bytes as they are, Vyper their hash.
        Kind::Bytes { string } => (
            match family {
                Family::Solidity => KeyEnc::Raw,
                _ => KeyEnc::Hashed,
            },
            if *string {
                ValueKind::String
            } else {
                ValueKind::Bytes
            },
        ),
        // `Layout::parse` allows no other key type.
        _ => (KeyEnc::Word, ValueKind::Bytes),
    };
    KeyType {
        order,
        enc,
        kind,
        bytes: key.bytes.min(32) as u8,
    }
}

/// A leaf that takes its whole slot and is no field of a type.
fn slot_leaf(kind: ValueKind, read: Read) -> Leaf {
    Leaf {
        label: None,
        kind,
        lo: 0,
        bits: 256,
        whole: true,
        enums: Vec::new(),
        read,
    }
}

/// Compiles every type of a file for the family its compiler names.
pub(crate) fn compile(types: &[Type], family: Family) -> Vec<Place> {
    types.iter().map(|ty| place(types, ty, family)).collect()
}

fn place(types: &[Type], ty: &Type, family: Family) -> Place {
    let one = |first: u64, leaf: Leaf| Part::Leaf {
        first,
        slots: Some(1),
        leaf,
    };
    let length = || slot_leaf(ValueKind::Length, Read::Length);
    let data = |slots: Option<u64>, first: u64| Part::Leaf {
        first,
        slots,
        leaf: slot_leaf(ValueKind::Bytes, Read::Data),
    };
    let width = (ty.bytes.min(32) * 8) as u16;
    let mut shares = None;
    let mut here = Vec::new();
    let mut behind = Behind::Nothing;
    match &ty.kind {
        Kind::Inplace { decode, enums } => {
            shares = Some(ty.bytes as u8);
            // A Vyper value explains its whole slot. `bytesN` sits in the
            // high bytes, everything else in the low bytes.
            let vyper = family != Family::Solidity;
            here.push(one(
                0,
                Leaf {
                    label: None,
                    kind: kind_of(*decode),
                    lo: if vyper && *decode == Scalar::Bytes {
                        256 - width
                    } else {
                        0
                    },
                    bits: width,
                    whole: vyper,
                    enums: enums.clone(),
                    read: if vyper && *decode == Scalar::Int {
                        Read::VyperInt
                    } else {
                        Read::Field
                    },
                },
            ));
        }
        Kind::Bitfield { ranges } => {
            shares = Some(ty.bytes as u8);
            here.extend(ranges.iter().map(|range| {
                one(
                    0,
                    Leaf {
                        label: Some(range.label.clone()),
                        kind: kind_of(range.decode),
                        lo: range.lo,
                        bits: range.bits,
                        whole: false,
                        enums: Vec::new(),
                        read: Read::Field,
                    },
                )
            }));
        }
        Kind::Struct { members } => {
            here.extend(members.iter().map(|member| Part::Member {
                label: member.label.clone(),
                slot: member.slot,
                offset: member.offset,
                place: member.ty,
            }));
        }
        Kind::Array { elem, length } => here.push(Part::Elements {
            first: 0,
            elem: *elem,
            shape: Stride::of(types[*elem].bytes, family),
            length: Some(*length),
        }),
        Kind::Mapping { key, value } => {
            behind = Behind::Mapping {
                key: key_type(&types[*key], family),
                value: *value,
            };
        }
        Kind::DynArray { elem } => {
            here.push(one(0, length()));
            let shape = Stride::of(types[*elem].bytes, family);
            if family == Family::Solidity {
                behind = Behind::Data(vec![Part::Elements {
                    first: 0,
                    elem: *elem,
                    shape,
                    length: None,
                }]);
            } else {
                // Vyper keeps the length first and the data after it.
                let room = (ty.bytes / 32).saturating_sub(1);
                here.push(Part::Elements {
                    first: 1,
                    elem: *elem,
                    shape,
                    length: Some(room / shape.span(1).max(1) as u64),
                });
            }
        }
        Kind::Bytes { string } => match family {
            Family::Solidity => {
                let content = if *string {
                    ValueKind::String
                } else {
                    ValueKind::Bytes
                };
                here.push(one(0, slot_leaf(content, Read::SolidityHead)));
                behind = Behind::Data(vec![data(None, 0)]);
            }
            Family::Vyper => {
                here.push(one(0, length()));
                here.push(data(Some((ty.bytes / 32).saturating_sub(1)), 1));
            }
            Family::VyperLegacy => here.extend([one(0, length()), data(None, 1)]),
        },
    }
    // Before Vyper 0.2.13 a struct, an array or a string sits behind the hash
    // of the slot where it is declared.
    let moved = family == Family::VyperLegacy
        && matches!(
            ty.kind,
            Kind::Struct { .. } | Kind::Array { .. } | Kind::Bytes { .. }
        );
    if moved {
        behind = Behind::Data(core::mem::take(&mut here));
    }
    Place {
        slots: slots_of(ty, family),
        shares,
        here,
        behind,
    }
}

/// One hashing step a layout declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashStep {
    /// `keccak256(slot)`: the data of a dynamic array or a long string.
    Deref,
    /// One mapping level.
    Key(KeyType),
}

/// A place whose contents sit behind a hash of its slot, and the hashed
/// places that can be reached inside them with no further hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HashNode {
    /// The step from the place's slot to its contents.
    pub step: HashStep,
    /// Each further hashed place: its distance from the hash and its position
    /// in [`SearchPlan::nodes`].
    pub inner: Box<[(U256, usize)]>,
}

/// What a key search needs from a layout: where its hashed storage starts
/// and how the levels follow each other.
///
/// A plan is compiled once, when the file is parsed. The walk is in file
/// order and inside one budget, so the same file always gives the same plan
/// and no file gives a large one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchPlan {
    /// Every hashed place at a position known from the file alone, with its
    /// position in `nodes`. At most [`ROOT_LIMIT`].
    pub roots: Vec<(SlotPath, usize)>,
    /// The hashed places, each once. A type that maps to itself makes a node
    /// that leads back to itself.
    pub nodes: Vec<HashNode>,
}

impl SearchPlan {
    pub(crate) fn compile(entries: &[Entry], places: &[Place]) -> Self {
        let mut walk = Hashed {
            places,
            visits: VISIT_LIMIT,
            node_of: vec![None; places.len()],
            found: Vec::new(),
        };
        let mut nodes = 0;
        for (index, place) in places.iter().enumerate() {
            if place.behind != Behind::Nothing {
                walk.node_of[index] = Some(nodes);
                nodes += 1;
            }
        }
        let mut roots = Vec::new();
        for entry in entries {
            walk.enter(entry.place, U256::ZERO, 0);
            let room = ROOT_LIMIT - roots.len();
            roots.extend(
                walk.found
                    .drain(..)
                    .take(room)
                    .map(|(at, node)| (entry.path().plus(at), node)),
            );
        }
        // What sits behind a hash has a budget of its own, so a file whose
        // roots use theirs up still says how its levels follow each other.
        walk.visits = VISIT_LIMIT;
        let nodes = places
            .iter()
            .filter_map(|place| {
                let step = match &place.behind {
                    Behind::Nothing => return None,
                    Behind::Data(parts) => {
                        walk.parts(parts, U256::ZERO, 0);
                        HashStep::Deref
                    }
                    Behind::Mapping { key, value } => {
                        walk.enter(*value, U256::ZERO, 0);
                        HashStep::Key(*key)
                    }
                };
                Some(HashNode {
                    step,
                    inner: walk.found.drain(..).collect(),
                })
            })
            .collect();
        Self { roots, nodes }
    }
}

/// The walk that collects hashed places.
struct Hashed<'a> {
    places: &'a [Place],
    /// One budget for the whole plan: a limit per array or per level
    /// multiplies through nested arrays.
    visits: usize,
    node_of: Vec<Option<usize>>,
    found: Vec<(U256, usize)>,
}

impl Hashed<'_> {
    fn enter(&mut self, place: usize, at: U256, depth: u8) {
        if depth > PLAN_DEPTH || self.visits == 0 || self.found.len() >= ROOT_LIMIT {
            return;
        }
        self.visits -= 1;
        if let Some(node) = self.node_of[place] {
            self.found.push((at, node));
        }
        self.parts(&self.places[place].here, at, depth);
    }

    fn parts(&mut self, parts: &[Part], at: U256, depth: u8) {
        for part in parts {
            match part {
                Part::Leaf { .. } => {}
                Part::Member { slot, place, .. } => {
                    self.enter(*place, at.wrapping_add(U256::from(*slot)), depth + 1);
                }
                Part::Elements {
                    first,
                    elem,
                    shape,
                    length,
                } => {
                    for index in 0..length.unwrap_or(u64::MAX).min(PLAN_ELEMENTS) {
                        if let Some((slot, _)) = shape.at(U256::from(index)) {
                            let start = at.wrapping_add(U256::from(*first)).wrapping_add(slot);
                            self.enter(*elem, start, depth + 1);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::*;

    /// A second decoder has only the format document, so it shows every
    /// bound of a plan.
    #[test]
    fn the_format_document_shows_the_bounds_of_a_plan() {
        let doc = include_str!("../../../docs/format-v1.md");
        for (name, bound) in [
            ("ROOT_LIMIT", ROOT_LIMIT as u64),
            ("VISIT_LIMIT", VISIT_LIMIT as u64),
            ("PLAN_ELEMENTS", PLAN_ELEMENTS),
            ("PLAN_DEPTH", PLAN_DEPTH.into()),
        ] {
            let row = format!("| `{name}` | {bound} |\n");
            assert!(doc.contains(&row), "docs/format-v1.md does not show {row}");
        }
    }
}
