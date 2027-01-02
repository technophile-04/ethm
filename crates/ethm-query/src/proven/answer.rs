//! What a question on the proven path is, and what it is answered with.
//!
//! The daemon sends these to the CLI as they are. A value of a kernel crate
//! crosses as its canonical bytes where it has them.

use std::collections::BTreeMap;

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_core::{Coverage, Fact, FactStream, Header};
use ethm_eip8317::{Contradiction, NameGrade, NameGrades, ValueKind};
use ethm_providers::ChainId;
use ethm_registry::LayoutGrade;
use ethm_state::{Chain, CodeIdentity, HeadView, SourceMatch};
use ethm_views::{Outcome, Output, ReadSet, ViewCall, ViewDelta};
use serde::{Deserialize, Serialize};

use crate::{BlockAt, NamedView, ResolvedName, SimSpec, SourcePart, SourceWant};

/// A question for the proven path.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Question {
    /// The chain.
    #[serde(rename = "network")]
    pub chain: Chain,
    /// Layouts to try first.
    pub layouts: Vec<GivenLayout>,
    /// The block to read at, as the user named it.
    pub block: BlockAt,
    /// How to use the session's baseline.
    pub delta: Baseline,
    /// The verb.
    pub verb: Verb,
}

/// A Layout File the user gave, as bytes: the daemon may not see the same
/// files.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GivenLayout {
    /// The file.
    pub file: Bytes,
    /// The envelope beside it.
    pub envelope: Option<Bytes>,
}

/// How an answer uses the baseline its session keeps for the verb and
/// target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Baseline {
    /// Not at all.
    Ignore,
    /// Only what changed since it, and then move it here.
    Since,
    /// Everything, and then move it here.
    Reset,
}

/// What a user can point at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// An address.
    Account(Address),
    /// An ENS name.
    Name(String),
    /// The Label of an address.
    Label(String),
    /// A transaction hash.
    Transaction(B256),
    /// The block in [`Question::block`].
    Block,
    /// A handle of the session, such as `@c1`.
    Handle(String),
}

/// One verb with its own arguments.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    /// What is this?
    Show {
        /// What to show.
        target: Target,
        /// Slots with the name a reader expects there.
        check_slots: Vec<(U256, String)>,
    },
    /// What happened since the last look?
    Tail {
        /// The contracts to look at, or every one.
        contracts: Vec<Target>,
        /// The first block, in place of the cursor.
        from: Option<BlockAt>,
        /// So many blocks, in place of the cursor.
        last: Option<u64>,
        /// Whether the session goes on from here the next time.
        moves: bool,
        /// The end of the last answer, for a reader that follows the head.
        after: Option<Cursor>,
        /// How long to wait for a new head when there is none.
        wait_ms: u64,
    },
    /// What changed between two points?
    Diff {
        /// The contract.
        contract: Target,
        /// Count changes after the end of this block. `None` is the
        /// session's baseline or, without one, the block before.
        after: Option<BlockAt>,
        /// Count changes of this many blocks.
        last: Option<u64>,
    },
    /// Everything behind a write or a transaction.
    Inspect {
        /// Which one.
        target: Target,
    },
    /// What code runs here?
    Source {
        /// The contract.
        contract: Target,
        /// Which part of it.
        want: SourceWant,
    },
    /// Why did this move?
    Why(Why),
}

/// What a reader asks the reason of.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// What a function of a contract returns.
    Call {
        /// The contract.
        contract: Target,
        /// The function: `name(types)(returns)`, or only its name when a
        /// verified ABI has the rest.
        signature: String,
        /// Its arguments as text. A handle stands for its address.
        args: Vec<String>,
    },
    /// A View of this session, such as `@v1`, or a write, such as `@w1`.
    Handle(String),
}

/// A block a reader has seen up to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// The number.
    pub number: u64,
    /// The hash.
    pub hash: B256,
}

/// The answer of one verb.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// To `show`.
    Shown(Shown),
    /// To `tail`.
    Tail(Box<Tail>),
    /// To `diff`.
    Diff(Box<RangeDiff>),
    /// To `inspect`.
    Inspected(Box<Inspected>),
    /// To `source`.
    Source(Box<SourceAnswer>),
    /// To `why` for a View.
    Viewed(Box<Viewed>),
    /// To `why` for a write.
    Written(Box<Written>),
}

impl Answer {
    /// The ENS names that addresses in the question were given by. What a node
    /// said of them is not proven, and a handle of such an account keeps that.
    pub fn resolved(&self) -> Vec<ResolvedName> {
        let (address, name) = match self {
            Self::Shown(Shown::Contract(card)) => (card.account, &card.name),
            Self::Diff(range) => (range.account, &range.name),
            Self::Source(found) => (found.identity.account, &found.name),
            Self::Tail(tail) => return tail.resolved.clone(),
            Self::Viewed(viewed) => return viewed.resolved.clone(),
            Self::Shown(Shown::Changes(_)) | Self::Inspected(_) | Self::Written(_) => {
                return Vec::new();
            }
        };
        let found = name.clone().map(|name| ResolvedName { name, address });
        found.into_iter().collect()
    }
}

/// What stands behind the values of a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// The header is trusted and commits to the Change List.
    Checked,
    /// The header is trusted and commits to no Change List.
    NoCommitment,
    /// Nothing vouches for the header.
    UntrustedHeader,
}

/// The block an answer is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockLine {
    /// The number.
    pub number: u64,
    /// The hash.
    pub hash: B256,
    /// Whether it can still be undone.
    pub finalized: bool,
    /// What stands behind it.
    pub standing: Standing,
}

impl BlockLine {
    /// The line of a block, held against the head.
    pub fn of(head: &HeadView, header: &Header, trusted: bool) -> Self {
        Self {
            number: header.number(),
            hash: header.hash(),
            finalized: header.number() <= head.finalized.number(),
            standing: match (trusted, header.change_list_hash()) {
                (false, _) => Standing::UntrustedHeader,
                (true, None) => Standing::NoCommitment,
                (true, Some(_)) => Standing::Checked,
            },
        }
    }
}

/// The answer to `show`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shown {
    /// An account.
    Contract(Box<Card>),
    /// A block, a transaction or one write.
    Changes(Box<Changes>),
}

/// The names of contracts, for those whose source matches exactly.
pub type Names = BTreeMap<Address, String>;

/// The changes of one block.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Changes {
    /// The block.
    pub block: BlockLine,
    /// The hash of each of its transactions.
    pub transactions: Vec<B256>,
    /// The one transaction asked about, by its index.
    pub tx: Option<u32>,
    /// The one write asked about.
    #[serde(with = "one_fact")]
    pub write: Option<Fact>,
    /// The whole block's Stream.
    #[serde(with = "stream")]
    pub stream: FactStream,
    /// What the block shows wrong about layouts that were used, by layout.
    pub contradictions: Vec<(B256, Contradiction)>,
    /// What contracts are called.
    pub names: Names,
    /// Contracts that got no layout because the backend does not serve the
    /// state from before the block.
    pub unread: Vec<Address>,
    /// Why some source could not be looked up.
    pub source_problem: Option<String>,
    /// What it was compared with, for `--delta`.
    pub since: Option<Since>,
    /// Whether it is, in all its parts, what the baseline saw.
    pub unchanged: bool,
}

/// Where the source of some code comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLine {
    /// The contract's name.
    pub name: String,
    /// The compiler with its version.
    pub compiler: String,
    /// How well it matches the code.
    pub matched: SourceMatch,
}

/// The layout in use for a contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutLine {
    /// Its id.
    pub id: B256,
    /// What stands behind its names.
    pub grade: LayoutGrade,
}

/// One named value a contract holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveValue {
    /// The slot.
    pub slot: U256,
    /// The labels down to the value.
    pub label: Vec<String>,
    /// How it is shown.
    #[serde(with = "kind")]
    pub kind: ValueKind,
    /// The lowest bit in the slot.
    pub lo: u16,
    /// The width in bits.
    pub bits: u16,
    /// The value, big-endian.
    pub value: Bytes,
    /// The value at the baseline, when it was another one.
    pub old: Option<Bytes>,
    /// Whether the bytes are a value of the type.
    pub valid: bool,
    /// The enum member's name.
    pub enum_name: Option<String>,
    /// What its name has earned.
    #[serde(with = "name_grades")]
    pub grades: NameGrades,
}

impl LiveValue {
    /// Where it sits.
    pub fn place(&self) -> ValuePlace {
        ValuePlace {
            slot: self.slot,
            lo: self.lo,
            bits: self.bits,
        }
    }
}

/// A change of the code an account runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upgrade {
    /// The block.
    pub block: u64,
    /// The block access index from which the new code runs.
    pub idx: u32,
    /// The transaction that did it, when one did.
    pub transaction: Option<B256>,
    /// What ran before.
    pub before: CodeIdentity,
    /// What runs from then on.
    pub after: CodeIdentity,
}

/// Recent writes to a contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// The first block looked at.
    pub from: u64,
    /// The last one.
    pub to: u64,
    /// Every storage write.
    pub writes: u64,
    /// The named ones.
    pub named: u64,
    /// The located ones.
    pub located: u64,
    /// The dark ones.
    pub dark: u64,
}

/// Whether a slot holds what a reader expects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotCheck {
    /// The slot.
    pub slot: U256,
    /// The name the reader expects there.
    pub expected: String,
    /// What the layout of the running code says.
    pub verdict: SlotVerdict,
}

/// What a layout says of a slot and a name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotVerdict {
    /// The name is at the slot.
    Match,
    /// The layout has the name at the slot, and what the contract holds or
    /// writes shows the layout wrong about it.
    Contradicted,
    /// It is not.
    Mismatch {
        /// The names at the slot.
        found: Vec<String>,
        /// The slot the name is at, when there is such a name.
        actual: Option<U256>,
    },
    /// Nothing describes the running code.
    NoLayout,
}

/// What an answer was compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Since {
    /// The baseline's block number. `None` when there was no baseline.
    pub block: Option<u64>,
    /// Whether a reorg dropped the baseline's block, so everything is here.
    pub reorged: bool,
}

/// An account at a block.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Card {
    /// The block.
    pub block: BlockLine,
    /// The account.
    pub account: Address,
    /// The ENS name it was asked by, or that its handle came from. A node
    /// resolved it and nothing checked that.
    pub name: Option<String>,
    /// The balance in wei.
    pub balance: U256,
    /// What it runs.
    pub identity: CodeIdentity,
    /// Whether it holds anything in its own storage. `None` when it runs no
    /// code, and when the node has no proof of it.
    pub has_storage: Option<bool>,
    /// The source of what it runs.
    pub source: Option<SourceLine>,
    /// The source of the proxy itself.
    pub proxy_source: Option<SourceLine>,
    /// Why some source could not be looked up.
    pub source_problem: Option<String>,
    /// The layout of what it runs.
    pub layout: Option<LayoutLine>,
    /// What it says of itself as a token.
    pub token: Option<Token>,
    /// What it says of its own version.
    pub version: Option<Version>,
    /// The values at fixed slots. After a baseline, the changed ones.
    pub values: Vec<LiveValue>,
    /// How many values are not in `values` because they did not change.
    pub unchanged: usize,
    /// Changes of its code in the recent blocks.
    pub upgrades: Vec<Upgrade>,
    /// The code it ran when this session last looked, when that was other
    /// code, with the block of that look.
    pub ran_before: Option<(u64, B256)>,
    /// Writes to it in the recent blocks.
    pub recent: Option<Seen>,
    /// What those writes show wrong about its layout.
    pub contradictions: Vec<(B256, Contradiction)>,
    /// The slots a reader asked to check.
    pub slot_checks: Vec<SlotCheck>,
    /// What it was compared with, for `--delta`.
    pub since: Option<Since>,
}

/// What a contract's own functions say of it as a token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    /// The answer of `decimals()`.
    pub decimals: u8,
    /// The answer of `symbol()`. Anyone can give a token any symbol.
    pub symbol: Option<String>,
    /// Where the value is that `totalSupply()` is a getter of. It is an
    /// amount of the token.
    pub supply: Option<ValuePlace>,
    /// Whether everything these ran on was checked.
    pub checked: bool,
}

/// The answer of a contract's own `version()`. The author can put any text
/// there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    /// The text.
    pub text: String,
    /// Whether everything it ran on was checked.
    pub checked: bool,
}

/// Where one value sits in a contract's storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValuePlace {
    /// The slot.
    pub slot: U256,
    /// The lowest bit in the slot.
    pub lo: u16,
    /// The width in bits.
    pub bits: u16,
}

/// Blocks that were undone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reorg {
    /// The last block that stands.
    pub ancestor: u64,
    /// How many blocks the reader saw after it.
    pub dropped: u64,
}

/// One block of a `tail`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TailBlock {
    /// The block.
    pub block: BlockLine,
    /// The hash of each of its transactions. `None` when the block does
    /// nothing to the contracts asked about: its header and Change List say
    /// so, and no more of it was read.
    pub transactions: Option<Vec<B256>>,
    /// The writes in scope by class.
    #[serde(with = "coverage")]
    pub coverage: Coverage,
    /// The Facts in scope: of the contracts asked about, or of all.
    #[serde(with = "facts")]
    pub facts: Vec<Fact>,
    /// What the block shows wrong about layouts that were used.
    pub contradictions: Vec<(B256, Contradiction)>,
    /// Standard events in scope that the writes do not bear out.
    pub failed_checks: u32,
    /// Code changes of the contracts asked about.
    pub upgrades: Vec<Upgrade>,
}

/// The most blocks one `tail` shows.
pub const TAIL: u64 = 32;

/// The answer to `tail`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tail {
    /// The head it reached, which is where the next one starts.
    pub head: Cursor,
    /// The contracts asked about.
    pub contracts: Vec<Address>,
    /// The ENS names that some of them were asked by. That these are their
    /// addresses is not proven.
    pub resolved: Vec<ResolvedName>,
    /// What contracts are called.
    pub names: Names,
    /// The blocks, oldest first.
    pub blocks: Vec<TailBlock>,
    /// Blocks before these that are more than [`TAIL`] shows, first and last.
    pub skipped: Option<(u64, u64)>,
    /// The reorg since the last look.
    pub reorg: Option<Reorg>,
    /// Why some source could not be looked up.
    pub source_problem: Option<String>,
}

/// The answer to `diff`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RangeDiff {
    /// The contract.
    pub account: Address,
    /// The ENS name it was asked by, or that its handle came from. A node
    /// resolved it and nothing checked that.
    pub name: Option<String>,
    /// The state that is compared with: the end of this block.
    pub after: BlockLine,
    /// The last block of the range.
    pub to: BlockLine,
    /// What contracts are called.
    pub names: Names,
    /// One Fact per place that holds another value: the last write there,
    /// with the value from the start of the range as the old one.
    #[serde(with = "facts")]
    pub facts: Vec<Fact>,
    /// The transaction of each of those writes, when one did it.
    pub by: Vec<Option<B256>>,
    /// Every storage write in the range.
    pub writes: u64,
    /// Places that were written and hold what they held.
    pub restored: u64,
    /// Changes of its code in the range.
    pub upgrades: Vec<Upgrade>,
    /// What the range shows wrong about its layouts.
    pub contradictions: Vec<(B256, Contradiction)>,
    /// Why some source could not be looked up.
    pub source_problem: Option<String>,
    /// What it was compared with, for `--delta`.
    pub since: Option<Since>,
}

/// Everything behind a handle.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Inspected {
    /// A write.
    Write {
        /// Its block.
        block: BlockLine,
        /// The transaction, when one did it.
        transaction: Option<B256>,
        /// The write.
        #[serde(with = "fact")]
        fact: Box<Fact>,
        /// What the account ran when it wrote. `None` when the backend keeps
        /// no state that old.
        identity: Option<CodeIdentity>,
        /// The evidence for the layout that named it, as its envelope file.
        evidence: Option<Bytes>,
        /// What the block shows wrong about layouts that were used.
        contradictions: Vec<(B256, Contradiction)>,
    },
    /// A transaction.
    Transaction {
        /// Its block.
        block: BlockLine,
        /// Its hash.
        hash: B256,
        /// Its index in the block.
        index: u32,
        /// The account called.
        to: Option<Address>,
        /// The calldata.
        input: Bytes,
        /// The number of events it logged.
        logs: usize,
        /// Its storage writes by class.
        #[serde(with = "coverage")]
        coverage: Coverage,
        /// What the block shows wrong about layouts it was read with.
        contradictions: Vec<(B256, Contradiction)>,
        /// Contracts that got no layout because the backend does not serve
        /// the state from before the block.
        unread: Vec<Address>,
        /// Why some source could not be looked up.
        source_problem: Option<String>,
    },
}

/// The answer to `source`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceAnswer {
    /// The block.
    pub block: BlockLine,
    /// The ENS name it was asked by, or that its handle came from. A node
    /// resolved it and nothing checked that.
    pub name: Option<String>,
    /// What the contract runs there.
    pub identity: CodeIdentity,
    /// Where the source comes from.
    pub source: SourceLine,
    /// The part asked for.
    pub part: SourcePart,
    /// Whether the code is the one of the baseline, for `--delta`. The part
    /// is empty then.
    pub unchanged_since: Option<u64>,
    /// What it was compared with, for `--delta`.
    pub since: Option<Since>,
}

/// The answer to `why` for a View.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Viewed {
    /// The block it was run at the end of.
    pub block: BlockLine,
    /// The View.
    pub call: ViewCall,
    /// The ENS names in the question. The View asks about these addresses, and
    /// that they are the ones that were meant is not proven.
    pub resolved: Vec<ResolvedName>,
    /// What it returned.
    pub outcome: Outcome,
    /// Everything it read.
    pub reads: ReadSet,
    /// Whether all of that was checked.
    pub checked: bool,
    /// The block whose end it is compared with. `None` when the state there
    /// is not served.
    pub after: Option<Cursor>,
    /// Whether that is where this session last looked at the View.
    pub resumed: bool,
    /// The reorg since that look.
    pub reorg: Option<Reorg>,
    /// Each block that moved it, oldest first.
    pub moves: Vec<Moved>,
    /// Blocks in between that wrote to nothing it reads.
    pub untouched: usize,
    /// Why the blocks in between were not followed, when they were not.
    pub gap: Option<String>,
    /// What contracts are called.
    pub names: Names,
    /// What the blocks show wrong about layouts that were used.
    pub contradictions: Vec<(B256, Contradiction)>,
    /// Why some source could not be looked up.
    pub source_problem: Option<String>,
}

impl Viewed {
    /// The View as a handle keeps it.
    pub fn view(&self) -> NamedView {
        NamedView {
            resolved: self.resolved.clone(),
            ..self.call.clone().into()
        }
    }
}

/// One change of a View.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Moved {
    /// The block whose end has the old value.
    pub after: Cursor,
    /// The block whose end has the new one. Without steps it can be any
    /// number of blocks later.
    pub block: Cursor,
    /// Whether the header commits to the list the steps come from.
    pub committed: bool,
    /// The change, step by step.
    pub delta: ViewDelta,
    /// The Facts that the steps cite.
    #[serde(with = "facts")]
    pub facts: Vec<Fact>,
    /// The transactions of the steps, by block access index.
    pub transactions: BTreeMap<u32, B256>,
}

/// The answer to `why` for a write.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Written {
    /// Its block.
    pub block: BlockLine,
    /// The write.
    #[serde(with = "fact")]
    pub fact: Box<Fact>,
    /// The transaction, when one did it.
    pub by: Option<Sent>,
    /// The standard events of the transaction that this write answers.
    pub logs: Vec<LogCheck>,
    /// What contracts are called.
    pub names: Names,
    /// What the block shows wrong about layouts that were used.
    pub contradictions: Vec<(B256, Contradiction)>,
    /// Why some source could not be looked up.
    pub source_problem: Option<String>,
}

/// A transaction as its sender signed it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sent {
    /// Its hash.
    pub hash: B256,
    /// Its index in the block.
    pub index: u32,
    /// Who signed it, from the signature. `None` when the backend does not
    /// serve its bytes.
    pub from: Option<Address>,
    /// The account called.
    pub to: Option<Address>,
    /// The calldata.
    pub input: Bytes,
    /// What the verified ABI of that account says the calldata asks for.
    pub call: Option<Asked>,
    /// The number of events it logged.
    pub logs: usize,
}

/// A decoded call.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Asked {
    /// The function's name.
    pub function: String,
    /// Its arguments.
    pub args: Vec<Output>,
}

/// A standard event held against the writes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogCheck {
    /// The event's name.
    pub event: String,
    /// The position of the log in its transaction.
    pub log: Option<u32>,
    /// Whether the writes bear it out.
    pub matched: bool,
    /// What the check showed, in words.
    pub verdict: String,
}

/// What a handle names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Thing {
    /// An account: `@cN`.
    Account(Address),
    /// A transaction: `@txN`.
    Transaction(B256),
    /// A write: `@wN`.
    Write(#[serde(with = "fact")] Box<Fact>),
    /// A View: `@vN`.
    View(Box<NamedView>),
    /// Transactions that were tried: `@sN`.
    Simulation(Box<SimSpec>),
    /// An event: `@eN`.
    Event {
        /// The hash of its block. The same transaction in another block made
        /// another event.
        block: B256,
        /// The transaction that made it.
        transaction: B256,
        /// Its place in the block.
        index: u64,
    },
}

impl Thing {
    /// What it is, whatever is known about it. A write keeps its handle and its
    /// baseline when a layout gives it a name, and a View when the types it
    /// returns become known.
    pub fn key(&self, chain: ChainId) -> B256 {
        match self {
            Self::Account(account) => account.into_word(),
            Self::Transaction(hash) => *hash,
            Self::Event {
                block,
                transaction,
                index,
            } => keccak256(
                [
                    block.as_slice(),
                    transaction.as_slice(),
                    &index.to_be_bytes(),
                ]
                .concat(),
            ),
            Self::View(view) => view.call.spec.id(chain.0),
            Self::Simulation(spec) => {
                let whole =
                    serde_json::to_vec(spec).expect("it has no map with other keys than text");
                keccak256(whole)
            }
            Self::Write(fact) => keccak256(
                [
                    fact.at.block_hash.as_slice(),
                    &fact.at.idx.to_be_bytes(),
                    fact.account.as_slice(),
                    &[fact.kind.tag()],
                    &fact
                        .storage()
                        .map_or(U256::ZERO, |storage| storage.slot)
                        .to_be_bytes::<32>(),
                ]
                .concat(),
            ),
        }
    }
}

/// How a value of another crate crosses the line: as its canonical bytes
/// where it has them.
macro_rules! canonical {
    ($module:ident, $type:ty, $encode:expr, $decode:expr) => {
        mod $module {
            use super::*;

            pub(super) fn serialize<S: serde::Serializer>(
                value: &$type,
                to: S,
            ) -> Result<S::Ok, S::Error> {
                let encode: fn(&$type) -> _ = $encode;
                encode(value).serialize(to)
            }

            pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(
                from: D,
            ) -> Result<$type, D::Error> {
                let decode = $decode;
                decode(Deserialize::deserialize(from)?).map_err(serde::de::Error::custom)
            }
        }
    };
}

canonical!(
    fact,
    Box<Fact>,
    |fact| Bytes::from(fact.encode()),
    |bytes: Bytes| Fact::decode(&bytes).map(Box::new)
);
canonical!(
    one_fact,
    Option<Fact>,
    |fact| fact.as_ref().map(|fact| Bytes::from(fact.encode())),
    |bytes: Option<Bytes>| bytes.map(|bytes| Fact::decode(&bytes)).transpose()
);
canonical!(
    facts,
    Vec<Fact>,
    |facts| facts
        .iter()
        .map(|fact| Bytes::from(fact.encode()))
        .collect::<Vec<_>>(),
    |all: Vec<Bytes>| all
        .iter()
        .map(|bytes| Fact::decode(bytes))
        .collect::<Result<Vec<_>, _>>()
);
canonical!(
    stream,
    FactStream,
    |stream| Bytes::from(stream.encode()),
    |bytes: Bytes| FactStream::decode(&bytes)
);
canonical!(
    coverage,
    Coverage,
    |coverage| [
        coverage.writes,
        coverage.named,
        coverage.located,
        coverage.dark
    ],
    |[writes, named, located, dark]: [u64; 4]| Ok::<_, String>(Coverage {
        writes,
        named,
        located,
        dark
    })
);
canonical!(
    kind,
    ValueKind,
    |kind| KINDS.iter().position(|known| known == kind),
    |position: Option<usize>| position
        .and_then(|position| KINDS.get(position).copied())
        .ok_or("no such kind of value")
);
canonical!(
    name_grades,
    NameGrades,
    |grades| GRADES.map(|grade| grades.contains(grade)),
    |held: [bool; 3]| Ok::<_, String>(
        GRADES
            .into_iter()
            .zip(held)
            .filter(|(_, held)| *held)
            .fold(NameGrades::none(), |grades, (grade, _)| grades.with(grade))
    )
);

const GRADES: [NameGrade; 3] = [NameGrade::Build, NameGrade::Getter, NameGrade::Tested];

const KINDS: [ValueKind; 7] = [
    ValueKind::Uint,
    ValueKind::Int,
    ValueKind::Address,
    ValueKind::Bool,
    ValueKind::Bytes,
    ValueKind::String,
    ValueKind::Length,
];
