//! The canonical bytes of Facts, paths and hints.
//!
//! The bytes are RLP. A struct is the list of its fields in declared order,
//! an integer is minimal big-endian, an enum is `[tag, ...payload]`, an
//! option is `[]` or `[value]`, and a set is a sorted list with no
//! duplicates. Decoding refuses every other spelling, so one value has one
//! encoding and two strangers hash the same bytes.

use alloc::{string::String, vec::Vec};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_rlp::{Encodable, Header};
use ethm_eip8317::{
    Erc1967Role, HashOrder, KeyEnc, LayoutId, NameGrade, NameGrades, NamedValue, Root, SlotPath,
    Step, ValueKind,
};

use crate::{
    change_list::ValueGrade,
    fact::{
        Coord, Coverage, CrossCheck, Event, FORMAT, Fact, FactKind, FactStream, KeyOrigin, Naming,
        StorageFact, StreamHeader, Verdict,
    },
    hints::{HintSet, KeyHint},
};

/// Why bytes are not the canonical encoding of a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CanonError {
    /// Not RLP, or RLP that spells a length or an integer the long way.
    #[error("not canonical RLP: {0}")]
    Rlp(alloy_rlp::Error),
    /// Well-formed RLP that is not the one encoding of a value.
    #[error("not canonical: {0}")]
    Form(&'static str),
}

impl From<alloy_rlp::Error> for CanonError {
    fn from(error: alloy_rlp::Error) -> Self {
        Self::Rlp(error)
    }
}

/// Canonical bytes on their way out, in one buffer.
///
/// A list says its length before its members, and the length is known only
/// after them. So the members are written first and the header is rotated in
/// front of them, and no list needs a buffer of its own.
struct Writer(Vec<u8>);

impl Writer {
    fn list(&mut self, body: impl FnOnce(&mut Self)) {
        let start = self.0.len();
        body(self);
        let end = self.0.len();
        Header {
            list: true,
            payload_length: end - start,
        }
        .encode(&mut self.0);
        let header = self.0.len() - end;
        self.0[start..].rotate_right(header);
    }

    /// An integer as its minimal big-endian bytes, with zero as the empty
    /// string.
    fn uint(&mut self, value: impl Encodable) {
        value.encode(&mut self.0);
    }

    fn string(&mut self, bytes: &[u8]) {
        bytes.encode(&mut self.0);
    }

    fn boolean(&mut self, value: bool) {
        self.uint(u8::from(value));
    }

    fn tag(&mut self, tag: u8) {
        self.list(|out| out.uint(tag));
    }

    fn option<T>(&mut self, value: Option<T>, encode: impl FnOnce(&mut Self, T)) {
        self.list(|out| {
            if let Some(value) = value {
                encode(out, value);
            }
        });
    }

    fn each<T>(
        &mut self,
        items: impl IntoIterator<Item = T>,
        mut encode: impl FnMut(&mut Self, T),
    ) {
        self.list(|out| {
            for item in items {
                encode(out, item);
            }
        });
    }
}

fn kind_tag(kind: ValueKind) -> u8 {
    match kind {
        ValueKind::Uint => 0,
        ValueKind::Int => 1,
        ValueKind::Address => 2,
        ValueKind::Bool => 3,
        ValueKind::Bytes => 4,
        ValueKind::String => 5,
        ValueKind::Length => 6,
    }
}

const KINDS: [ValueKind; 7] = [
    ValueKind::Uint,
    ValueKind::Int,
    ValueKind::Address,
    ValueKind::Bool,
    ValueKind::Bytes,
    ValueKind::String,
    ValueKind::Length,
];

pub(crate) fn event_tag(event: Event) -> u8 {
    Event::ALL
        .iter()
        .position(|known| *known == event)
        .unwrap_or_default() as u8
}

/// The tag of an ERC-1967 role. The tags are part of the format: a new role
/// takes a new number and no role is ever renumbered.
fn role_tag(role: Erc1967Role) -> u8 {
    match role {
        Erc1967Role::Implementation => 0,
        Erc1967Role::Admin => 1,
        Erc1967Role::Beacon => 2,
    }
}

/// The name grades with their tags, lowest first. The tags are part of the
/// format and stand on their own: the order grades are printed in may
/// change, and these may not. They start at 2 because 0 and 1 are kept for
/// `chain` and `hash`, which are no name grades and are refused where a name
/// grade is read.
const NAME_GRADES: [(NameGrade, u8); 3] = [
    (NameGrade::Build, 2),
    (NameGrade::Getter, 3),
    (NameGrade::Tested, 4),
];

/// The tag of a key origin.
fn origin_tag(origin: KeyOrigin) -> u8 {
    match origin {
        KeyOrigin::None => 0,
        KeyOrigin::Committed => 1,
        KeyOrigin::Supplied => 2,
    }
}

impl Writer {
    fn coord(&mut self, at: &Coord) {
        self.list(|out| {
            out.uint(at.chain_id);
            out.uint(at.block_number);
            out.string(at.block_hash.as_slice());
            out.uint(at.idx);
        });
    }

    fn path(&mut self, path: &SlotPath) {
        self.list(|out| {
            out.list(|out| match path.root() {
                Root::Slot(slot) => {
                    out.uint(0u8);
                    out.uint(*slot);
                }
                Root::Erc1967(role) => {
                    out.uint(1u8);
                    out.uint(role_tag(*role));
                }
                Root::Erc7201(id) => {
                    out.uint(2u8);
                    out.string(id.as_bytes());
                }
                Root::Keccak(id) => {
                    out.uint(3u8);
                    out.string(id.as_bytes());
                }
            });
            out.each(path.steps(), |out, step| {
                out.list(|out| match step {
                    Step::Key { key, enc, order } => {
                        out.uint(0u8);
                        out.string(key);
                        out.tag(match enc {
                            KeyEnc::Word => 0,
                            KeyEnc::Raw => 1,
                            KeyEnc::Hashed => 2,
                        });
                        out.tag(match order {
                            HashOrder::KeySlot => 0,
                            HashOrder::SlotKey => 1,
                        });
                    }
                    Step::Deref => out.uint(1u8),
                    Step::Add(n) => {
                        out.uint(2u8);
                        out.uint(*n);
                    }
                });
            });
        });
    }

    fn hint(&mut self, hint: &KeyHint) {
        self.list(|out| {
            out.uint(hint.slot());
            out.path(hint.path());
        });
    }

    fn naming(&mut self, naming: &Naming) {
        self.list(|out| {
            out.string(naming.layout.0.as_slice());
            // A set: the grades by their tag, lowest first.
            out.each(NAME_GRADES, |out, (grade, tag)| {
                if naming.grades.contains(grade) {
                    out.tag(tag);
                }
            });
            out.each(&naming.keys, |out, kind| out.tag(kind_tag(*kind)));
            out.each(&naming.indices, |out, index| out.uint(*index));
            out.each(&naming.values, |out, value| {
                out.list(|out| {
                    out.each(&value.label, |out, label| out.string(label.as_bytes()));
                    out.tag(kind_tag(value.kind));
                    out.uint(value.lo);
                    out.uint(value.bits);
                    out.string(&value.new);
                    out.option(value.old.as_ref(), |out, old| out.string(old));
                    out.option(value.changed, Self::boolean);
                    out.boolean(value.valid);
                    out.option(value.enum_name.as_ref(), |out, name| {
                        out.string(name.as_bytes());
                    });
                });
            });
        });
    }

    fn value_grade(&mut self, grade: ValueGrade) {
        self.tag(match grade {
            ValueGrade::Chain => 0,
            ValueGrade::Unverified => 1,
        });
    }

    fn fact(&mut self, fact: &Fact) {
        self.list(|out| {
            out.coord(&fact.at);
            out.string(fact.account.as_slice());
            out.uint(fact.new);
            out.option(fact.old, |out, old| out.uint(old));
            out.value_grade(fact.value);
            out.list(|out| {
                out.uint(fact.kind.tag());
                if let FactKind::Storage(storage) = &fact.kind {
                    out.uint(storage.slot);
                    out.option(storage.path.as_ref(), Self::path);
                    out.tag(origin_tag(storage.key_origin));
                    out.option(storage.naming.as_ref(), Self::naming);
                    out.uint(storage.unexplained);
                }
            });
        });
    }

    fn stream_header(&mut self, header: &StreamHeader) {
        self.list(|out| {
            out.uint(header.format);
            out.uint(header.chain_id);
            out.uint(header.block_number);
            out.string(header.block_hash.as_slice());
            out.value_grade(header.value);
            out.string(header.change_list.as_slice());
            out.string(header.layout_set.as_slice());
            out.string(header.hint_set.as_slice());
            out.string(header.prestate.as_slice());
            let coverage = header.coverage;
            out.each(
                [
                    coverage.writes,
                    coverage.named,
                    coverage.located,
                    coverage.dark,
                ],
                Self::uint,
            );
            out.each(&header.checks, |out, check| {
                out.list(|out| {
                    out.uint(check.idx);
                    out.string(check.account.as_slice());
                    out.tag(event_tag(check.event));
                    out.option(check.log, Self::uint);
                    out.tag(match check.verdict {
                        Verdict::Matched => 0,
                        Verdict::LogWithoutWrite => 1,
                        Verdict::WriteWithoutLog => 2,
                    });
                    out.each(&check.slots, |out, slot| out.uint(*slot));
                });
            });
        });
    }
}

/// A cursor over canonical RLP. Every read refuses the long spelling of a
/// length, and [`Reader::end`] refuses bytes left over.
struct Reader<'a>(&'a [u8]);

type Read<T> = Result<T, CanonError>;

impl<'a> Reader<'a> {
    fn list(&mut self) -> Read<Reader<'a>> {
        Ok(Reader(Header::decode_bytes(&mut self.0, true)?))
    }

    fn string(&mut self) -> Read<&'a [u8]> {
        Ok(Header::decode_bytes(&mut self.0, false)?)
    }

    fn u256(&mut self) -> Read<U256> {
        let bytes = self.string()?;
        if bytes.first() == Some(&0) {
            return Err(alloy_rlp::Error::LeadingZero.into());
        }
        if bytes.len() > 32 {
            return Err(alloy_rlp::Error::Overflow.into());
        }
        Ok(U256::from_be_slice(bytes))
    }

    fn int<T: TryFrom<U256>>(&mut self) -> Read<T> {
        T::try_from(self.u256()?).map_err(|_| alloy_rlp::Error::Overflow.into())
    }

    fn fixed<const N: usize>(&mut self) -> Read<[u8; N]> {
        self.string()?
            .try_into()
            .map_err(|_| CanonError::Form("a hash or an address of the wrong length"))
    }

    fn text(&mut self) -> Read<String> {
        core::str::from_utf8(self.string()?)
            .map(String::from)
            .map_err(|_| CanonError::Form("a string that is not UTF-8"))
    }

    fn tag(&mut self) -> Read<u8> {
        let mut inner = self.list()?;
        let tag = inner.int()?;
        inner.end()?;
        Ok(tag)
    }

    fn boolean(&mut self) -> Read<bool> {
        match self.int::<u8>()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CanonError::Form("a boolean that is neither 0 nor 1")),
        }
    }

    fn option<T>(&mut self, read: impl FnOnce(&mut Reader<'a>) -> Read<T>) -> Read<Option<T>> {
        let mut inner = self.list()?;
        if inner.0.is_empty() {
            return Ok(None);
        }
        let value = read(&mut inner)?;
        inner.end()?;
        Ok(Some(value))
    }

    fn each<T>(&mut self, mut read: impl FnMut(&mut Reader<'a>) -> Read<T>) -> Read<Vec<T>> {
        let mut inner = self.list()?;
        let mut items = Vec::new();
        while !inner.0.is_empty() {
            items.push(read(&mut inner)?);
        }
        Ok(items)
    }

    fn end(self) -> Read<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(CanonError::Form("bytes left over"))
        }
    }

    fn kind(&mut self) -> Read<ValueKind> {
        KINDS
            .get(usize::from(self.tag()?))
            .copied()
            .ok_or(CanonError::Form("an unknown value kind"))
    }

    fn coord(&mut self) -> Read<Coord> {
        let mut inner = self.list()?;
        let at = Coord {
            chain_id: inner.int()?,
            block_number: inner.int()?,
            block_hash: B256::from(inner.fixed::<32>()?),
            idx: inner.int()?,
        };
        inner.end()?;
        Ok(at)
    }

    fn path(&mut self) -> Read<SlotPath> {
        let mut inner = self.list()?;
        let mut root = inner.list()?;
        let parsed = match root.int::<u8>()? {
            0 => Root::Slot(root.u256()?),
            1 => {
                let tag = root.int::<u8>()?;
                let role = Erc1967Role::ALL
                    .into_iter()
                    .find(|role| role_tag(*role) == tag);
                Root::Erc1967(role.ok_or(CanonError::Form("an unknown ERC-1967 role"))?)
            }
            2 => Root::Erc7201(root.text()?),
            3 => Root::Keccak(root.text()?),
            _ => return Err(CanonError::Form("an unknown path root")),
        };
        root.end()?;
        let steps = inner.each(|steps| {
            let mut step = steps.list()?;
            let parsed = match step.int::<u8>()? {
                0 => Step::Key {
                    key: Bytes::copy_from_slice(step.string()?),
                    enc: match step.tag()? {
                        0 => KeyEnc::Word,
                        1 => KeyEnc::Raw,
                        2 => KeyEnc::Hashed,
                        _ => return Err(CanonError::Form("an unknown key encoding")),
                    },
                    order: match step.tag()? {
                        0 => HashOrder::KeySlot,
                        1 => HashOrder::SlotKey,
                        _ => return Err(CanonError::Form("an unknown hash order")),
                    },
                },
                1 => Step::Deref,
                2 => Step::Add(step.u256()?),
                _ => return Err(CanonError::Form("an unknown path step")),
            };
            step.end()?;
            Ok(parsed)
        })?;
        inner.end()?;
        SlotPath::new(parsed, steps).map_err(|_| CanonError::Form("a path out of normal form"))
    }

    fn hint(&mut self) -> Read<KeyHint> {
        let mut inner = self.list()?;
        let slot = inner.u256()?;
        let path = inner.path()?;
        inner.end()?;
        KeyHint::new(slot, path).map_err(|_| CanonError::Form("a hint that fails its own hash"))
    }

    fn naming(&mut self) -> Read<Naming> {
        let mut inner = self.list()?;
        let naming = Naming {
            layout: LayoutId(B256::from(inner.fixed::<32>()?)),
            grades: inner.name_grades()?,
            keys: inner.each(Reader::kind)?,
            indices: inner.each(Reader::u256)?,
            values: inner.each(|values| {
                let mut value = values.list()?;
                let parsed = NamedValue {
                    label: value.each(Reader::text)?,
                    kind: value.kind()?,
                    lo: value.int()?,
                    bits: value.int()?,
                    new: Bytes::copy_from_slice(value.string()?),
                    old: value.option(|old| Ok(Bytes::copy_from_slice(old.string()?)))?,
                    changed: value.option(Reader::boolean)?,
                    valid: value.boolean()?,
                    enum_name: value.option(Reader::text)?,
                };
                value.end()?;
                Ok(parsed)
            })?,
        };
        inner.end()?;
        if !naming.values.is_sorted_by_key(|value| value.lo) {
            return Err(CanonError::Form("named values out of order"));
        }
        Ok(naming)
    }

    fn value_grade(&mut self) -> Read<ValueGrade> {
        match self.tag()? {
            0 => Ok(ValueGrade::Chain),
            1 => Ok(ValueGrade::Unverified),
            _ => Err(CanonError::Form("an unknown value grade")),
        }
    }

    fn name_grades(&mut self) -> Read<NameGrades> {
        let tags = self.each(Reader::tag)?;
        if !tags.is_sorted_by(|a, b| a < b) {
            return Err(CanonError::Form("name grades out of order or repeated"));
        }
        tags.iter().try_fold(NameGrades::none(), |set, tag| {
            NAME_GRADES
                .iter()
                .find(|(_, known)| known == tag)
                .map(|(grade, _)| set.with(*grade))
                .ok_or(CanonError::Form("a grade that is not a name grade"))
        })
    }

    fn storage(&mut self) -> Read<StorageFact> {
        let storage = StorageFact {
            slot: self.u256()?,
            path: self.option(Reader::path)?,
            key_origin: match self.tag()? {
                0 => KeyOrigin::None,
                1 => KeyOrigin::Committed,
                2 => KeyOrigin::Supplied,
                _ => return Err(CanonError::Form("an unknown key origin")),
            },
            naming: self.option(Reader::naming)?,
            unexplained: self.u256()?,
        };
        let supplied = storage.key_origin == KeyOrigin::Supplied;
        if storage.key_origin != KeyOrigin::of(storage.path.as_ref(), supplied) {
            return Err(CanonError::Form("a key origin its path cannot have"));
        }
        Ok(storage)
    }

    fn fact(&mut self) -> Read<Fact> {
        let mut inner = self.list()?;
        let fact = Fact {
            at: inner.coord()?,
            account: Address::from(inner.fixed::<20>()?),
            new: inner.u256()?,
            old: inner.option(Reader::u256)?,
            value: inner.value_grade()?,
            kind: {
                let mut kind = inner.list()?;
                let parsed = match kind.int::<u8>()? {
                    0 => FactKind::Storage(kind.storage()?),
                    1 => FactKind::Balance,
                    2 => FactKind::Nonce,
                    3 => FactKind::Code,
                    _ => return Err(CanonError::Form("an unknown kind of fact")),
                };
                kind.end()?;
                parsed
            },
        };
        inner.end()?;
        Ok(fact)
    }

    fn stream_header(&mut self) -> Read<StreamHeader> {
        let mut inner = self.list()?;
        let format = inner.int()?;
        // Bytes of another format mean something else, so they are refused
        // before anything in them is read as this one.
        if format != FORMAT {
            return Err(CanonError::Form("a format this reader does not know"));
        }
        let chain_id = inner.int()?;
        let block_number = inner.int()?;
        let block_hash = B256::from(inner.fixed::<32>()?);
        let value = inner.value_grade()?;
        let change_list = B256::from(inner.fixed::<32>()?);
        let layout_set = B256::from(inner.fixed::<32>()?);
        let hint_set = B256::from(inner.fixed::<32>()?);
        let prestate = B256::from(inner.fixed::<32>()?);
        let mut counts = inner.list()?;
        let coverage = Coverage {
            writes: counts.int()?,
            named: counts.int()?,
            located: counts.int()?,
            dark: counts.int()?,
        };
        counts.end()?;
        let checks = inner.each(|checks| {
            let mut check = checks.list()?;
            let parsed = CrossCheck {
                idx: check.int()?,
                account: Address::from(check.fixed::<20>()?),
                event: Event::ALL
                    .get(usize::from(check.tag()?))
                    .copied()
                    .ok_or(CanonError::Form("an unknown event"))?,
                log: check.option(Reader::int)?,
                verdict: match check.tag()? {
                    0 => Verdict::Matched,
                    1 => Verdict::LogWithoutWrite,
                    2 => Verdict::WriteWithoutLog,
                    _ => return Err(CanonError::Form("an unknown verdict")),
                },
                slots: check.each(Reader::u256)?,
            };
            check.end()?;
            // A set: the slots lowest first, each once.
            if !parsed.slots.is_sorted_by(|a, b| a < b) {
                return Err(CanonError::Form("check slots out of order or repeated"));
            }
            Ok(parsed)
        })?;
        inner.end()?;
        if !checks.is_sorted_by(|a, b| check_order(a) < check_order(b)) {
            return Err(CanonError::Form("checks out of order or repeated"));
        }
        Ok(StreamHeader {
            format,
            chain_id,
            block_number,
            block_hash,
            value,
            change_list,
            layout_set,
            hint_set,
            prestate,
            coverage,
            checks,
        })
    }
}

/// Reads one value and refuses bytes after it.
fn whole<'a, T>(bytes: &'a [u8], read: impl FnOnce(&mut Reader<'a>) -> Read<T>) -> Read<T> {
    let mut reader = Reader(bytes);
    let value = read(&mut reader)?;
    reader.end()?;
    Ok(value)
}

fn encoded(encode: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut out = Writer(Vec::new());
    encode(&mut out);
    out.0
}

/// The order of Facts in a stream.
pub(crate) fn fact_order(fact: &Fact) -> (u32, Address, u8, U256) {
    let slot = fact.storage().map_or(U256::ZERO, |storage| storage.slot);
    (fact.at.idx, fact.account, fact.kind.tag(), slot)
}

/// The order of the cross-checks in a header: by transaction, then by log
/// with the checks that have no log last, then by account and event. No two
/// checks of one block share all four.
pub(crate) fn check_order(check: &CrossCheck) -> (u32, u32, Address, u8) {
    (
        check.idx,
        check.log.unwrap_or(u32::MAX),
        check.account,
        event_tag(check.event),
    )
}

/// The canonical bytes of a coordinate.
pub fn encode_coord(at: &Coord) -> Vec<u8> {
    encoded(|out| out.coord(at))
}

/// Reads a coordinate from its canonical bytes.
pub fn decode_coord(bytes: &[u8]) -> Result<Coord, CanonError> {
    whole(bytes, Reader::coord)
}

/// The canonical bytes of a Slot Path.
pub fn encode_path(slot_path: &SlotPath) -> Vec<u8> {
    encoded(|out| out.path(slot_path))
}

/// Reads a Slot Path from its canonical bytes. A path out of normal form is
/// refused.
pub fn decode_path(bytes: &[u8]) -> Result<SlotPath, CanonError> {
    whole(bytes, Reader::path)
}

impl KeyHint {
    /// The canonical bytes of the hint.
    pub fn encode(&self) -> Vec<u8> {
        encoded(|out| out.hint(self))
    }

    /// Reads a hint from its canonical bytes. A hint whose path does not
    /// hash to its slot is refused.
    pub fn decode(bytes: &[u8]) -> Result<Self, CanonError> {
        whole(bytes, Reader::hint)
    }
}

impl HintSet {
    /// The canonical bytes of the set: its hints in slot order.
    pub fn encode(&self) -> Vec<u8> {
        encoded(|out| out.each(self.hints(), Writer::hint))
    }

    /// Reads a set from its canonical bytes. Hints out of slot order, or two
    /// for one slot, are refused.
    pub fn decode(bytes: &[u8]) -> Result<Self, CanonError> {
        let hints = whole(bytes, |reader| reader.each(Reader::hint))?;
        if !hints.is_sorted_by(|a, b| a.slot() < b.slot()) {
            return Err(CanonError::Form("hints out of slot order or repeated"));
        }
        Ok(Self::new(hints))
    }

    /// `keccak256` of the canonical bytes: what a stream header pins.
    pub fn root(&self) -> B256 {
        keccak256(self.encode())
    }
}

impl Fact {
    /// The canonical bytes of the Fact.
    pub fn encode(&self) -> Vec<u8> {
        encoded(|out| out.fact(self))
    }

    /// Reads a Fact from its canonical bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, CanonError> {
        whole(bytes, Reader::fact)
    }

    /// `keccak256` of the canonical bytes.
    pub fn id(&self) -> B256 {
        keccak256(self.encode())
    }
}

impl StreamHeader {
    /// The canonical bytes of the header.
    pub fn encode(&self) -> Vec<u8> {
        encoded(|out| out.stream_header(self))
    }

    /// Reads a header from its canonical bytes. A header of another
    /// [`FORMAT`] is refused, and so are checks, or the slots of a check, out
    /// of order or repeated.
    pub fn decode(bytes: &[u8]) -> Result<Self, CanonError> {
        whole(bytes, Reader::stream_header)
    }
}

impl FactStream {
    /// The canonical bytes of the stream: the header, then the Facts.
    pub fn encode(&self) -> Vec<u8> {
        encoded(|out| {
            out.list(|out| {
                out.stream_header(&self.header);
                out.each(&self.facts, Writer::fact);
            });
        })
    }

    /// Reads a stream from its canonical bytes. Facts out of order are
    /// refused, and so is a header whose counts are not those of the Facts.
    ///
    /// Reading shows that the bytes are well formed, and nothing more: the
    /// grades in them are what their writer claimed. Only [`decode`] on a
    /// block it checked itself earns a grade. See ADR-0005.
    ///
    /// [`decode`]: crate::decode()
    pub fn decode(bytes: &[u8]) -> Result<Self, CanonError> {
        let stream = whole(bytes, |reader| {
            let mut inner = reader.list()?;
            let header = inner.stream_header()?;
            let facts = inner.each(Reader::fact)?;
            inner.end()?;
            Ok(Self {
                header,
                facts,
                contradictions: Vec::new(),
            })
        })?;
        if !stream
            .facts
            .is_sorted_by(|a, b| fact_order(a) < fact_order(b))
        {
            return Err(CanonError::Form("facts out of order or repeated"));
        }
        if stream.header.coverage != Coverage::of(&stream.facts) {
            return Err(CanonError::Form(
                "header counts that are not those of the facts",
            ));
        }
        Ok(stream)
    }

    /// `keccak256` of the canonical bytes: the one hash two parties compare.
    pub fn hash(&self) -> B256 {
        keccak256(self.encode())
    }
}
