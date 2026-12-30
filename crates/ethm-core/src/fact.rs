//! The Fact: one entry of a Change List, with its place, its names and the
//! grades each of those has earned.
//!
//! This module owns the coverage class of a storage write and which grade
//! tokens a line prints. The field order of every struct here is its
//! canonical encoding, see [`canon`](crate::canon).

use alloc::{string::String, vec::Vec};

use alloy_primitives::{Address, B256, Bytes, U256};
use ethm_eip8317::{Contradiction, LayoutId, NameGrade, NameGrades, SlotPath, ValueKind};

use crate::change_list::ValueGrade;

/// The format of the canonical bytes. Any change to the shapes, the search
/// profile, the event table or the namespace dictionary bumps it.
pub const FORMAT: u32 = 1;

/// Where in a chain something happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coord {
    /// The chain.
    pub chain_id: u64,
    /// The block number.
    pub block_number: u64,
    /// The block hash.
    pub block_hash: B256,
    /// The EIP-7928 block access index: 0 for system calls before the
    /// transactions, `1..=n` for the transactions, `n + 1` for what follows.
    pub idx: u32,
}

/// What a Fact is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Subject {
    /// A storage slot.
    Storage(U256),
    /// The account's balance.
    Balance,
    /// The account's nonce.
    Nonce,
    /// The account's code. The Fact's value is `keccak256` of the new code.
    Code,
}

impl Subject {
    /// The tag in the canonical bytes, which also orders Facts.
    pub fn tag(&self) -> u8 {
        match self {
            Self::Storage(_) => 0,
            Self::Balance => 1,
            Self::Nonce => 2,
            Self::Code => 3,
        }
    }
}

/// Whether a slot's place was shown by recomputing hashes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceGrade {
    /// The path has a hashing step and it evaluates to the slot.
    Hash,
    /// No hash ties the slot to a path.
    None,
}

/// Where the keys of a hashed path came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOrigin {
    /// The path has no key that needed finding.
    None,
    /// The search found the keys in the block's own data. On a checked block
    /// the header commits to that data.
    Committed,
    /// An outside hint supplied the path.
    Supplied,
}

/// The grades of one Fact: four separate claims, never blended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grades {
    /// What backs the value.
    pub value: ValueGrade,
    /// What backs the place.
    pub place: PlaceGrade,
    /// What backs the names.
    pub name: NameGrades,
    /// Where the keys came from.
    pub key_origin: KeyOrigin,
}

/// The printed grade tokens, in print order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrustGrade {
    /// This slot got this value at this point.
    Chain,
    /// The slot sits at this path.
    Hash,
    /// Name and type from source that recompiles to the code.
    Build,
    /// Name from a public read function that returns this slot.
    Getter,
    /// Structure that agrees with live writes.
    Tested,
    /// A derived value.
    View,
    /// Nothing is known about place or name.
    Dark,
}

impl TrustGrade {
    /// The token as printed.
    pub fn token(self) -> &'static str {
        match self {
            Self::Chain => "chain",
            Self::Hash => "hash",
            Self::Build => "build",
            Self::Getter => "getter",
            Self::Tested => "tested",
            Self::View => "view",
            Self::Dark => "dark",
        }
    }

    pub(crate) fn of_name(grade: NameGrade) -> Self {
        match grade {
            NameGrade::Build => Self::Build,
            NameGrade::Getter => Self::Getter,
            NameGrade::Tested => Self::Tested,
        }
    }
}

/// One named value inside a slot.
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
    /// The new value, big-endian.
    pub new: Bytes,
    /// The old value, when the old slot value is known.
    pub old: Option<Bytes>,
    /// Whether the value changed. `None` when the old value is unknown.
    pub changed: Option<bool>,
    /// `false` when the bytes are not a value of the type.
    pub valid: bool,
}

/// What a layout says a slot holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Naming {
    /// The layout the names come from.
    pub layout: LayoutId,
    /// The top-level label the values share. Empty when the slot packs
    /// several top-level entries, whose labels then differ in their first
    /// element.
    pub entry: String,
    /// How to show each `Key` step of the path, outermost first.
    pub keys: Vec<ValueKind>,
    /// The array indices of the lowest value, outermost first. In a packed
    /// array the values that follow it under the same label are the next
    /// elements.
    pub indices: Vec<U256>,
    /// The values, sorted by `lo`.
    pub values: Vec<NamedValue>,
}

impl Naming {
    /// The array indices of the value at `position` in `values`, outermost
    /// first.
    ///
    /// `indices` are those of the lowest value. Values that share one label
    /// in one slot are the elements of a packed array in order, so each one
    /// after the first sits one element further along the innermost array.
    /// This is the one place that rule is applied.
    pub fn indices_of(&self, position: usize) -> Vec<U256> {
        let mut indices = self.indices.clone();
        let (Some(last), Some(value)) = (indices.last_mut(), self.values.get(position)) else {
            return indices;
        };
        let earlier = self.values[..position]
            .iter()
            .filter(|other| other.label == value.label)
            .count();
        *last = last.wrapping_add(U256::from(earlier));
        indices
    }
}

/// One entry of a Change List.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fact {
    /// Where it happened.
    pub at: Coord,
    /// The account that changed.
    pub account: Address,
    /// What changed.
    pub subject: Subject,
    /// The slot value, the balance, the nonce, or `keccak256` of the new
    /// code.
    pub new: U256,
    /// The value before, when known. Never a guess.
    pub old: Option<U256>,
    /// The place of a storage slot. `None` means it was not located.
    pub path: Option<SlotPath>,
    /// What a layout says the slot holds.
    pub naming: Option<Naming>,
    /// The changed bits no named value explains. With no old value these are
    /// the non-zero bits no named value explains.
    pub unexplained: U256,
    /// What backs the value, the place and the names.
    pub grades: Grades,
}

/// How much is known about a storage write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// A graded name explains every changed bit.
    Named,
    /// A checked hash ties the slot to a path, and no graded name explains it.
    Located,
    /// Neither. A low fixed slot with no layout is here: a small slot number
    /// proves nothing.
    Dark,
}

impl Class {
    /// The word as printed.
    pub fn word(self) -> &'static str {
        match self {
            Self::Named => "named",
            Self::Located => "located",
            Self::Dark => "dark",
        }
    }
}

impl Fact {
    /// The tokens a line prints: the union of the value, place and name
    /// grades in the fixed order. A storage write with neither place nor
    /// name prints `dark`, and `chain dark` means the write is real and
    /// nobody can read it.
    pub fn tokens(&self) -> Vec<TrustGrade> {
        let grades = &self.grades;
        let mut tokens = Vec::with_capacity(5);
        if grades.value == ValueGrade::Chain {
            tokens.push(TrustGrade::Chain);
        }
        if grades.place == PlaceGrade::Hash {
            tokens.push(TrustGrade::Hash);
        }
        tokens.extend(grades.name.iter().map(TrustGrade::of_name));
        let unplaced = grades.place == PlaceGrade::None && grades.name.is_empty();
        if unplaced && matches!(self.subject, Subject::Storage(_)) {
            tokens.push(TrustGrade::Dark);
        }
        tokens
    }

    /// The coverage class of a storage write, and `None` for a balance, a
    /// nonce or code.
    pub fn class(&self) -> Option<Class> {
        if !matches!(self.subject, Subject::Storage(_)) {
            return None;
        }
        let named =
            self.naming.is_some() && !self.grades.name.is_empty() && self.unexplained.is_zero();
        Some(if named {
            Class::Named
        } else if self.grades.place == PlaceGrade::Hash {
            Class::Located
        } else {
            Class::Dark
        })
    }
}

/// The storage writes of a stream by class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// Every storage write.
    pub writes: u64,
    /// The named ones.
    pub named: u64,
    /// The located ones.
    pub located: u64,
    /// The dark ones.
    pub dark: u64,
}

impl Coverage {
    /// Counts the storage writes among `facts`.
    pub fn of<'a>(facts: impl IntoIterator<Item = &'a Fact>) -> Self {
        let mut coverage = Self::default();
        for class in facts.into_iter().filter_map(Fact::class) {
            coverage.writes += 1;
            match class {
                Class::Named => coverage.named += 1,
                Class::Located => coverage.located += 1,
                Class::Dark => coverage.dark += 1,
            }
        }
        coverage
    }
}

/// The standard events the cross-check knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// ERC-20 `Transfer(address,address,uint256)`.
    Erc20Transfer,
    /// ERC-721 `Transfer(address,address,uint256)`, with the token id indexed.
    Erc721Transfer,
    /// ERC-20 `Approval(address,address,uint256)`.
    Erc20Approval,
    /// ERC-721 `Approval(address,address,uint256)`, with the token id indexed.
    Erc721Approval,
    /// ERC-1967 `Upgraded(address)`.
    Upgraded,
    /// ERC-1967 `AdminChanged(address,address)`.
    AdminChanged,
    /// ERC-1967 `BeaconUpgraded(address)`.
    BeaconUpgraded,
    /// EIP-7708 `Transfer(address,address,uint256)`: the protocol's own log
    /// of an ETH transfer, emitted by the system address.
    EthTransfer,
}

impl Event {
    pub(crate) const ALL: [Self; 8] = [
        Self::Erc20Transfer,
        Self::Erc721Transfer,
        Self::Erc20Approval,
        Self::Erc721Approval,
        Self::Upgraded,
        Self::AdminChanged,
        Self::BeaconUpgraded,
        Self::EthTransfer,
    ];

    /// The event's name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Erc20Transfer | Self::Erc721Transfer | Self::EthTransfer => "Transfer",
            Self::Erc20Approval | Self::Erc721Approval => "Approval",
            Self::Upgraded => "Upgraded",
            Self::AdminChanged => "AdminChanged",
            Self::BeaconUpgraded => "BeaconUpgraded",
        }
    }
}

/// What holding a standard event against the writes of its transaction
/// showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Every place the event names was written by the emitter.
    Matched,
    /// The emitter logged the event and did not write a place it names.
    LogWithoutWrite,
    /// A slot a standard owns was written with no event of that standard.
    WriteWithoutLog,
}

impl Verdict {
    /// The word as printed.
    pub fn word(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::LogWithoutWrite => "log_without_write",
            Self::WriteWithoutLog => "write_without_log",
        }
    }
}

/// One standard event held against the writes of its transaction.
///
/// The check is about places and never about amounts: the table knows that a
/// `Transfer` names two balance holders, and nothing about how a token
/// stores a balance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrossCheck {
    /// The block access index of the transaction.
    pub idx: u32,
    /// The account that emitted the event or was written.
    pub account: Address,
    /// The event.
    pub event: Event,
    /// The position of the log in its transaction. `None` when no log was
    /// emitted.
    pub log: Option<u32>,
    /// What the check showed.
    pub verdict: Verdict,
    /// The written slots that answer the event.
    pub slots: Vec<U256>,
}

/// Exactly which inputs produced a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamHeader {
    /// [`FORMAT`].
    pub format: u32,
    /// The chain.
    pub chain_id: u64,
    /// The block number.
    pub block_number: u64,
    /// The block hash.
    pub block_hash: B256,
    /// What backs the values.
    pub value: ValueGrade,
    /// `keccak256` of the Change List's RLP.
    pub change_list: B256,
    /// The root of the layouts in use.
    pub layout_set: B256,
    /// The root of the supplied hints.
    pub hint_set: B256,
    /// The root of the supplied prior values.
    pub prestate: B256,
    /// The storage writes by class.
    pub coverage: Coverage,
    /// The standard events checked against writes.
    pub checks: Vec<CrossCheck>,
}

/// The Facts of one block, in canonical order, under the header that says
/// what produced them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FactStream {
    /// What produced the Facts.
    pub header: StreamHeader,
    /// One Fact per entry of the Change List, ordered by block access index,
    /// account, subject and slot.
    pub facts: Vec<Fact>,
    /// Every time a write of this block showed a layout wrong, with the
    /// layout. These follow from the Facts and the layouts, so they are not
    /// in the canonical bytes, and a stream read from bytes has none.
    pub contradictions: Vec<(LayoutId, Contradiction)>,
}
