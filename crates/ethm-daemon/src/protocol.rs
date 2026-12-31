//! What the CLI and the daemon say to each other: one JSON object per line.
//!
//! Both ends are the same binary, so the shapes are free to change with it.
//! Only [`Request::Hello`] and [`Reply::Mismatch`] have to stay readable by
//! every version, because they are how two versions find out.

use std::{collections::BTreeMap, path::PathBuf};

use alloy_primitives::{Address, B256, Bytes, U256};
use ethm_core::{Coverage, Fact, FactStream};
use ethm_eip8317::{Contradiction, NameGrade, NameGrades, ValueKind};
use ethm_providers::{ChainId, NodeChoice};
use ethm_query::{
    BlockAt, Calls, DiffAsked, LogsAsked, NamedView, SimAsked, SimSpec, TailAsked, WhyAsked,
};
use ethm_registry::{LayoutGrade, SnapshotId};
use ethm_state::{Chain, CodeIdentity, Endpoints, HeadTrust, SourceMatch};
use ethm_views::{Outcome, Output, ReadSet, ViewCall, ViewDelta};
use serde::{Deserialize, Serialize};

/// The version of the shapes below.
pub const PROTOCOL: u32 = 10;

/// One request of the CLI.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// The first line on every connection.
    Hello {
        /// The sender's [`PROTOCOL`].
        protocol: u32,
        /// The sender's build.
        build: String,
        /// How long the daemon may be idle, when the user said so.
        idle_ms: Option<u64>,
    },
    /// Reads something on the proven path.
    Read(Box<Read>),
    /// Asks a node, and takes its word.
    Ask(Box<Query>),
    /// Asks which chain a node is on.
    ChainOf(NodeChoice),
    /// Gives handles to what was printed of the last answer.
    Mint {
        /// The session they belong to.
        session: String,
        /// The chain the things are on.
        #[serde(rename = "network")]
        chain: ChainId,
        /// The things, in the order they were printed.
        things: Vec<Thing>,
    },
    /// Asks about the daemon.
    Status,
    /// Stops the daemon.
    Stop,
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

/// A question for the told path.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Query {
    /// The session.
    pub session: String,
    /// The node to ask. It says which chain this is about.
    pub node: NodeChoice,
    /// A node on mainnet for ENS, when this is about another chain.
    pub ens: Option<NodeChoice>,
    /// The block to answer at.
    pub at: BlockAt,
    /// The ABIs the user gave, the first one first.
    pub abis: Vec<GivenFile>,
    /// The project whose artifacts and deployments are looked at.
    pub project: Option<PathBuf>,
    /// How long the one who asks waits, in milliseconds.
    pub within_ms: Option<u64>,
    /// What is asked.
    pub question: Question,
}

/// A file the user gave, as bytes: the daemon may not see the same files.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GivenFile {
    /// Its name.
    pub name: String,
    /// What is in it.
    pub bytes: Bytes,
}

/// What the told path answers.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// What is this? The target is as the user wrote it.
    Show(String),
    /// What is in the block of [`Query::at`]?
    Block,
    /// What do these functions return?
    Call {
        /// The calls.
        asked: Calls,
        /// Where the state comes from that proves it, when that is asked for.
        proofs: Option<Endpoints>,
    },
    /// What would these transactions do?
    Sim {
        /// The transactions, and what is taken to be another than it is.
        asked: SimAsked,
        /// Where the state comes from that they start on, when it is to be
        /// proven.
        proofs: Option<Endpoints>,
    },
    /// What does this handle of a simulation name? It is run again.
    Simulation {
        /// The handle.
        handle: String,
        /// The same as for [`Question::Sim`].
        proofs: Option<Endpoints>,
    },
    /// What moved a View, or why did a transaction revert?
    Why(WhyAsked),
    /// What does this handle of an event name?
    Event {
        /// The handle.
        handle: String,
        /// Where the header and the receipts of its block come from, when it
        /// is to be proven.
        proofs: Option<Endpoints>,
    },
    /// What did these contracts emit?
    Logs {
        /// Which contracts and events, and what to make of them.
        asked: LogsAsked,
        /// Where the headers and receipts come from that prove it, when that is
        /// asked for.
        proofs: Option<Endpoints>,
    },
    /// What happened in the last blocks?
    Tail {
        /// Around which accounts, and in which blocks. The session's place is
        /// used and moved.
        asked: TailAsked,
        /// How long to wait for a new block when there is none.
        wait_ms: u64,
    },
    /// What changed of a contract between two blocks?
    Diff(DiffAsked),
}

/// What every read verb has.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Read {
    /// The session.
    pub session: String,
    /// The chain.
    #[serde(rename = "network")]
    pub chain: Chain,
    /// Where its data comes from.
    pub endpoints: Endpoints,
    /// The registry to look layouts up in.
    pub registry: Option<RegistryAt>,
    /// Layouts to try first.
    pub layouts: Vec<GivenLayout>,
    /// The block to read at, as the user named it.
    pub block: BlockAt,
    /// How to use the session's baseline.
    pub delta: Baseline,
    /// Whether it goes beside an answer that a node gave. Then no trusted head
    /// is waited for: the one at hand is used, or none.
    pub is_beside: bool,
    /// The verb.
    pub verb: Verb,
}

/// A registry as the user names it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RegistryAt {
    /// An absolute path or an `http(s)://` URL.
    pub at: String,
    /// The snapshot to read, by the hash of its file. Without it, the newest
    /// one is read, and one from a URL is not believed on any name.
    pub root: Option<B256>,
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
    /// The block in [`Read::block`].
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

/// A part of a verified source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceWant {
    /// The paths of the files and their sizes.
    Files,
    /// One file, by its path or the end of it.
    File(String),
    /// The ABI.
    Abi,
    /// The storage layout as an EIP-8317 file.
    Layout,
}

/// A block a reader has seen up to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// The number.
    pub number: u64,
    /// The hash.
    pub hash: B256,
}

/// One reply of the daemon.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// The builds match.
    Welcome,
    /// They do not, and this daemon stops now.
    Mismatch,
    /// What a verb read.
    Answer {
        /// The answer.
        answer: Answer,
        /// Why the head it was read under is not the newest trusted one,
        /// when it should have been.
        problem: Option<String>,
    },
    /// What a node said.
    Told(Box<ethm_query::Answer>),
    /// The chain a node is on.
    ChainOf(ChainId),
    /// A handle for each thing, in the order they were sent.
    Minted(Vec<String>),
    /// The answer to `daemon status`.
    Status(Box<Status>),
    /// The daemon stops.
    Stopped,
    /// There is no answer.
    Failed(Failed),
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

/// Why there is no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedKind {
    /// The question has no answer, whatever the chain holds.
    Usage,
    /// Bytes did not pass their check.
    Check,
    /// The backend does not have it, or was not reached.
    Missing,
    /// The same, because it takes state from too long ago for this node.
    /// Another node can have it.
    TooOld,
    /// It was asked too often.
    Busy,
    /// It was not reached, or gave nothing that is an answer.
    Unreached,
    /// A name stands for nothing.
    NoName,
    /// The handle was unused for so long that its place was given away.
    RefExpired,
    /// A reorg dropped what the handle names.
    RefReorged,
    /// The session's file could not be read or written.
    Session,
    /// A bug.
    Internal,
}

impl FailedKind {
    /// Whether the answer is only not there, and nothing is wrong.
    pub fn is_missing(self) -> bool {
        matches!(
            self,
            Self::Missing | Self::TooOld | Self::Busy | Self::Unreached | Self::NoName
        )
    }
}

/// A failure, in words that are not yet safe to print.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    /// Which kind.
    pub kind: FailedKind,
    /// What was expected and what was found. It can hold text from outside.
    pub message: String,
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
    /// The ENS name it was asked by. A node resolved it and nothing checked
    /// that.
    pub name: Option<String>,
    /// The balance in wei.
    pub balance: U256,
    /// What it runs.
    pub identity: CodeIdentity,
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

/// A part of a verified source, as its author wrote it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourcePart {
    /// Paths and sizes in bytes.
    Files(Vec<(String, usize)>),
    /// One file.
    File {
        /// Its path.
        path: String,
        /// Its text.
        text: String,
    },
    /// The ABI, as JSON.
    Abi(serde_json::Value),
    /// The storage layout, as an EIP-8317 file.
    Layout(serde_json::Value),
}

/// An ENS name with the address that a node said it has. Nothing checked that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedName {
    /// The name.
    pub name: String,
    /// The address.
    pub address: Address,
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

/// The answer to `daemon status`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    /// The daemon's [`PROTOCOL`].
    pub protocol: u32,
    /// Its build.
    pub build: String,
    /// Its process id.
    pub pid: u32,
    /// Seconds since it started.
    pub uptime: u64,
    /// How long it may be idle, in milliseconds. 0 is for ever.
    pub idle_ms: u64,
    /// The sessions it holds.
    pub sessions: Vec<SessionLine>,
    /// The chains it reads.
    #[serde(rename = "networks")]
    pub chains: Vec<ChainLine>,
    /// The nodes whose word it takes.
    pub nodes: Vec<NodeLine>,
    /// The registries its answers took layouts from.
    pub registries: Vec<RegistryLine>,
}

/// One node of the told path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeLine {
    /// The chain it is on.
    #[serde(rename = "network")]
    pub chain: ChainId,
    /// Its scheme and host.
    pub node: String,
}

/// One session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionLine {
    /// Its name.
    pub name: String,
    /// The handles it holds.
    pub handles: usize,
}

/// One chain as the daemon reads it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChainLine {
    /// The chain.
    #[serde(rename = "network")]
    pub chain: Chain,
    /// What serves it, with no secret in it.
    pub backend: String,
    /// The head, or why there is none.
    pub head: Result<BlockLine, String>,
    /// How headers are trusted.
    pub trust: HeadTrust,
    /// Why they are not, when they should be.
    pub problem: Option<String>,
    /// The bytes kept on disk.
    pub store: u64,
}

/// A registry in `daemon status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryLine {
    /// The directory, or the scheme and host.
    pub name: String,
    /// The snapshot in use, or why there is none.
    pub snapshot: Result<SnapshotId, String>,
    /// Whether the user has reason to believe it: it is their own directory,
    /// or they gave its root. Else no name from it has a grade, and its
    /// delegation rules are not used.
    pub vouched: bool,
}

/// Something a handle can name.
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// `daemon status --json` prints a [`Status`] as it is, so a [`Chain`] is
    /// still a `network` to whoever reads that.
    #[test]
    fn a_chain_is_a_network_on_the_wire() {
        let mint = Request::Mint {
            session: "default".into(),
            chain: Chain::Hoodi.into(),
            things: Vec::new(),
        };
        let sent = json!({ "session": "default", "network": "hoodi", "things": [] });
        assert_eq!(
            serde_json::to_value(&mint).unwrap(),
            json!({ "mint": sent })
        );

        let status = json!({
            "protocol": PROTOCOL, "build": "", "pid": 1, "uptime": 0, "idle_ms": 0,
            "sessions": [], "registries": [],
            "nodes": [{ "network": "base", "node": "https://node.example" }],
            "networks": [{
                "network": "hoodi", "backend": "node", "head": { "Err": "none" },
                "trust": HeadTrust::Unchecked, "problem": null, "store": 0,
            }],
        });
        let read: Status = serde_json::from_value(status.clone()).unwrap();
        assert_eq!(read.chains[0].chain, Chain::Hoodi);
        assert_eq!(serde_json::to_value(&read).unwrap(), status);
    }
}
