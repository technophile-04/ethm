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
    Erc1967Role, HashOrder, KeyEnc, LayoutId, NameGrade, NameGrades, Root, SlotPath, Step,
    ValueKind,
};

use crate::{
    change_list::ValueGrade,
    fact::{
        Coord, Coverage, CrossCheck, Event, FORMAT, Fact, FactStream, Grades, KeyOrigin,
        NamedValue, Naming, PlaceGrade, StreamHeader, Subject, Verdict,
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

type Out = Vec<u8>;

fn list(out: &mut Out, body: impl FnOnce(&mut Out)) {
    let mut payload = Vec::new();
    body(&mut payload);
    Header {
        list: true,
        payload_length: payload.len(),
    }
    .encode(out);
    out.extend_from_slice(&payload);
}

/// An integer as its minimal big-endian bytes, with zero as the empty string.
fn uint(out: &mut Out, value: impl Encodable) {
    value.encode(out);
}

fn string(out: &mut Out, bytes: &[u8]) {
    bytes.encode(out);
}

fn tag(out: &mut Out, tag: u8) {
    list(out, |out| uint(out, tag));
}

fn option<T>(out: &mut Out, value: Option<&T>, encode: impl FnOnce(&mut Out, &T)) {
    list(out, |out| {
        if let Some(value) = value {
            encode(out, value);
        }
    });
}

fn each<T>(out: &mut Out, items: &[T], mut encode: impl FnMut(&mut Out, &T)) {
    list(out, |out| {
        for item in items {
            encode(out, item);
        }
    });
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

fn event_tag(event: Event) -> u8 {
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

const NAME_GRADES: [NameGrade; 3] = [NameGrade::Build, NameGrade::Getter, NameGrade::Tested];

/// The tag of a name grade. The tags are part of the format and stand on
/// their own: the order grades are printed in may change, and these may not.
/// They start at 2 because 0 and 1 are kept for `chain` and `hash`, which
/// are no name grades and are refused where a name grade is read.
fn name_grade_tag(grade: NameGrade) -> u8 {
    match grade {
        NameGrade::Build => 2,
        NameGrade::Getter => 3,
        NameGrade::Tested => 4,
    }
}

fn coord(out: &mut Out, at: &Coord) {
    list(out, |out| {
        uint(out, U256::from(at.chain_id));
        uint(out, U256::from(at.block_number));
        string(out, at.block_hash.as_slice());
        uint(out, U256::from(at.idx));
    });
}

fn path(out: &mut Out, path: &SlotPath) {
    list(out, |out| {
        list(out, |out| match path.root() {
            Root::Slot(slot) => {
                uint(out, 0u8);
                uint(out, *slot);
            }
            Root::Erc1967(role) => {
                uint(out, 1u8);
                uint(out, role_tag(*role));
            }
            Root::Erc7201(id) => {
                uint(out, 2u8);
                string(out, id.as_bytes());
            }
            Root::Keccak(id) => {
                uint(out, 3u8);
                string(out, id.as_bytes());
            }
        });
        each(out, path.steps(), |out, step| {
            list(out, |out| match step {
                Step::Key { key, enc, order } => {
                    uint(out, 0u8);
                    string(out, key);
                    tag(
                        out,
                        match enc {
                            KeyEnc::Word => 0,
                            KeyEnc::Raw => 1,
                            KeyEnc::Hashed => 2,
                        },
                    );
                    tag(
                        out,
                        match order {
                            HashOrder::KeySlot => 0,
                            HashOrder::SlotKey => 1,
                        },
                    );
                }
                Step::Deref => uint(out, 1u8),
                Step::Add(n) => {
                    uint(out, 2u8);
                    uint(out, *n);
                }
            });
        });
    });
}

fn hint(out: &mut Out, hint: &KeyHint) {
    list(out, |out| {
        uint(out, hint.slot());
        path(out, hint.path());
    });
}

fn boolean(out: &mut Out, value: &bool) {
    uint(out, u8::from(*value));
}

fn bytes(out: &mut Out, value: &Bytes) {
    string(out, value);
}

fn naming(out: &mut Out, naming: &Naming) {
    list(out, |out| {
        string(out, naming.layout.0.as_slice());
        string(out, naming.entry.as_bytes());
        each(out, &naming.keys, |out, kind| tag(out, kind_tag(*kind)));
        each(out, &naming.indices, |out, index| uint(out, *index));
        each(out, &naming.values, |out, value| {
            list(out, |out| {
                each(out, &value.label, |out, label| {
                    string(out, label.as_bytes())
                });
                tag(out, kind_tag(value.kind));
                uint(out, value.lo);
                uint(out, value.bits);
                string(out, &value.new);
                option(out, value.old.as_ref(), bytes);
                option(out, value.changed.as_ref(), boolean);
                boolean(out, &value.valid);
            });
        });
    });
}

fn value_grade(out: &mut Out, grade: ValueGrade) {
    tag(
        out,
        match grade {
            ValueGrade::Chain => 0,
            ValueGrade::Unverified => 1,
        },
    );
}

fn grades(out: &mut Out, grades: &Grades) {
    list(out, |out| {
        value_grade(out, grades.value);
        tag(
            out,
            match grades.place {
                PlaceGrade::Hash => 0,
                PlaceGrade::None => 1,
            },
        );
        // A set: the name grades by their tag, lowest first.
        list(out, |out| {
            let mut tags: Vec<u8> = grades.name.iter().map(name_grade_tag).collect();
            tags.sort_unstable();
            for name in tags {
                tag(out, name);
            }
        });
        tag(
            out,
            match grades.key_origin {
                KeyOrigin::None => 0,
                KeyOrigin::Committed => 1,
                KeyOrigin::Supplied => 2,
            },
        );
    });
}

fn fact(out: &mut Out, fact: &Fact) {
    list(out, |out| {
        coord(out, &fact.at);
        string(out, fact.account.as_slice());
        list(out, |out| {
            uint(out, fact.subject.tag());
            if let Subject::Storage(slot) = fact.subject {
                uint(out, slot);
            }
        });
        uint(out, fact.new);
        option(out, fact.old.as_ref(), |out, old| uint(out, *old));
        option(out, fact.path.as_ref(), path);
        option(out, fact.naming.as_ref(), naming);
        uint(out, fact.unexplained);
        grades(out, &fact.grades);
    });
}

fn stream_header(out: &mut Out, header: &StreamHeader) {
    list(out, |out| {
        uint(out, U256::from(header.format));
        uint(out, U256::from(header.chain_id));
        uint(out, U256::from(header.block_number));
        string(out, header.block_hash.as_slice());
        value_grade(out, header.value);
        string(out, header.change_list.as_slice());
        string(out, header.layout_set.as_slice());
        string(out, header.hint_set.as_slice());
        string(out, header.prestate.as_slice());
        list(out, |out| {
            let coverage = header.coverage;
            for count in [
                coverage.writes,
                coverage.named,
                coverage.located,
                coverage.dark,
            ] {
                uint(out, U256::from(count));
            }
        });
        each(out, &header.checks, |out, check| {
            list(out, |out| {
                uint(out, U256::from(check.idx));
                string(out, check.account.as_slice());
                tag(out, event_tag(check.event));
                option(out, check.log.as_ref(), |out, log| {
                    uint(out, U256::from(*log))
                });
                tag(
                    out,
                    match check.verdict {
                        Verdict::Matched => 0,
                        Verdict::LogWithoutWrite => 1,
                        Verdict::WriteWithoutLog => 2,
                    },
                );
                each(out, &check.slots, |out, slot| uint(out, *slot));
            });
        });
    });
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
            entry: inner.text()?,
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

    fn grades(&mut self) -> Read<Grades> {
        let mut inner = self.list()?;
        let value = inner.value_grade()?;
        let place = match inner.tag()? {
            0 => PlaceGrade::Hash,
            1 => PlaceGrade::None,
            _ => return Err(CanonError::Form("an unknown place grade")),
        };
        let tags = inner.each(Reader::tag)?;
        if !tags.is_sorted_by(|a, b| a < b) {
            return Err(CanonError::Form("name grades out of order or repeated"));
        }
        let names = tags
            .iter()
            .map(|tag| {
                NAME_GRADES
                    .into_iter()
                    .find(|grade| name_grade_tag(*grade) == *tag)
                    .ok_or(CanonError::Form("a grade that is not a name grade"))
            })
            .collect::<Read<Vec<_>>>()?;
        let key_origin = match inner.tag()? {
            0 => KeyOrigin::None,
            1 => KeyOrigin::Committed,
            2 => KeyOrigin::Supplied,
            _ => return Err(CanonError::Form("an unknown key origin")),
        };
        inner.end()?;
        Ok(Grades {
            value,
            place,
            name: NameGrades::of(&names),
            key_origin,
        })
    }

    fn fact(&mut self) -> Read<Fact> {
        let mut inner = self.list()?;
        let at = inner.coord()?;
        let account = Address::from(inner.fixed::<20>()?);
        let mut subject = inner.list()?;
        let parsed = match subject.int::<u8>()? {
            0 => Subject::Storage(subject.u256()?),
            1 => Subject::Balance,
            2 => Subject::Nonce,
            3 => Subject::Code,
            _ => return Err(CanonError::Form("an unknown subject")),
        };
        subject.end()?;
        let fact = Fact {
            at,
            account,
            subject: parsed,
            new: inner.u256()?,
            old: inner.option(Reader::u256)?,
            path: inner.option(Reader::path)?,
            naming: inner.option(Reader::naming)?,
            unexplained: inner.u256()?,
            grades: inner.grades()?,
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

fn encoded<T: ?Sized>(value: &T, encode: impl FnOnce(&mut Out, &T)) -> Vec<u8> {
    let mut out = Vec::new();
    encode(&mut out, value);
    out
}

/// The order of Facts in a stream.
pub(crate) fn fact_order(fact: &Fact) -> (u32, Address, u8, U256) {
    let slot = match fact.subject {
        Subject::Storage(slot) => slot,
        _ => U256::ZERO,
    };
    (fact.at.idx, fact.account, fact.subject.tag(), slot)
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
    encoded(at, coord)
}

/// Reads a coordinate from its canonical bytes.
pub fn decode_coord(bytes: &[u8]) -> Result<Coord, CanonError> {
    whole(bytes, Reader::coord)
}

/// The canonical bytes of a Slot Path.
pub fn encode_path(slot_path: &SlotPath) -> Vec<u8> {
    encoded(slot_path, path)
}

/// Reads a Slot Path from its canonical bytes. A path out of normal form is
/// refused.
pub fn decode_path(bytes: &[u8]) -> Result<SlotPath, CanonError> {
    whole(bytes, Reader::path)
}

impl KeyHint {
    /// The canonical bytes of the hint.
    pub fn encode(&self) -> Vec<u8> {
        encoded(self, hint)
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
        encoded(self.hints(), |out, hints| each(out, hints, hint))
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
        encoded(self, fact)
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
        encoded(self, stream_header)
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
        encoded(self, |out, stream| {
            list(out, |out| {
                stream_header(out, &stream.header);
                each(out, &stream.facts, fact);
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
    /// [`decode`]: crate::decode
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
