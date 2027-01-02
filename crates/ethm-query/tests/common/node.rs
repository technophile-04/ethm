//! A node of a small chain that a test writes down, for what no recording has:
//! contracts that are another thing from one block to the next.
//!
//! It answers like Geth. `Multicall3` is there, so what is folded really runs
//! as a fold, and who calls can be told apart.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_sol_types::{SolCall, SolValue, sol};
use ethm_providers::{
    AbiProvider, ChainRpc, Code, Described, MULTICALL3, NameOrigin, ProviderError, RpcCall,
    RpcError,
};
use serde_json::{
    Value, json,
    value::{RawValue, to_raw_value},
};

sol! {
    struct Call3 { address target; bool allowFailure; bytes callData; }
    struct Result3 { bool success; bytes returnData; }
    function aggregate3(Call3[] calls) returns (Result3[] results);
    function getEthBalance(address account) returns (uint256);
}

/// What a function gives to somebody. None reverts.
type Function = Arc<dyn Fn(Address) -> Option<Bytes> + Send + Sync>;

/// Whether a node has lost what a call asks for.
type Lost = fn(&RpcCall) -> bool;

/// A contract in one block.
#[derive(Clone, Default)]
pub(crate) struct Contract {
    code: Bytes,
    slots: BTreeMap<B256, B256>,
    functions: BTreeMap<[u8; 4], Function>,
}

impl Contract {
    pub(crate) fn new(code: &[u8]) -> Self {
        Self {
            code: Bytes::copy_from_slice(code),
            ..Self::default()
        }
    }

    pub(crate) fn slot(mut self, slot: B256, value: Address) -> Self {
        self.slots.insert(slot, value.into_word());
        self
    }

    pub(crate) fn gives(self, function: &str, value: impl SolValue) -> Self {
        let bytes = Bytes::from(value.abi_encode());
        self.tells(function, move |_| Some(bytes.clone()))
    }

    /// The answer of a function can depend on who calls it.
    pub(crate) fn tells(
        mut self,
        function: &str,
        with: impl Fn(Address) -> Option<Bytes> + Send + Sync + 'static,
    ) -> Self {
        let selector = keccak256(function)[..4].try_into().unwrap();
        self.functions.insert(selector, Arc::new(with));
        self
    }

    /// A token with these decimals, of which there are 5,000,000,000 parts.
    pub(crate) fn token(code: &[u8], decimals: u8) -> Self {
        Self::new(code)
            .gives("decimals()", U256::from(decimals))
            .gives("symbol()", "TOK".to_owned())
            .gives("totalSupply()", U256::from(5_000_000_000_u64))
    }
}

/// The log of a transfer: who emits it, its topics and its data.
pub(crate) fn transfer(
    token: Address,
    from: Address,
    to: Address,
    value: u64,
) -> (Address, Vec<B256>, Vec<u8>) {
    let topic = keccak256("Transfer(address,address,uint256)");
    let data = U256::from(value).to_be_bytes_vec();
    (token, vec![topic, from.into_word(), to.into_word()], data)
}

type State = BTreeMap<Address, Contract>;

/// The chain. The last block is the newest one.
#[derive(Default)]
pub(crate) struct Chain {
    blocks: Mutex<Vec<State>>,
    /// Transactions and receipts, as they are served.
    pub(crate) sent: Mutex<BTreeMap<B256, (Value, Value)>>,
    asked: Mutex<Vec<Vec<RpcCall>>>,
    /// Whether `Multicall3` is there.
    pub(crate) folds: AtomicBool,
    /// Whether it runs the calls of a batch in an order of its own while its
    /// newest block comes in: what is asked at `latest` is of that block or of
    /// the one before, in turns.
    pub(crate) is_out_of_order: AtomicBool,
    turns: AtomicUsize,
    /// The first block that the node still has the state of.
    pub(crate) pruned: AtomicUsize,
    /// Whether it is from before EIP-1898, and takes a block by its number only.
    pub(crate) takes_no_hash: AtomicBool,
    /// What a node that has lost it does not answer.
    pub(crate) silent: Mutex<Option<Lost>>,
    /// Code that it gives for an account, one after the other, before it gives
    /// what is there.
    pub(crate) codes: Mutex<BTreeMap<Address, Vec<Bytes>>>,
    /// The number and the hash that it gives its newest block, when that is to
    /// be a block that something else is proven of.
    pub(crate) claims: Mutex<Option<(u64, B256)>>,
}

pub(crate) fn hash_of(number: usize) -> B256 {
    B256::with_last_byte(u8::try_from(number + 1).unwrap())
}

impl Chain {
    pub(crate) fn new(state: impl IntoIterator<Item = (Address, Contract)>) -> Arc<Self> {
        let chain = Self::default();
        chain.folds.store(true, Ordering::Relaxed);
        chain.next(state);
        Arc::new(chain)
    }

    /// Adds a block in which these are changed.
    pub(crate) fn next(&self, changed: impl IntoIterator<Item = (Address, Contract)>) {
        let mut blocks = self.blocks.lock().unwrap();
        let mut state = blocks.last().cloned().unwrap_or_default();
        state.extend(changed);
        blocks.push(state);
    }

    /// Puts a transaction in a block that is there: who sends it, whom it
    /// calls, and who emits what, as topics and data.
    pub(crate) fn emit(
        &self,
        at: usize,
        from: Address,
        to: Address,
        logs: &[(Address, Vec<B256>, Vec<u8>)],
    ) -> B256 {
        let mut sent = self.sent.lock().unwrap();
        let hash = keccak256([sent.len().to_be_bytes(), at.to_be_bytes()].concat());
        let in_block = json!(hash_of(at));
        let before = sent.values().filter(|it| it.0["blockHash"] == in_block);
        let (index, first) = before.fold((0, 0), |(index, first), (_, receipt)| {
            (index + 1, first + receipt["logs"].as_array().unwrap().len())
        });
        let block = json!({ "blockHash": in_block, "blockNumber": format!("{at:#x}"),
            "transactionHash": hash, "transactionIndex": format!("{index:#x}") });
        let with = |more: Value| {
            let mut all = block.as_object().unwrap().clone();
            all.extend(more.as_object().unwrap().clone());
            Value::from(all)
        };
        let logs = logs.iter().enumerate().map(|(place, (by, topics, data))| {
            with(
                json!({ "address": by, "topics": topics, "data": Bytes::copy_from_slice(data),
                    "logIndex": format!("{:#x}", first + place) }),
            )
        });
        let logs: Vec<Value> = logs.collect();
        let transaction = with(
            json!({ "hash": hash, "from": from, "to": to, "value": "0x0",
            "input": "0x", "gas": "0x5208", "nonce": "0x0" }),
        );
        let receipt = with(json!({ "from": from, "to": to, "status": "0x1",
            "gasUsed": "0x5208", "logs": logs }));
        sent.insert(hash, (transaction, receipt));
        hash
    }

    /// Changes a transaction and its receipt.
    pub(crate) fn change(&self, hash: B256, with: impl FnOnce(&mut Value, &mut Value)) {
        let mut sent = self.sent.lock().unwrap();
        let (transaction, receipt) = sent.get_mut(&hash).unwrap();
        with(transaction, receipt);
    }

    pub(crate) fn round_trips(&self) -> usize {
        self.asked.lock().unwrap().len()
    }

    fn run(&self, at: usize, from: Address, to: Address, data: &[u8]) -> Option<Bytes> {
        if to == MULTICALL3 && self.folds.load(Ordering::Relaxed) {
            return Some(self.multicall(at, data).unwrap_or_default());
        }
        let blocks = self.blocks.lock().unwrap();
        let Some(contract) = blocks[at].get(&to) else {
            return Some(Bytes::new());
        };
        let function = contract.functions.get(&data[..4]).cloned();
        drop(blocks);
        function?(from)
    }

    fn multicall(&self, at: usize, data: &[u8]) -> Option<Bytes> {
        let selector: [u8; 4] = data[..4].try_into().unwrap();
        match selector {
            getEthBalanceCall::SELECTOR => Some(U256::ZERO.abi_encode().into()),
            aggregate3Call::SELECTOR => {
                let calls = aggregate3Call::abi_decode(data).unwrap().calls;
                let one = |it: Call3| {
                    let said = self.run(at, MULTICALL3, it.target, &it.callData);
                    Result3 {
                        success: said.is_some(),
                        // Not empty, so that it is taken at its word.
                        returnData: said.unwrap_or_else(|| vec![1; 4].into()),
                    }
                };
                let results: Vec<Result3> = calls.into_iter().map(one).collect();
                Some(aggregate3Call::abi_encode_returns(&results).into())
            }
            _ => None,
        }
    }

    fn block(&self, named: &Value) -> Option<usize> {
        let last = self.blocks.lock().unwrap().len() - 1;
        let hash = named.get("blockHash").unwrap_or(named).as_str()?;
        let claims = *self.claims.lock().unwrap();
        if claims.is_some_and(|it| it.1.to_string() == hash) {
            return Some(last);
        }
        match hash {
            "latest" if self.is_out_of_order.load(Ordering::Relaxed) => {
                Some(last - self.turns.fetch_add(1, Ordering::Relaxed) % 2)
            }
            "latest" => Some(last),
            "finalized" => Some(0),
            number if number.len() < 20 => {
                let number = usize::from_str_radix(&number[2..], 16).unwrap();
                (number <= last).then_some(number)
            }
            hash => (0..=last).find(|at| hash_of(*at).to_string() == hash),
        }
    }

    fn sent_in(&self, at: usize) -> Value {
        let sent = self.sent.lock().unwrap();
        let of = |it: &&(Value, Value)| it.0["blockHash"] == json!(hash_of(at));
        let mut all: Vec<Value> = sent.values().filter(of).map(|it| it.0.clone()).collect();
        all.sort_by_key(|it| number(&it["transactionIndex"]));
        all.into()
    }

    fn logs(&self, filter: &serde_json::Map<String, Value>) -> Value {
        let at = |name: &str| self.block(&filter[name]).expect("a block of this chain");
        let numbers: Vec<Value> = (at("fromBlock")..=at("toBlock"))
            .map(|it| json!(format!("{it:#x}")))
            .collect();
        let sent = self.sent.lock().unwrap();
        let logs = sent
            .values()
            .flat_map(|(_, receipt)| receipt["logs"].as_array());
        let any = |of: Option<&Value>, it: &Value| match of {
            None | Some(Value::Null) => true,
            Some(Value::Array(all)) => all.contains(it),
            Some(one) => one == it,
        };
        let is_asked = |log: &&Value| {
            let topics = filter.get("topics").and_then(Value::as_array);
            let mut topics = topics.into_iter().flatten().enumerate();
            numbers.contains(&log["blockNumber"])
                && any(filter.get("address"), &log["address"])
                && topics.all(|(at, topic)| any(Some(topic), &log["topics"][at]))
        };
        let mut logs: Vec<Value> = logs.flatten().filter(is_asked).cloned().collect();
        logs.sort_by_key(|it| (number(&it["blockNumber"]), number(&it["logIndex"])));
        logs.into()
    }

    fn answer(&self, call: &RpcCall) -> Result<Value, RpcError> {
        if self.silent.lock().unwrap().is_some_and(|it| it(call)) {
            return Err(RpcError::Silent("timeout: global".into()));
        }
        let account = |at: usize, of: &Value| {
            let of: Address = serde_json::from_value(of.clone()).unwrap();
            self.blocks.lock().unwrap()[at].get(&of).cloned()
        };
        let params = &call.params;
        let at = |it: &Value| self.block(it).expect("a block of this chain");
        let of_state = match call.method {
            "eth_getStorageAt" => params.get(2),
            "eth_call" | "eth_getCode" | "eth_getBalance" => params.get(1),
            _ => None,
        };
        let is_kept = |it: &Value| {
            let at = self.block(it);
            at.is_some_and(|at| at >= self.pruned.load(Ordering::Relaxed))
        };
        let is_by_hash = of_state.is_some_and(Value::is_object);
        if is_by_hash && self.takes_no_hash.load(Ordering::Relaxed) {
            return Err(RpcError::Refused {
                code: -32602,
                message: "invalid params: expected a block number".into(),
                data: None,
                status: None,
            });
        }
        if of_state.is_some_and(|it| !is_kept(it)) {
            return Err(RpcError::Refused {
                code: -32000,
                message: "missing trie node".into(),
                data: None,
                status: None,
            });
        }
        Ok(match call.method {
            "eth_chainId" => json!("0x1"),
            "eth_getBlockByHash" if self.block(&params[0]).is_none() => Value::Null,
            "eth_getBlockByNumber" | "eth_getBlockByHash" => {
                let at = at(&params[0]);
                let newest = self.blocks.lock().unwrap().len() - 1;
                let claims = self.claims.lock().unwrap().filter(|_| at == newest);
                let (number, hash) = claims.unwrap_or((at as u64, hash_of(at)));
                json!({ "number": format!("{number:#x}"), "hash": hash, "parentHash": parent(at),
                    "timestamp": format!("{:#x}", at * 12), "gasUsed": "0x5208",
                    "gasLimit": "0x1c9c380", "miner": Address::ZERO, "transactions": self.sent_in(at) })
            }
            "eth_getTransactionByHash" | "eth_getTransactionReceipt" => {
                let hash: B256 = serde_json::from_value(params[0].clone()).unwrap();
                let (transaction, receipt) = self.sent.lock().unwrap()[&hash].clone();
                match call.method {
                    "eth_getTransactionByHash" => transaction,
                    _ => receipt,
                }
            }
            "eth_getBlockReceipts" => {
                let at = hash_of(at(&params[0]));
                let sent = self.sent.lock().unwrap();
                let receipts = sent.values().map(|(_, receipt)| receipt.clone());
                receipts.filter(|it| it["blockHash"] == json!(at)).collect()
            }
            "eth_getLogs" => self.logs(params[0].as_object().unwrap()),
            "eth_getCode" => {
                let there = account(at(&params[1]), &params[0]).unwrap_or_default().code;
                let of: Address = serde_json::from_value(params[0].clone()).unwrap();
                let mut codes = self.codes.lock().unwrap();
                let first = codes.get_mut(&of).filter(|it| !it.is_empty());
                json!(first.map_or(there, |it| it.remove(0)))
            }
            "eth_getBalance" | "eth_getTransactionCount" => json!("0x0"),
            "eth_getStorageAt" => {
                let slot: B256 = serde_json::from_value(params[1].clone()).unwrap();
                let account = account(at(&params[2]), &params[0]).unwrap_or_default();
                json!(account.slots.get(&slot).copied().unwrap_or_default())
            }
            "eth_call" => {
                let of = &params[0];
                let address = |it: &Value| serde_json::from_value::<Address>(it.clone()).ok();
                let from = address(&of["from"]).unwrap_or_default();
                let data = of.get("input").or(of.get("data")).unwrap();
                let data: Bytes = serde_json::from_value(data.clone()).unwrap();
                let to = address(&of["to"]).unwrap();
                match self.run(at(&params[1]), from, to, &data) {
                    Some(said) => json!(said),
                    None => {
                        return Err(RpcError::Refused {
                            code: 3,
                            message: "execution reverted".into(),
                            data: Some("0x01010101".into()),
                            status: None,
                        });
                    }
                }
            }
            // Each is run on its own, and none emits.
            "eth_simulateV1" => {
                let calls = params[0]["blockStateCalls"][0]["calls"].as_array();
                let one = |_: &Value| json!({ "returnData": "0x", "gasUsed": "0x5208", "status": "0x1", "logs": [] });
                let calls: Vec<Value> = calls.unwrap().iter().map(one).collect();
                json!([{ "calls": calls }])
            }
            // What it says only spares round trips.
            "eth_createAccessList" => {
                return Err(RpcError::Refused {
                    code: -32601,
                    message: "the method does not exist".into(),
                    data: None,
                    status: None,
                });
            }
            other => panic!("{other} is not asked here"),
        })
    }
}

fn number(hex: &Value) -> u64 {
    u64::from_str_radix(&hex.as_str().unwrap()[2..], 16).unwrap()
}

fn parent(at: usize) -> B256 {
    at.checked_sub(1).map(hash_of).unwrap_or_default()
}

impl ChainRpc for Chain {
    fn name(&self) -> String {
        "https://node.example".into()
    }

    fn is_public(&self) -> bool {
        true
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.asked.lock().unwrap().push(calls.to_vec());
        let one = |call| Ok(to_raw_value(&self.answer(call)?).unwrap());
        calls.iter().map(one).collect()
    }
}

/// Knows code by its bytes: its name, its functions and how well they fit.
#[derive(Clone, Default)]
pub(crate) struct Sources(pub(crate) Vec<(Bytes, &'static str, &'static str, NameOrigin)>);

impl AbiProvider for Sources {
    fn name(&self) -> &str {
        "the sources of a test"
    }

    fn contract(
        &self,
        _: u64,
        _: Address,
        code: &Code,
    ) -> Result<Option<Described>, ProviderError> {
        let found = self.0.iter().find(|it| it.0 == *code.bytes());
        Ok(found.map(|(_, name, functions, origin)| Described {
            origin: *origin,
            name: (*name).into(),
            abi: alloy_json_abi::JsonAbi::parse(functions.split(';').map(str::trim)).unwrap(),
            compiler: String::new(),
            files: BTreeMap::new(),
            changed: Vec::new(),
            storage_layout: None,
            implementations: Vec::new(),
        }))
    }
}
