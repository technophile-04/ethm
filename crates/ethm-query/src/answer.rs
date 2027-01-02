//! What a question is answered with, as types.

use alloy_consensus::constants::EMPTY_ROOT_HASH;
use alloy_primitives::{Address, B256, Bytes, FixedBytes, U256, U512};
use ethm_providers::{ChainId, NameOrigin, Pinned, ResolvedBy};
use ethm_state::ProxyPattern;
use ethm_views::{Value, ViewCall};
use serde::{Deserialize, Serialize};

use crate::{
    amount::{Amount, Price, Token},
    badge::Trust,
    replay::ReplayCard,
    sim::SimulationCard,
    source::SourceFound,
    why::WhyCard,
};

/// The answer to one command.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// The chain.
    pub chain: ChainId,
    /// The one block all of it is about. None for a transaction that is in no
    /// block yet.
    pub at: Option<At>,
    /// Where it came from.
    pub trust: Trust,
    /// The ENS names that addresses in the question were given by.
    pub resolved: Vec<ResolvedName>,
    /// What was asked for.
    pub data: Data,
}

/// A block as an answer names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct At {
    /// Its number.
    pub number: u64,
    /// Its hash.
    pub hash: B256,
    /// Its time in seconds. None when nobody asked.
    pub time: Option<u64>,
    /// Whether it is final. None when nobody asked.
    pub is_final: Option<bool>,
}

/// The part of an answer that each question has its own of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Data {
    /// A contract.
    Contract(Box<ContractCard>),
    /// An account that a key signs for.
    Wallet(Box<WalletCard>),
    /// A block.
    Block(Box<BlockCard>),
    /// A transaction.
    Transaction(Box<TransactionCard>),
    /// Calls, in the order they were asked.
    Calls {
        /// What came of each.
        calls: Vec<Called>,
        /// How often the node was asked. None when a name was looked up too,
        /// which may be at another node.
        round_trips: Option<usize>,
    },
    /// One event.
    Event(Box<DecodedEvent>),
    /// What contracts emitted.
    Logs(Box<LogsCard>),
    /// What happened in the last blocks.
    Tail(Box<TailCard>),
    /// What changed between two blocks.
    Diff(Box<DiffCard>),
    /// What transactions would do.
    Simulation(Box<SimulationCard>),
    /// What moved a View.
    Why(Box<WhyCard>),
    /// Why a transaction reverted.
    Path(Box<TransactionCard>),
    /// The source of what a contract runs.
    Source(Box<SourceFound>),
}

/// A name, and where it came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Named {
    /// The name.
    pub text: String,
    /// Who gives it.
    pub origin: NameOrigin,
}

/// An account that an answer mentions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Party {
    /// Its address.
    pub address: Address,
    /// Its name, when something gives it one.
    pub name: Option<Named>,
}

/// A value, and what it stands for when a rule says so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    /// The name the ABI gives it. It can be empty.
    pub name: String,
    /// The value.
    pub value: Value,
    /// What it is of.
    pub reading: Option<Reading>,
}

/// What an integer stands for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reading {
    /// So much of a token.
    Amount(Amount),
    /// The root of a price.
    Price(Price),
    /// The Label of an address.
    Label(String),
}

/// What an account holds of a token, and gains or loses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Money {
    /// An amount of a token.
    Amount(Amount),
    /// A number of a token that has no decimals, as it is.
    Raw {
        /// The token.
        token: Party,
        /// How many, without the sign.
        raw: U512,
        /// Whether it is less than nothing.
        negative: bool,
    },
    /// One token that is like no other.
    Item {
        /// The collection.
        token: Party,
        /// Which one.
        id: U256,
        /// Whether it went away.
        negative: bool,
    },
}

/// The code of a contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeCard {
    /// Its hash.
    pub hash: B256,
    /// Its size in bytes.
    pub size: usize,
}

/// Whose code a contract runs in place of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyCard {
    /// How it names that code.
    pub pattern: ProxyPattern,
    /// The beacon that is asked where the code is, when one is.
    pub beacon: Option<Party>,
    /// Where the code is. None when the beacon names nothing.
    pub implementation: Option<Party>,
    /// The code. None when there is none.
    pub code: Option<CodeCard>,
}

/// The source of the code that runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCard {
    /// Its name.
    pub name: String,
    /// How well it fits the code.
    pub origin: NameOrigin,
    /// The compiler with its version. It can be empty.
    pub compiler: String,
    /// How many files it has.
    pub files: usize,
}

/// What a function without arguments returns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Read {
    /// The function.
    pub function: String,
    /// What it returned.
    pub outputs: Vec<Shown>,
}

/// A contract.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractCard {
    /// The contract.
    pub account: Party,
    /// The ENS name it was asked for by.
    pub ens_name: Option<String>,
    /// The code at its address.
    pub code: CodeCard,
    /// Whose code it runs in place of that.
    pub proxy: Option<ProxyCard>,
    /// Where names came from. None when nothing describes the code.
    pub source: Option<SourceCard>,
    /// What it holds of the chain's own coin, in wei.
    pub balance: U256,
    /// The root of its storage. None when the node does not say.
    pub storage: Option<StorageRoot>,
    /// What its functions without arguments return, the telling ones first.
    pub reads: Vec<Read>,
    /// How many of those functions it has.
    pub readable: usize,
    /// What it emitted lately. None when nobody said in time.
    pub recent: Option<Recent>,
}

/// What the storage of an account comes to. One that runs code and has nothing
/// there keeps no key, no owner and no setting of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StorageRoot(pub B256);

impl StorageRoot {
    /// Whether no slot has a value.
    pub fn is_empty(self) -> bool {
        self.0 == EMPTY_ROOT_HASH
    }
}

/// What a contract emitted lately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recent {
    /// The blocks that were read.
    pub blocks: Blocks,
    /// How many events there are.
    pub count: usize,
    /// How many of each kind, the most frequent first.
    pub kinds: Vec<(Kind, usize)>,
    /// How to look at the most frequent kind further.
    pub further: Option<Further>,
}

/// What `logs` can make of a kind of event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Further {
    /// What each account gained and lost.
    Net,
    /// How many there are for each value of this field.
    Group(String),
}

/// What ENS says of an account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnsCard {
    /// The resolver that answered for the name. None when the name was found
    /// by the address.
    pub resolver: Option<Address>,
    /// The hosts of the gateways that were asked.
    pub gateways: Vec<String>,
    /// The name the account calls itself.
    pub primary: Primary,
}

/// The name an account set for itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Primary {
    /// The one it was asked for by, or the one it is shown with.
    Same,
    /// Another one.
    Other(String),
    /// None.
    NotSet,
    /// Nobody answered.
    Unknown,
}

/// An account that a key signs for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletCard {
    /// The account.
    pub account: Party,
    /// Its ENS name, which was asked for or which the account has set.
    pub ens_name: Option<String>,
    /// What ENS says. None when it was not asked.
    pub ens: Option<EnsCard>,
    /// How many transactions it sent.
    pub nonce: u64,
    /// Whose code it runs, by EIP-7702.
    pub delegate: Option<Party>,
    /// The root of its storage, when it runs code. None when the node does not
    /// say.
    pub storage: Option<StorageRoot>,
    /// What it holds of the chain's own coin, in wei.
    pub balance: U256,
    /// What it holds of the tokens that were checked.
    pub tokens: Vec<Money>,
    /// How many tokens with a Label were checked.
    pub checked: usize,
    /// How many others were, because they moved lately.
    pub checked_recent: usize,
    /// How many of those gave no answer.
    pub silent: usize,
    /// What it did lately. None when nobody said.
    pub activity: Option<ActivityCard>,
}

/// What an account did lately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityCard {
    /// The blocks in which everything was looked at.
    pub blocks: Blocks,
    /// Its last transactions and those that moved a token to it or from it,
    /// the newest first. Its own can be older than the blocks.
    pub transactions: Vec<ActivityLine>,
    /// Whether there are more in the blocks.
    pub more: bool,
    /// Why older transactions of its own are not here. None when nothing is
    /// left out.
    pub older: Option<Older>,
}

/// Why older transactions are missing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Older {
    /// The node does not keep state from so long ago.
    NotKept,
    /// Something else.
    Failed(String),
}

/// A transaction as an account sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityLine {
    /// Its hash.
    pub hash: B256,
    /// Its block.
    pub block: u64,
    /// Who sent it.
    pub from: Party,
    /// Whom it calls. None when it makes a contract.
    pub to: Option<Party>,
    /// Whether it succeeded.
    pub succeeded: Option<bool>,
    /// The function it calls. None when it calls nothing.
    pub call: Option<Kind>,
    /// What the account gained and lost by it.
    pub net: Vec<Money>,
}

/// A block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockCard {
    /// The hash of the one before.
    pub parent: B256,
    /// How many transactions it has.
    pub transactions: usize,
    /// The gas they used.
    pub gas_used: u64,
    /// The gas there was room for.
    pub gas_limit: u64,
    /// The price of gas that is burned.
    pub base_fee: Option<U256>,
    /// What came of its transactions. None without receipts.
    pub outcome: Option<BlockOutcome>,
}

/// What the receipts of a block say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockOutcome {
    /// What the transactions did that succeeded. None when a receipt does not
    /// say whether its transaction did, as before 2017.
    pub sent: Option<Sent>,
    /// The contracts that emitted the most, with how many events.
    pub busiest: Vec<(Party, usize)>,
    /// How many contracts emitted something.
    pub emitters: usize,
}

/// What the transactions of a block moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    /// How many reverted, so that what they sent stayed where it was.
    pub reverted: usize,
    /// What the others sent of the chain's own coin, in wei. What contracts
    /// sent on is not in it.
    pub sum: U256,
    /// How many transactions sent any.
    pub senders: usize,
    /// How many times tokens moved.
    pub token_transfers: usize,
    /// How many tokens did.
    pub tokens: usize,
}

/// What a transaction calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallCard {
    /// The whole calldata.
    pub data: Bytes,
    /// The function. None when nobody knows it.
    pub function: Option<CalledFunction>,
}

/// A function with the arguments of a call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalledFunction {
    /// Its name.
    pub name: String,
    /// The whole signature.
    pub signature: String,
    /// Who says so.
    pub origin: NameOrigin,
    /// The arguments. None when the calldata is not of its types.
    pub arguments: Option<Vec<Shown>>,
}

/// What an account gained and lost in a transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    /// The account.
    pub account: Party,
    /// The sum for each token.
    pub net: Vec<Money>,
}

/// A log with the names its ABI gives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedEvent {
    /// Its place in the block.
    pub index: u64,
    /// The block.
    pub block: u64,
    /// The hash of the block.
    pub block_hash: B256,
    /// The transaction that made it.
    pub transaction: B256,
    /// The contract that emitted it.
    pub emitter: Party,
    /// The event's name. None when nobody knows it.
    pub name: Option<String>,
    /// Who says so. None for an event of a standard, or when nobody does.
    pub origin: Option<NameOrigin>,
    /// Its fields. None when they cannot be read.
    pub fields: Option<Vec<Shown>>,
    /// The topics as they are.
    pub topics: Vec<B256>,
    /// The data as it is.
    pub data: Bytes,
}

/// A transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionCard {
    /// Its hash.
    pub hash: B256,
    /// Its place in the block.
    pub index: Option<u64>,
    /// Whether it is in a block whose receipts nobody who was asked keeps any
    /// more. What it emitted, what it paid and whether it succeeded is not
    /// known then.
    pub lacks_receipt: bool,
    /// Whether it succeeded. None while it is in no block, without a receipt,
    /// and for one from before receipts said.
    pub succeeded: Option<bool>,
    /// Who sent it.
    pub from: Party,
    /// Whom it calls. None when it makes a contract.
    pub to: Option<Party>,
    /// Whose code that runs by EIP-7702, when it is a wallet.
    pub delegate: Option<Party>,
    /// The wallets that it gives code to, or takes code from, by EIP-7702.
    pub authorizations: Vec<Authorized>,
    /// The contract it made.
    pub created: Option<Party>,
    /// What it sends, in wei.
    pub value: U256,
    /// What it calls. None when it calls nothing.
    pub call: Option<CallCard>,
    /// Which one of its sender it is.
    pub nonce: u64,
    /// The gas it may use.
    pub gas_limit: u64,
    /// The gas it used.
    pub gas_used: Option<U256>,
    /// What it paid for gas, in wei.
    pub paid: Option<U256>,
    /// What each account gained and lost, the sender first.
    pub moved: Vec<Moved>,
    /// What was emitted, in order.
    pub events: Vec<DecodedEvent>,
    /// What it did when it was run again. None for one that did not revert.
    pub replay: Option<ReplayCard>,
}

/// A wallet that a transaction gives the code of a contract. The chain skips
/// one that does not hold, such as one with another nonce, and a receipt does
/// not say which.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authorized {
    /// Who signed it. None when the signature is of no key.
    pub authority: Option<Party>,
    /// Whose code it runs from then on. None takes the code away.
    pub delegate: Option<Party>,
    /// The chain it holds on. None is every chain.
    pub chain: Option<U256>,
    /// The nonce of the wallet that it holds for.
    pub nonce: u64,
}

/// Blocks from one to another, both included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocks {
    /// The first.
    pub from: u64,
    /// The last.
    pub to: u64,
    /// How many seconds there are between the two. None when nobody said.
    pub seconds: Option<u64>,
    /// The first one that was asked for, when there was too much to read all.
    pub asked: Option<u64>,
}

impl Blocks {
    /// How many there are.
    pub fn count(&self) -> u64 {
        (self.to + 1).saturating_sub(self.from)
    }
}

/// An account that a question named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subject {
    /// The account.
    pub account: Party,
    /// The ENS name it was asked for by.
    pub ens_name: Option<String>,
}

/// A kind of event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kind {
    /// Its name. None when nobody knows it.
    pub name: Option<String>,
    /// Who says so. None for an event of a standard, or when nobody does.
    pub origin: Option<NameOrigin>,
}

/// What contracts emitted in some blocks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogsCard {
    /// The contracts. Every one when there is none here.
    pub targets: Vec<Subject>,
    /// The event that was asked for.
    pub event: Option<String>,
    /// The blocks that were read.
    pub blocks: Blocks,
    /// Why those before them were not, when the node did not give them. None
    /// when there were enough events without.
    pub stopped: Option<String>,
    /// How many events there are.
    pub count: usize,
    /// How many transactions made them.
    pub transactions: usize,
    /// How many there are of each kind, the most frequent first.
    pub kinds: Vec<(Kind, usize)>,
    /// What was asked to be made of them.
    pub found: Found,
}

/// What was made of logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Found {
    /// Those that were picked, in the order that was asked for.
    Events(Vec<DecodedEvent>),
    /// How many there are for each value of some fields.
    Groups {
        /// The fields.
        fields: Vec<String>,
        /// Those groups that were picked.
        groups: Vec<Group>,
        /// How many groups there are.
        total: usize,
    },
    /// What moved, by token, the one that moved most often first.
    Net {
        /// Those tokens that were picked.
        flows: Vec<Flow>,
        /// How many tokens moved.
        tokens: usize,
    },
}

impl Found {
    pub(crate) fn groups(fields: &[String], groups: Vec<Group>, total: usize) -> Self {
        Self::Groups {
            fields: fields.to_vec(),
            groups,
            total,
        }
    }
}

/// The logs that have some values in common.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// What they have in common.
    pub key: Vec<GroupKey>,
    /// How many there are.
    pub count: usize,
    /// The sum of each field that is an amount, by field and token.
    pub sums: Vec<(String, Amount)>,
}

/// One value that the logs of a group have in common.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupKey {
    /// A field of the event.
    Field(Shown),
    /// The contract that emitted them.
    Contract(Party),
    /// The transaction that made them.
    Transaction {
        /// Its hash.
        hash: B256,
        /// Its block.
        block: u64,
    },
    /// The block.
    Block(u64),
    /// The kind of event.
    Event(Kind),
}

/// What moved of one token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flow {
    /// The token.
    pub token: Party,
    /// How many events say so.
    pub events: usize,
    /// How many accounts have more or less of it after.
    pub accounts: usize,
    /// Those that gained the most.
    pub gained: Vec<NetLine>,
    /// Those that lost the most.
    pub lost: Vec<NetLine>,
}

/// What an account gained or lost of one token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetLine {
    /// The account.
    pub account: Party,
    /// All of it together.
    pub net: Money,
    /// The most that moved at once.
    pub largest: Money,
    /// The transaction that moved that.
    pub by: B256,
}

/// What happened in the last blocks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailCard {
    /// The accounts that were asked about. Every one when there is none here.
    pub targets: Vec<Subject>,
    /// The blocks that were read. There can be none.
    pub blocks: Blocks,
    /// The Views of the session on the accounts.
    pub followed: Vec<Followed>,
    /// What there is in the blocks.
    pub found: Tailed,
    /// Whether the last block commits to a Change List, so that its writes can
    /// be proven.
    pub has_change_lists: bool,
    /// The last block, for the next look to go on after.
    pub last: Pinned,
    /// Whether blocks of the look before are not on the chain any more.
    pub is_reorg: bool,
}

/// What there is in some blocks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tailed {
    /// The blocks that have something about the accounts, oldest first.
    Targets(Vec<TailBlock>),
    /// Every block, oldest first.
    Blocks(Vec<BlockLine>),
}

/// A View, with what it returned at both ends of some blocks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Followed {
    /// The View.
    pub view: NamedView,
    /// What it returned before the first block.
    pub before: Vec<Shown>,
    /// What it returned after the last one.
    pub after: Vec<Shown>,
}

/// A block as one line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockLine {
    /// Its number.
    pub number: u64,
    /// Its hash.
    pub hash: B256,
    /// Its time in seconds.
    pub time: u64,
    /// The rest of it.
    pub block: BlockCard,
}

/// What a block has about some accounts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailBlock {
    /// Its number.
    pub number: u64,
    /// Its hash.
    pub hash: B256,
    /// Its time in seconds.
    pub time: u64,
    /// How many events there are of each kind, those that the accounts emitted
    /// first.
    pub kinds: Vec<(Kind, usize)>,
    /// How many transactions call the accounts, by function.
    pub calls: Vec<(Kind, usize)>,
    /// What the accounts gained and lost.
    pub net: Vec<Moved>,
    /// The Views that returned something else after it.
    pub moves: Vec<ViewMove>,
    /// The transactions, in order.
    pub transactions: Vec<TailTransaction>,
}

/// A View that moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewMove {
    /// Its place among those that are followed.
    pub view: usize,
    /// What it returned before.
    pub before: Vec<Shown>,
    /// What it returned after.
    pub after: Vec<Shown>,
}

/// A transaction that is about some accounts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailTransaction {
    /// Its hash.
    pub hash: B256,
    /// Who sent it.
    pub from: Party,
    /// Whom it calls. None when it makes a contract.
    pub to: Option<Party>,
    /// Whether it succeeded. None when nobody was asked.
    pub succeeded: Option<bool>,
    /// The function it calls.
    pub call: Option<Kind>,
    /// What it emitted that is about the accounts.
    pub events: Vec<DecodedEvent>,
    /// What the accounts gained and lost by it.
    pub net: Vec<Moved>,
}

/// What changed of a contract between two blocks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffCard {
    /// The block at whose end it starts.
    pub from: At,
    /// The block at whose end it ends.
    pub to: At,
    /// The blocks between, whose events were read.
    pub blocks: Blocks,
    /// Whether the two ends were compared. A node need not have old state.
    pub is_compared: bool,
    /// Whose code it runs, when that changed.
    pub runs: Option<RunChange>,
    /// What it held at the start of the chain's own coin, in wei.
    pub balance: U256,
    /// The functions that returned something else.
    pub changed: Vec<ReadChange>,
    /// How many gave the same answer.
    pub same: usize,
    /// How many events there are.
    pub count: usize,
    /// How many of each kind.
    pub kinds: Vec<(Kind, usize)>,
    /// The newest event of some of the kinds.
    pub samples: Vec<DecodedEvent>,
    /// Whether the last block commits to a Change List, so that the writes can
    /// be proven.
    pub has_change_lists: bool,
    /// The contract at the end.
    pub after: ContractCard,
}

/// That a contract runs other code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunChange {
    /// Whose code it ran before. None when it was its own.
    pub before: Option<Party>,
    /// Whose code it runs now.
    pub after: Option<Party>,
    /// The block and the transaction that changed it, when an event says so.
    pub by: Option<(u64, B256)>,
}

/// A function that returned something else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadChange {
    /// The function.
    pub function: String,
    /// What it returned before. None when it was not there or gave nothing.
    pub before: Option<Vec<Shown>>,
    /// What it returned after.
    pub after: Option<Vec<Shown>>,
}

/// An ENS name with the address that a node said it has. Nothing checked that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedName {
    /// The name.
    pub name: String,
    /// The address.
    pub address: Address,
}

/// A View, and who named what it returns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedView {
    /// The View.
    #[serde(flatten)]
    pub call: ViewCall,
    /// Whose ABI the names are from. None when a question gave them, or when
    /// nobody said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<NameOrigin>,
    /// The ENS names that addresses in it were given by. A handle keeps them,
    /// so that what a node said of them is not taken for proven later on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved: Vec<ResolvedName>,
}

impl From<ViewCall> for NamedView {
    fn from(call: ViewCall) -> Self {
        Self {
            call,
            names: None,
            resolved: Vec::new(),
        }
    }
}

/// One call, and what came of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Called {
    /// The contract. None when it was not found out.
    pub contract: Option<Party>,
    /// The call. None when the question makes no call.
    pub view: Option<ViewCall>,
    /// Who calls, when the question says.
    pub from: Option<Address>,
    /// Who names what it returns. None when the question did.
    pub names: Option<NameOrigin>,
    /// The ENS names that addresses in the call were given by.
    pub resolved: Vec<ResolvedName>,
    /// What came of it.
    pub returned: Returned,
}

/// What came of a call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Returned {
    /// It returned these.
    Values(Vec<Shown>),
    /// It returned bytes that nobody can read, or none.
    Bytes(Bytes),
    /// It reverted.
    Reverted {
        /// What it reverted with.
        data: Bytes,
        /// What that says.
        error: Option<DecodedError>,
    },
    /// It was not asked, or got no answer. The others have theirs.
    Failed(Wrong),
}

/// Why one call of several has no answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wrong {
    /// Whether the question is at fault, and not the node.
    pub is_usage: bool,
    /// What is wrong.
    pub problem: String,
}

/// What a revert says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedError {
    /// The error's name. `Error` and `Panic` are the language's own.
    pub name: String,
    /// The first four bytes.
    pub selector: FixedBytes<4>,
    /// What is in it.
    pub arguments: Vec<Shown>,
    /// Who names it. None for the language's own.
    pub origin: Option<NameOrigin>,
}

impl EnsCard {
    pub(crate) fn of(by: &ResolvedBy, primary: Primary) -> Option<Self> {
        match by {
            ResolvedBy::Label => None,
            ResolvedBy::Ens { resolver, gateways } => Some(Self {
                resolver: Some(*resolver),
                gateways: gateways.clone(),
                primary,
            }),
        }
    }
}

impl Money {
    /// So much of a token, or a bare number of it when it has no decimals.
    pub(crate) fn new(token: Result<Token, Party>, raw: U512, negative: bool) -> Self {
        match token {
            Ok(token) => Self::Amount(Amount {
                raw,
                negative,
                token,
            }),
            Err(token) => Self::Raw {
                token,
                raw,
                negative,
            },
        }
    }
}
