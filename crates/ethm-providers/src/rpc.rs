//! What a node is asked, as typed questions.

mod fold;
mod logs;
mod sent;
mod state;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes, U64, U256, hex};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json, value::RawValue};

pub use fold::{CallBlock, MULTICALL3};
pub use logs::{Enough, LogFilter, NewestLogs};
pub use state::{AccountState, Head, Hints, SentTransaction, StateAnswer, StateQuery, WholeBlock};

use crate::{
    answers::{Block, BlockRef, Pinned, Receipt},
    archive::{Archives, AskedArchive},
    cache::ToldCache,
    chain_rpc::{ChainRpc, RpcCall, RpcError},
    endpoint::{OUT_OF_TIME, is_over_in},
    failure::{Failure, RpcFailure, reverted, unreadable},
};

type Answer<T> = Result<T, RpcFailure>;

/// The result of a call as it was served.
type Said = Result<Box<RawValue>, RpcError>;

/// Who said something: the node itself, or the archive at this place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    Node,
    Archive(usize),
}

/// The result of a call with who gave it. What is kept is kept from this, so
/// that nothing of an archive is ever under the name of the node.
#[derive(Clone, Debug)]
struct Served {
    json: Box<RawValue>,
    by: By,
}

/// A call of a contract that changes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractCall {
    /// The contract.
    pub to: Address,
    /// The function and its arguments.
    pub data: Bytes,
    /// Who calls. A call that says so is never folded with others: inside
    /// `Multicall3` the caller is `Multicall3`.
    pub from: Option<Address>,
}

/// What came of a call. A revert is an answer too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Called {
    /// It returned this.
    Returned(Bytes),
    /// It reverted with this.
    Reverted(Bytes),
}

/// A transaction to try.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unsent {
    /// Who would send it.
    pub from: Address,
    /// Whom it calls. None makes a contract.
    pub to: Option<Address>,
    /// What it sends, in wei.
    pub value: U256,
    /// What it calls with.
    pub data: Bytes,
    /// The gas it may use. The node decides when nobody says.
    pub gas: Option<u64>,
    /// What it pays for gas. Code can read that. Without it gas is free.
    pub gas_price: Option<GasPrice>,
    /// What it says that it will read, which it pays for at the start.
    pub access_list: Vec<AccessEntry>,
}

/// What a transaction pays for each unit of gas, in wei.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GasPrice {
    /// This much.
    Flat(u128),
    /// The base fee of its block and a tip, and no more than `most` for both
    /// (EIP-1559).
    Capped {
        /// The most for both.
        most: u128,
        /// The most of it that is the tip.
        tip: u128,
    },
}

/// One account of the access list that a transaction has (EIP-2930).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessEntry {
    /// The account.
    pub address: Address,
    /// Its slots.
    pub storage_keys: Vec<B256>,
}

/// State that is taken to be another than it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateOverrides {
    /// The ETH of accounts, in wei.
    pub balances: BTreeMap<Address, U256>,
    /// The code of accounts.
    pub codes: BTreeMap<Address, Bytes>,
    /// Single slots. The others of an account stay as they are.
    pub slots: BTreeMap<(Address, U256), U256>,
}

/// The block that transactions are tried in. It is not there yet, so somebody
/// has to say what it is: with one that both sides are given, a node and a
/// local run have the same clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NextBlock {
    /// Its number.
    pub number: u64,
    /// Its time in seconds.
    pub timestamp: u64,
    /// The gas there is room for.
    pub gas_limit: u64,
    /// Who gets the fees.
    pub beneficiary: Address,
}

/// How long after a block the next one is, in seconds. That is Ethereum's rule.
const SLOT: u64 = 12;

impl NextBlock {
    /// The block that comes right after one, if nothing is missed: 12 seconds
    /// later, with the same room and the same address for the fees.
    pub fn after(number: u64, timestamp: u64, gas_limit: u64, beneficiary: Address) -> Self {
        Self {
            number: number + 1,
            timestamp: timestamp + SLOT,
            gas_limit,
            beneficiary,
        }
    }
}

/// What a transaction would do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Simulated {
    /// What it returns or reverts with.
    pub outcome: Called,
    /// The gas it uses.
    pub gas_used: u64,
    /// What it emits, in order. ETH that moves is here as a `Transfer` from
    /// [`ETH`].
    pub logs: Vec<SimulatedLog>,
}

/// A log of a transaction that was never sent, so it has no place in a block.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SimulatedLog {
    /// The contract that emits it, or [`ETH`].
    pub address: Address,
    /// Its topics.
    pub topics: Vec<B256>,
    /// The rest of it.
    pub data: Bytes,
}

/// The methods that a node can be without. It is asked for one of them once.
const OPTIONAL: [&str; 3] = [
    "eth_createAccessList",
    "eth_getBlockReceipts",
    "eth_simulateV1",
];

/// The code of JSON-RPC for parameters that a method does not take.
const BAD_PARAMS: i64 = -32602;

/// The address `eth_simulateV1` gives ETH that moves.
pub const ETH: Address = Address::repeat_byte(0xee);

/// What a node expects a call to read. It says what to fetch first, and
/// nothing more: only a run shows what a call reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessList {
    /// The accounts, each with its slots.
    pub accounts: Vec<(Address, Vec<B256>)>,
    /// The gas the call uses with this list.
    pub gas_used: u64,
}

/// A node, asked in types.
///
/// This is the one owner of how a node is asked: that every question about
/// state names one block by its hash, that calls are folded into one, that a
/// range of logs is split when a node refuses it, what a node was seen not to
/// do, what its errors mean, who is asked for what it does not have any more,
/// and what is kept of its answers.
///
/// All of it is told. See ADR 0014.
pub struct Rpc {
    node: Arc<dyn ChainRpc>,
    /// What is kept from one command to the next. It is reached through
    /// [`Rpc::cache`] alone.
    kept: Option<ToldCache>,
    unsupported: Arc<Mutex<BTreeSet<&'static str>>>,
    widths: Arc<logs::Widths>,
    folds: Arc<fold::Folds>,
    /// Whether the node was seen to take no hash for the block of its state.
    takes_no_hash: Arc<AtomicBool>,
    /// The newest block that it told of in this command.
    head: Arc<Mutex<Option<Pinned>>>,
    round_trips: Arc<AtomicUsize>,
    /// Who is asked for what the node does not have any more.
    archives: Archives,
    /// The newest block that it said is final. It stays so.
    last_final: Arc<Mutex<Option<u64>>>,
    /// Whether it was asked for that in this command.
    asked_final: Arc<AtomicBool>,
    /// The chain it is on, when that is known. Two chains can have the same
    /// transaction, so nothing of one is kept without it.
    chain: Option<u64>,
    /// Nothing is sent after this.
    last_start: Option<Instant>,
}

/// How often a node is asked again for a block that it told of itself, and how
/// long after. Behind one name there can be many nodes, and some of them have
/// the newest block a moment later.
const BEHIND: u32 = 4;
const A_MOMENT: Duration = Duration::from_millis(250);

pub(crate) fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Rpc {
    /// Asks `node`. What it says of a block is kept in `cache`, except when
    /// the node is on this machine or in its network: such a chain can be
    /// reset, and it is somebody's own.
    pub fn new(node: Arc<dyn ChainRpc>, cache: Option<ToldCache>) -> Self {
        Self {
            node,
            kept: cache,
            unsupported: Arc::default(),
            widths: Arc::default(),
            folds: Arc::default(),
            takes_no_hash: Arc::default(),
            head: Arc::default(),
            round_trips: Arc::default(),
            archives: Archives::default(),
            last_final: Arc::default(),
            asked_final: Arc::default(),
            chain: None,
            last_start: None,
        }
    }

    /// The same node, which is known to be on this chain.
    #[must_use]
    pub fn on_chain(self, id: u64) -> Self {
        Self {
            chain: Some(id),
            ..self
        }
    }

    /// The same node with archives behind it. What the node does not have any
    /// more is asked of them in this order, and of nobody else: neither is a
    /// question that it answers, nor one that it refuses for another reason.
    #[must_use]
    pub fn with_archives(self, archives: Vec<Arc<dyn ChainRpc>>) -> Self {
        let open = |node| Self {
            chain: self.chain,
            ..Self::new(node, self.kept.clone())
        };
        let archives = Archives::new(archives, open);
        Self { archives, ..self }
    }

    /// The same node with nobody behind it, for what does not say who was asked.
    #[must_use]
    pub fn alone(&self) -> Self {
        Self {
            archives: Archives::default(),
            ..self.until(None)
        }
    }

    /// The same node with what is known of it, for one command. Only the count
    /// of round trips starts again, and who was asked for what.
    pub fn for_command(&self) -> Self {
        Self {
            archives: self.archives.for_command(),
            asked_final: Arc::default(),
            ..self.aside()
        }
    }

    /// The same node for something that is asked beside the command, which
    /// nobody has to wait for. Whoever is asked there is asked by the command.
    #[must_use]
    pub fn aside(&self) -> Self {
        Self {
            head: Arc::default(),
            round_trips: Arc::default(),
            last_start: None,
            ..self.until(None)
        }
    }

    /// The archives that this command asked.
    pub fn asked_archives(&self) -> Vec<AskedArchive> {
        self.archives.asked()
    }

    /// Whether somebody can be asked for what the node does not have any more.
    pub fn has_archives(&self) -> bool {
        !self.archives.is_empty()
    }

    /// The same node in the same command, for questions that nobody wants an
    /// answer to when they start after `last_start`. This is the one place
    /// that holds them to it, so a question that takes many round trips, or is
    /// asked again, stops there too. A time that it is held to already is not
    /// made longer.
    #[must_use]
    pub fn until(&self, last_start: Option<Instant>) -> Self {
        let both = self.last_start.into_iter().chain(last_start);
        Self {
            node: self.node.clone(),
            kept: self.kept.clone(),
            unsupported: self.unsupported.clone(),
            widths: self.widths.clone(),
            folds: self.folds.clone(),
            takes_no_hash: self.takes_no_hash.clone(),
            head: self.head.clone(),
            round_trips: self.round_trips.clone(),
            archives: self.archives.clone(),
            last_final: self.last_final.clone(),
            asked_final: self.asked_final.clone(),
            chain: self.chain,
            last_start: both.min(),
        }
    }

    /// How often the node was asked.
    pub fn round_trips(&self) -> usize {
        self.round_trips.load(Ordering::Relaxed)
    }

    /// Whether anybody can reach the node. What a node of one's own says can
    /// be of a chain that is reset, so it is kept for one command.
    pub fn is_public(&self) -> bool {
        self.node.is_public()
    }

    /// The node's scheme and host.
    pub fn node(&self) -> String {
        self.node.name()
    }

    /// The id of the chain it is on.
    pub fn chain_id(&self) -> Answer<u64> {
        self.ask::<U64>("eth_chainId", json!([])).map(|id| id.to())
    }

    /// Finds the block that a command is about, for every question after.
    pub fn pin(&self, at: BlockRef) -> Answer<Pinned> {
        if let BlockRef::At(pinned) = at {
            return Ok(pinned);
        }
        self.head(at).map(|head| head.pinned())
    }

    /// A block with its transactions.
    pub fn block(&self, at: BlockRef) -> Answer<Block> {
        const PART: &str = "block";
        if let BlockRef::Hash(hash) | BlockRef::At(Pinned { hash, .. }) = at
            && let Some(block) = self.kept(hash, PART)
        {
            return Ok(block);
        }
        let (method, id) = block_id(at);
        let said = self.one(method, json!([id, true]))?;
        let block: Block = self.read_as(method, &said.json, "that block")?;
        self.same(method, at, block.hash)?;
        self.keep(block.hash, PART, &said);
        Ok(block)
    }

    /// What came of each transaction of a block, in order.
    pub fn block_receipts(&self, at: Pinned) -> Answer<Vec<Receipt>> {
        const METHOD: &str = "eth_getBlockReceipts";
        const PART: &str = "receipts";
        if let Some(receipts) = self.kept(at.hash, PART) {
            return Ok(receipts);
        }
        let said = self.one(METHOD, json!([at.hash]))?;
        let receipts: Vec<Receipt> = self.read_as(METHOD, &said.json, "that block's receipts")?;
        for receipt in &receipts {
            self.same(METHOD, BlockRef::At(at), receipt.block_hash)?;
        }
        self.keep(at.hash, PART, &said);
        Ok(receipts)
    }

    /// Calls a contract.
    pub fn call(&self, call: &ContractCall, at: Pinned) -> Answer<Called> {
        let mut answers = self.each(std::slice::from_ref(call), &by_hash(at));
        answers.pop().expect("each call has an answer")
    }

    /// Runs transactions one after another on the state after a block, without
    /// sending any. The node says which block they are in when nobody does.
    pub fn simulate(
        &self,
        transactions: &[Unsent],
        overrides: &StateOverrides,
        block: Option<NextBlock>,
        at: Pinned,
    ) -> Answer<Vec<Simulated>> {
        const METHOD: &str = "eth_simulateV1";
        #[derive(Deserialize)]
        struct Ran {
            calls: Vec<One>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct One {
            return_data: Bytes,
            gas_used: U64,
            status: U64,
            #[serde(default)]
            logs: Vec<SimulatedLog>,
            #[serde(default)]
            error: Option<Value>,
        }
        let calls: Vec<Value> = transactions.iter().map(Unsent::request).collect();
        let mut one = json!({ "calls": calls });
        if let Some(block) = block {
            one["blockOverrides"] = block.request();
        }
        if *overrides != StateOverrides::default() {
            one["stateOverrides"] = overrides.request();
        }
        let blocks = json!({ "blockStateCalls": [one], "traceTransfers": true });
        let ran: Vec<Ran> = self.found(METHOD, json!([blocks, by_hash(at)]), "that run")?;
        let ran: Vec<One> = ran.into_iter().flat_map(|block| block.calls).collect();
        if ran.len() != transactions.len() {
            return Err(self.odd(METHOD, "another number of results than of transactions"));
        }
        let one = |it: One| {
            // A client can leave the bytes of the revert in the error alone.
            let said = it.error.as_ref().and_then(|error| error["data"].as_str());
            let said = said
                .and_then(|data| hex::decode(data).ok())
                .map(Bytes::from);
            Simulated {
                outcome: if it.status.is_zero() {
                    Called::Reverted(
                        said.filter(|_| it.return_data.is_empty())
                            .unwrap_or(it.return_data),
                    )
                } else {
                    Called::Returned(it.return_data)
                },
                gas_used: it.gas_used.to(),
                logs: it.logs,
            }
        };
        Ok(ran.into_iter().map(one).collect())
    }

    /// Asks what each of these is going to read when it is the first to run
    /// after a block. That is one round trip.
    pub fn access_lists(&self, runs: &[Unsent], at: Pinned) -> Vec<Answer<AccessList>> {
        const METHOD: &str = "eth_createAccessList";
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Expects {
            access_list: Vec<AccessEntry>,
            gas_used: U64,
        }
        let call = |run: &Unsent| {
            let mut call = json!({ "to": run.to, "data": run.data });
            if !run.from.is_zero() {
                call["from"] = json!(run.from);
            }
            if !run.value.is_zero() {
                call["value"] = json!(run.value);
            }
            RpcCall {
                method: METHOD,
                params: json!([call, by_hash(at)]),
            }
        };
        let read = |said: Said| {
            let said = said.map_err(|error| self.failed(METHOD, &error))?;
            let listed: Expects = self.read_as(METHOD, &said, "that list")?;
            let accounts = listed.access_list.into_iter();
            Ok(AccessList {
                accounts: accounts.map(|it| (it.address, it.storage_keys)).collect(),
                gas_used: listed.gas_used.to(),
            })
        };
        let said = self.send(&runs.iter().map(call).collect::<Vec<_>>());
        said.into_iter().map(read).collect()
    }

    /// The code of an account. It is empty when there is none.
    pub fn code(&self, account: Address, at: Pinned) -> Answer<Bytes> {
        self.ask("eth_getCode", json!([account, by_hash(at)]))
    }

    /// The ETH of an account, in wei.
    pub fn balance(&self, account: Address, at: Pinned) -> Answer<U256> {
        self.ask("eth_getBalance", json!([account, by_hash(at)]))
    }

    /// How many transactions an account sent, or contracts it made.
    pub fn nonce(&self, account: Address, at: Pinned) -> Answer<u64> {
        self.ask::<U64>("eth_getTransactionCount", json!([account, by_hash(at)]))
            .map(|nonce| nonce.to())
    }

    /// The word in one storage slot.
    pub fn storage(&self, account: Address, slot: B256, at: Pinned) -> Answer<B256> {
        // Some clients leave out the zeros in front.
        self.ask::<U256>("eth_getStorageAt", json!([account, slot, by_hash(at)]))
            .map(B256::from)
    }

    fn ask<T: DeserializeOwned>(&self, method: &'static str, params: Value) -> Answer<T> {
        self.found(method, params, "it")
    }

    fn found<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        what: &str,
    ) -> Answer<T> {
        self.read_as(method, &self.one(method, params)?.json, what)
    }

    fn one(&self, method: &'static str, params: Value) -> Answer<Served> {
        let mut answers = self.serve(&[RpcCall { method, params }]);
        let answer = answers.pop().expect("each call has an answer");
        answer.map_err(|error| self.failed(method, &error))
    }

    /// Remembers the newest block that the node told of.
    fn told_of(&self, block: Pinned) {
        let mut head = held(&self.head);
        if head.is_none_or(|known| known.number <= block.number) {
            *head = Some(block);
        }
    }

    /// Sends calls for answers that are not kept: see [`Rpc::serve`].
    fn send(&self, calls: &[RpcCall]) -> Vec<Said> {
        let served = self.serve(calls).into_iter();
        served.map(|it| it.map(|it| it.json)).collect()
    }

    /// Sends calls in one round trip, and again for as long as whoever answers
    /// does not have the newest block yet and there is time. What the node does
    /// not have any more is asked of its archives, and when none of them has it
    /// the node's own word stands.
    fn serve(&self, calls: &[RpcCall]) -> Vec<Result<Served, RpcError>> {
        /// Somebody else sees to these. A range of logs can be too wide and not
        /// too old, and a receipt is only one in the block that the node said:
        /// see [`Rpc::old_receipts`].
        const HELD: [&str; 2] = ["eth_getLogs", "eth_getTransactionReceipt"];
        let head = *held(&self.head);
        let own = self.send_own(calls, |call, said| {
            head.is_some_and(|head| is_behind(call, said, head))
        });
        let by = By::Node;
        let own = own.into_iter().map(|it| it.map(|json| Served { json, by }));
        let mut all: Vec<Result<Served, RpcError>> = own.collect();
        if !self.has_archives() {
            return all;
        }
        let is_gone = |(call, said): &(&RpcCall, &Result<Served, RpcError>)| {
            let error = said.as_ref().err();
            let failure = error.map(|it| Failure::of(call.method, it));
            failure == Some(Failure::TooOld) && !HELD.contains(&call.method)
        };
        let gone = calls.iter().zip(&all).enumerate();
        let gone: Vec<usize> = gone
            .filter_map(|(at, it)| is_gone(&it).then_some(at))
            .collect();
        let again: Vec<RpcCall> = gone.iter().map(|at| calls[*at].clone()).collect();
        for (at, came) in gone.into_iter().zip(self.ask_archives(&again, |_, _| true)) {
            if let Some((said, by)) = came {
                // An error among these is what a contract reverted with.
                all[at] = said.map(|json| Served { json, by });
            }
        }
        all
    }

    /// Asks the archives, one after another until each call has a result that
    /// `is_it`. There is none for what nobody has. A range of logs that is too
    /// wide for one of them, and that no other one takes, has that error: there
    /// is something to do about it. Each comes with who said it, an error too.
    fn ask_archives(
        &self,
        calls: &[RpcCall],
        is_it: impl Fn(&RpcCall, &RawValue) -> bool,
    ) -> Vec<Option<(Said, By)>> {
        let too_wide = |call: &RpcCall, error: &RpcError| {
            Failure::of(call.method, error) == Failure::RangeTooWide
        };
        let mut all: Vec<Option<(Said, By)>> = vec![None; calls.len()];
        let mut open: Vec<usize> = (0..calls.len()).collect();
        for at in self.archives.order() {
            if open.is_empty() || is_over_in(Duration::ZERO, self.last_start) {
                break;
            }
            let archive = self.archives.nodes()[at].until(self.last_start);
            self.archives.note(archive.node(), false);
            self.round_trips.fetch_add(1, Ordering::Relaxed);
            let asked: Vec<RpcCall> = open.iter().map(|it| calls[*it].clone()).collect();
            let mut missing = Vec::new();
            for (place, said) in open.into_iter().zip(archive.send(&asked)) {
                let call = &calls[place];
                let (has_it, says_why) = match &said {
                    Ok(said) => (said.get() != "null" && is_it(call, said), false),
                    Err(error) => (
                        reverted(call.method, error).is_some(),
                        too_wide(call, error),
                    ),
                };
                if has_it {
                    self.archives.note(archive.node(), true);
                } else {
                    missing.push(place);
                }
                if has_it || says_why {
                    all[place] = Some((said, By::Archive(at)));
                }
            }
            open = missing;
            if open.is_empty() {
                self.archives.had_all(at);
            }
        }
        all
    }

    /// The one that said something, to keep what it said under its name.
    fn who(&self, by: By) -> &Self {
        match by {
            By::Node => self,
            By::Archive(at) => &self.archives.nodes()[at],
        }
    }

    /// What is kept of somebody's word, the node's own before that of an
    /// archive. One that it is found with is named in the answer.
    fn kept_by<T>(&self, find: impl Fn(&Self) -> Option<T>) -> Option<T> {
        let (found, node) = self.kept_with_who(find)?;
        self.is_by(&node);
        Some(found)
    }

    /// The same with the name of whose word it is, for one who may not use it.
    fn kept_with_who<T>(&self, find: impl Fn(&Self) -> Option<T>) -> Option<(T, String)> {
        let mut all = std::iter::once(self).chain(self.archives.nodes());
        all.find_map(|it| Some((find(it)?, it.node())))
    }

    fn send_own(&self, calls: &[RpcCall], behind: impl Fn(&RpcCall, &Said) -> bool) -> Vec<Said> {
        let mut said = self.send_once(calls);
        for _ in 0..BEHIND {
            let mut answers = calls.iter().zip(&said);
            if !answers.any(|(call, said)| behind(call, said))
                || is_over_in(A_MOMENT, self.last_start)
            {
                break;
            }
            thread::sleep(A_MOMENT);
            said = self.send_once(calls);
        }
        said
    }

    /// Sends calls in one round trip. A node that takes no hash for the block
    /// of its state is asked by the number instead: see [`Rpc::by_number`].
    fn send_once(&self, calls: &[RpcCall]) -> Vec<Said> {
        let Some(hash) = calls.iter().find_map(block_of_state) else {
            return self.send_as_is(calls);
        };
        if self.takes_no_hash.load(Ordering::Relaxed)
            && let Some(said) = self.by_number(calls, hash)
        {
            return said;
        }
        let said = self.send_as_is(calls);
        if !refuses_its_block(calls, &said) {
            return said;
        }
        match self.by_number(calls, hash) {
            Some(by_number) => {
                self.takes_no_hash.store(true, Ordering::Relaxed);
                by_number
            }
            None => said,
        }
    }

    /// Whether calls about one block got no answer for how that is named, or
    /// for its being too new.
    fn has_no_such_block(&self, calls: &[RpcCall], said: &[Said]) -> bool {
        let head = *held(&self.head);
        let is_new = |(call, said)| head.is_some_and(|head| is_behind(call, said, head));
        let is_by_hash = calls.iter().any(|it| block_of_state(it).is_some());
        (is_by_hash && refuses_its_block(calls, said)) || calls.iter().zip(said).any(is_new)
    }

    /// Asks calls that name a block by its hash by its number, for a node from
    /// before EIP-1898. The number can stand for another block at any time, so
    /// it is looked at again after all of them were answered. None when it does
    /// not stand for this block, or when that did not help.
    fn by_number(&self, calls: &[RpcCall], hash: B256) -> Option<Vec<Said>> {
        #[derive(Deserialize)]
        struct Head {
            number: U64,
            hash: B256,
        }
        let head = |method, id: Value| -> Option<Head> {
            let params = json!([id, false]);
            let said = self.send_as_is(&[RpcCall { method, params }]).pop()?;
            serde_json::from_str(said.ok()?.get()).ok()
        };
        let number = head("eth_getBlockByHash", json!(hash))?.number;
        let mut asked = calls.to_vec();
        for call in &mut asked {
            if block_of_state(call).is_some()
                && let Some(block) = call.params.as_array_mut().and_then(|it| it.last_mut())
            {
                *block = json!(number);
            }
        }
        let said = self.send_as_is(&asked);
        let after = head("eth_getBlockByNumber", json!(number))?;
        (after.hash == hash && !refuses_its_block(calls, &said)).then_some(said)
    }

    /// Sends calls in one round trip. A method that the node was seen not to
    /// have is not sent again, and nothing is once the time is over.
    fn send_as_is(&self, calls: &[RpcCall]) -> Vec<Said> {
        if is_over_in(Duration::ZERO, self.last_start) {
            let late = |_| Err(RpcError::Silent(OUT_OF_TIME.into()));
            return calls.iter().map(late).collect();
        }
        let lacks = held(&self.unsupported).clone();
        let has = |call: &&RpcCall| !lacks.contains(call.method);
        let sent: Vec<RpcCall> = calls.iter().filter(has).cloned().collect();
        let mut answers = match sent.is_empty() {
            true => Vec::new(),
            false => {
                self.round_trips.fetch_add(1, Ordering::Relaxed);
                self.node.send_until(&sent, self.last_start)
            }
        }
        .into_iter();
        let answer = |call: &RpcCall| {
            if lacks.contains(call.method) {
                return Err(RpcError::Refused {
                    code: -32601,
                    message: "method not found".into(),
                    data: None,
                    status: None,
                });
            }
            let answer = answers
                .next()
                .unwrap_or_else(|| Err(RpcError::Silent("fewer answers than questions".into())));
            if let Err(error) = &answer
                && OPTIONAL.contains(&call.method)
                && Failure::of(call.method, error) == Failure::Unsupported
            {
                held(&self.unsupported).insert(call.method);
            }
            answer
        };
        calls.iter().map(answer).collect()
    }

    fn read_as<T: DeserializeOwned>(
        &self,
        method: &'static str,
        said: &RawValue,
        what: &str,
    ) -> Answer<T> {
        if said.get() == "null" {
            return Err(self.odd(method, &format!("it does not have {what}")));
        }
        serde_json::from_str(said.get()).map_err(|error| self.odd(method, &unreadable(&error)))
    }

    fn failed(&self, method: &'static str, error: &RpcError) -> RpcFailure {
        RpcFailure {
            node: self.node.name(),
            method,
            failure: Failure::of(method, error),
        }
    }

    pub(crate) fn odd(&self, method: &'static str, problem: &str) -> RpcFailure {
        RpcFailure {
            node: self.node.name(),
            method,
            failure: Failure::Refused(problem.into()),
        }
    }

    /// Holds an answer to the block it was asked of.
    fn same(&self, method: &'static str, asked: BlockRef, said: B256) -> Answer<B256> {
        match asked {
            BlockRef::Hash(hash) | BlockRef::At(Pinned { hash, .. }) if hash != said => Err(self
                .odd(
                    method,
                    &format!("asked of block {hash}, it answered of {said}"),
                )),
            _ => Ok(said),
        }
    }

    /// Where the node's answers are kept. Whether it is a public one is asked
    /// each time: its name can lead to another address by now.
    fn cache(&self) -> Option<&ToldCache> {
        self.kept.as_ref().filter(|_| self.node.is_public())
    }

    fn kept<T: DeserializeOwned>(&self, hash: B256, part: &str) -> Option<T> {
        self.kept_by(|it| {
            let said = it.cache()?.of_block(&it.node(), hash, part)?;
            serde_json::from_str(said.get()).ok()
        })
    }

    fn keep(&self, hash: B256, part: &str, said: &Served) {
        let who = self.who(said.by);
        if let Some(cache) = who.cache() {
            cache.keep_of_block(&who.node(), hash, part, &said.json);
        }
    }
}

impl Unsent {
    fn request(&self) -> Value {
        let mut call =
            json!({ "from": self.from, "to": self.to, "value": self.value, "input": self.data });
        if let Some(gas) = self.gas {
            call["gas"] = json!(U64::from(gas));
        }
        match self.gas_price {
            None => {}
            Some(GasPrice::Flat(price)) => call["gasPrice"] = json!(U256::from(price)),
            Some(GasPrice::Capped { most, tip }) => {
                call["maxFeePerGas"] = json!(U256::from(most));
                call["maxPriorityFeePerGas"] = json!(U256::from(tip));
            }
        }
        if !self.access_list.is_empty() {
            call["accessList"] = json!(self.access_list);
        }
        call
    }
}

impl NextBlock {
    /// With no fee and no random number, which nobody knows before.
    fn request(&self) -> Value {
        json!({
            "number": U64::from(self.number),
            "time": U64::from(self.timestamp),
            "gasLimit": U64::from(self.gas_limit),
            "feeRecipient": self.beneficiary,
            "prevRandao": B256::ZERO,
            "baseFeePerGas": U64::ZERO,
        })
    }
}

impl StateOverrides {
    fn request(&self) -> Value {
        let mut all: BTreeMap<Address, serde_json::Map<String, Value>> = BTreeMap::new();
        for (account, balance) in &self.balances {
            let of = all.entry(*account).or_default();
            of.insert("balance".into(), json!(balance));
        }
        for (account, code) in &self.codes {
            all.entry(*account)
                .or_default()
                .insert("code".into(), json!(code));
        }
        for ((account, slot), value) in &self.slots {
            let of = all.entry(*account).or_default();
            let slots = of.entry("stateDiff").or_insert_with(|| json!({}));
            slots[B256::from(*slot).to_string()] = json!(B256::from(*value));
        }
        json!(all)
    }
}

impl ContractCall {
    /// A call by nobody in particular.
    pub fn new(to: Address, data: impl Into<Bytes>) -> Self {
        Self {
            to,
            data: data.into(),
            from: None,
        }
    }

    fn request(&self) -> Value {
        match self.from {
            Some(from) => json!({ "from": from, "to": self.to, "data": self.data }),
            None => json!({ "to": self.to, "data": self.data }),
        }
    }
}

/// The block parameter of [EIP-1898](https://eips.ethereum.org/EIPS/eip-1898).
fn by_hash(at: Pinned) -> Value {
    json!({ "blockHash": at.hash })
}

/// The hash that a question about state names its block by.
fn block_of_state(call: &RpcCall) -> Option<B256> {
    let block = call.params.as_array()?.last()?.as_object()?;
    let hash = block.get("blockHash").filter(|_| block.len() == 1)?;
    serde_json::from_value(hash.clone()).ok()
}

/// Whether an answer says that there is no such block, when it is one that the
/// node told of.
fn is_behind(call: &RpcCall, said: &Said, head: Pinned) -> bool {
    match said {
        Ok(said) => {
            let is_head =
                |id: &Value| *id == json!(head.hash) || *id == json!(U64::from(head.number));
            said.get() == "null" && call.params.get(0).is_some_and(is_head)
        }
        Err(RpcError::Refused { message, .. }) => {
            const WORDS: [&str; 3] = ["block not found", "header not found", "unknown block"];
            let message = message.to_ascii_lowercase();
            block_of_state(call) == Some(head.hash) && WORDS.iter().any(|it| message.contains(it))
        }
        Err(_) => false,
    }
}

/// Whether a node refused how all of these that are about state name their
/// block. When it took one of them, it was something else that was wrong.
fn refuses_its_block(calls: &[RpcCall], said: &[Said]) -> bool {
    let mut of_state = calls.iter().zip(said);
    of_state.all(|(call, said)| {
        block_of_state(call).is_none()
            || matches!(said, Err(RpcError::Refused { code, .. }) if *code == BAD_PARAMS)
    })
}

fn block_id(at: BlockRef) -> (&'static str, Value) {
    const BY_NUMBER: &str = "eth_getBlockByNumber";
    match at {
        BlockRef::Latest => (BY_NUMBER, json!("latest")),
        BlockRef::Finalized => (BY_NUMBER, json!("finalized")),
        BlockRef::Number(number) => (BY_NUMBER, json!(U64::from(number))),
        BlockRef::Hash(hash) | BlockRef::At(Pinned { hash, .. }) => {
            ("eth_getBlockByHash", json!(hash))
        }
    }
}
