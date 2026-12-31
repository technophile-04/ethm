//! What a question is answered with, as types.

use alloy_primitives::{Address, B256, Bytes, FixedBytes, U256};
use ethm_providers::{ChainId, NameOrigin, ResolvedBy};
use ethm_state::ProxyPattern;
use ethm_views::{Value, ViewCall};
use serde::{Deserialize, Serialize};

use crate::{
    amount::{Amount, Price, Token},
    badge::Trust,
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
        raw: U256,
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
    /// What its functions without arguments return, the telling ones first.
    pub reads: Vec<Read>,
    /// How many of those functions it has.
    pub readable: usize,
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
    /// What it holds of the chain's own coin, in wei.
    pub balance: U256,
    /// What it holds of the tokens that were checked.
    pub tokens: Vec<Money>,
    /// How many tokens were checked.
    pub checked: usize,
    /// How many of those gave no answer.
    pub silent: usize,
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
    /// Whether it succeeded. None while it is in no block, and for one from
    /// before receipts said.
    pub succeeded: Option<bool>,
    /// Who sent it.
    pub from: Party,
    /// Whom it calls. None when it makes a contract.
    pub to: Option<Party>,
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
}

impl From<ViewCall> for NamedView {
    fn from(call: ViewCall) -> Self {
        Self { call, names: None }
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
    pub(crate) fn new(token: Result<Token, Party>, raw: U256, negative: bool) -> Self {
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
