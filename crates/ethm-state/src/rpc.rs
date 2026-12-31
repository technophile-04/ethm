//! A node as a backend.
//!
//! The requests themselves are made by `ethm-providers`. Here is what to ask
//! for each question of the seam, and which bytes of an answer are the ones to
//! check.

use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes, U256, hex, keccak256};
use ethm_core::wire;
use ethm_providers::{Call, ChainRpc, EndpointError, Node};
use serde::Deserialize;
use serde_json::{json, value::RawValue};

use crate::{
    backend::{
        BackendError, BlockId, Capabilities, Expected, Places, ServedBlock, ServedReceipts,
        StateBackend, Want,
    },
    chain::Chain,
};

/// How long to wait for a proof of old state. The public node a chain has
/// by default is made to serve the newest blocks. It undoes one block after
/// another for older state, and that took up to 29 seconds for one proof 80
/// blocks back, where a node that keeps all state takes a tenth of one. Who
/// names a node has chosen it, and waits longer.
const OLD_BY_DEFAULT: Duration = Duration::from_millis(800);
const OLD_BY_CHOICE: Duration = Duration::from_secs(10);
/// How often to ask for the head while waiting for a new one. A slot is 12
/// seconds.
const POLL: Duration = Duration::from_secs(2);
/// The method that a node of its own can be named for.
const LISTS: &str = "eth_getBlockAccessList";

/// JSON as it was served.
type Json = Box<RawValue>;

/// A block object, with its transactions when it is `full`.
fn block_call(id: BlockId, full: bool) -> Call {
    let (method, id, what) = match id {
        BlockId::Latest => ("eth_getBlockByNumber", json!("latest"), "a head".into()),
        BlockId::Finalized => (
            "eth_getBlockByNumber",
            json!("finalized"),
            "a finalized block".into(),
        ),
        BlockId::Number(number) => (
            "eth_getBlockByNumber",
            json!(format!("{number:#x}")),
            format!("block {number}"),
        ),
        BlockId::Hash(hash) => ("eth_getBlockByHash", json!(hash), format!("block {hash}")),
    };
    Call::new(method, json!([id, full]), what)
}

fn change_list_call(hash: B256) -> Call {
    let what = "the block's change list";
    Call::new(LISTS, json!([hash]), what)
}

fn receipts_call(hash: B256) -> Call {
    let what = "the block's receipts";
    Call::new("eth_getBlockReceipts", json!([hash]), what)
}

/// The call that answers a want.
fn call_for(want: &Want) -> Call {
    match want {
        Want::Header(id) => block_call(*id, false),
        Want::ChangeList(hash) => change_list_call(*hash),
        Want::Proof { account, slots, at } => {
            let slots: Vec<B256> = slots.iter().map(|slot| B256::from(*slot)).collect();
            let params = json!([account, slots, { "blockHash": at }]);
            Call::new("eth_getProof", params, "that state")
        }
        Want::Code { holder, at } => {
            let params = json!([holder, { "blockHash": at }]);
            Call::new("eth_getCode", params, "that code")
        }
    }
}

/// The header in a block object. A node says which hash it has, and a header
/// that has another one is not the block that the node has: when that was asked
/// for by its number, nothing else would tell.
fn header_rlp(node: &Node, block: &[u8]) -> Result<Bytes, BackendError> {
    #[derive(Deserialize)]
    struct Named {
        #[serde(default)]
        hash: Option<B256>,
    }
    let odd = |error: &dyn std::fmt::Display| {
        node.endpoint()
            .failed(format!("a header that is not one: {error}"))
    };
    let rlp = wire::header_rlp(block).map_err(|error| odd(&error))?;
    let named: Named = serde_json::from_slice(block).map_err(|error| odd(&error))?;
    let hash = keccak256(&rlp);
    match named.hash.filter(|named| *named != hash) {
        Some(named) => Err(BackendError::Contradiction {
            endpoint: node.endpoint().name().into(),
            problem: format!("the header of block {named} hashes to {hash}"),
        }),
        None => Ok(rlp.into()),
    }
}

fn hex(node: &Node, value: &RawValue, what: &str) -> Result<Bytes, EndpointError> {
    serde_json::from_str::<&str>(value.get())
        .ok()
        .and_then(|text| hex::decode(text).ok())
        .map(Bytes::from)
        .ok_or_else(|| node.endpoint().failed(format!("{what} that is not hex")))
}

/// The bytes a reader wants, from the answer that has them.
fn wanted(node: &Node, want: &Want, answer: Json) -> Result<Bytes, BackendError> {
    match want {
        Want::Header(_) => header_rlp(node, answer.get().as_bytes()),
        Want::Code { .. } => Ok(hex(node, &answer, "code")?),
        Want::ChangeList(_) | Want::Proof { .. } => Ok(bytes(answer).into()),
    }
}

fn bytes(json: Json) -> Vec<u8> {
    String::from(Box::<str>::from(json)).into_bytes()
}

/// A node reached over JSON-RPC. What it serves is checked by
/// [`State`](crate::State), so any node will do, and a wrong one is caught.
pub struct VerifiedRpc {
    rpc: Node,
    /// Where Change Lists come from when `rpc` does not keep them.
    change_lists: Option<Node>,
    /// How long to wait for a proof of old state.
    patience: Duration,
}

impl VerifiedRpc {
    /// A node at `rpc_url`. Change Lists come from `bal_rpc_url` when it is
    /// given: many nodes with old state do not serve them, and the other way
    /// round. Nothing is sent until something is asked.
    pub fn new(chain: Chain, rpc_url: &str, bal_rpc_url: Option<&str>) -> Self {
        let node = |url| Node::new(url, chain.chain_id(), chain.name());
        Self {
            rpc: node(rpc_url),
            change_lists: bal_rpc_url.map(node),
            patience: if rpc_url == chain.config().rpc_url {
                OLD_BY_DEFAULT
            } else {
                OLD_BY_CHOICE
            },
        }
    }

    /// The same behind the seam of the told path, for a recording of what a
    /// node said. All of it is checked as it is when a node says it now.
    pub fn over(rpc: Arc<dyn ChainRpc>) -> Self {
        Self {
            rpc: Node::over(rpc),
            change_lists: None,
            patience: OLD_BY_CHOICE,
        }
    }

    /// The answer to each call, in their order, from the node that has it.
    fn ask(
        &self,
        calls: Vec<Call>,
        patience: Option<Duration>,
    ) -> Vec<Result<Json, EndpointError>> {
        let Some(node) = &self.change_lists else {
            return self.rpc.ask(&calls, patience);
        };
        let is_list: Vec<bool> = calls.iter().map(|call| call.method() == LISTS).collect();
        let (lists, others): (Vec<Call>, Vec<Call>) =
            calls.into_iter().partition(|call| call.method() == LISTS);
        let (lists, others) = thread::scope(|scope| {
            let lists = scope.spawn(|| node.ask(&lists, patience));
            let others = self.rpc.ask(&others, patience);
            match lists.join() {
                Ok(lists) => (lists, others),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        });
        let (mut lists, mut others) = (lists.into_iter(), others.into_iter());
        let next = |list| if list { lists.next() } else { others.next() };
        is_list.into_iter().filter_map(next).collect()
    }

    fn one(&self, want: Want) -> Result<Bytes, BackendError> {
        let mut answers = self.fetch_batch(&[want], None);
        answers.pop().expect("each want has an answer")
    }
}

/// The transactions of a block object.
#[derive(Deserialize)]
struct Body {
    transactions: Json,
}

impl StateBackend for VerifiedRpc {
    fn capabilities(&self) -> Capabilities {
        let name = self.rpc.endpoint().name();
        let name = match &self.change_lists {
            Some(lists) => format!("{name}, change lists from {}", lists.endpoint().name()),
            None => name.into(),
        };
        Capabilities { name, live: true }
    }

    fn head(&self) -> Result<B256, BackendError> {
        self.header(BlockId::Latest).map(keccak256)
    }

    fn header(&self, id: BlockId) -> Result<Bytes, BackendError> {
        self.one(Want::Header(id))
    }

    fn block(&self, hash: B256) -> Result<ServedBlock, BackendError> {
        // All are by hash, so a reorg in between cannot mix two blocks.
        let calls = vec![
            block_call(BlockId::Hash(hash), true),
            receipts_call(hash),
            change_list_call(hash),
        ];
        let answers = self.ask(calls, None);
        let [block, receipts, change_list] =
            <[_; 3]>::try_from(answers).expect("each call has an answer");
        let block = block?;
        let body: Body = serde_json::from_str(block.get())
            .map_err(|_| self.rpc.endpoint().failed("a block without transactions"))?;
        Ok(ServedBlock {
            header_rlp: header_rlp(&self.rpc, block.get().as_bytes())?,
            change_list: bytes(change_list?),
            transactions: bytes(body.transactions),
            receipts: bytes(receipts?),
        })
    }

    fn receipts(&self, hash: B256) -> Result<ServedReceipts, BackendError> {
        let calls = vec![block_call(BlockId::Hash(hash), true), receipts_call(hash)];
        let answers = self.ask(calls, None);
        let [block, receipts] = <[_; 2]>::try_from(answers).expect("each call has an answer");
        let body: Body = serde_json::from_str(block?.get())
            .map_err(|_| self.rpc.endpoint().failed("a block without transactions"))?;
        Ok(ServedReceipts {
            transactions: bytes(body.transactions),
            receipts: bytes(receipts?),
        })
    }

    fn change_list(&self, hash: B256) -> Result<Vec<u8>, BackendError> {
        self.one(Want::ChangeList(hash)).map(Vec::from)
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Result<Vec<u8>, BackendError> {
        let slots = slots.to_vec();
        self.one(Want::Proof { account, slots, at }).map(Vec::from)
    }

    fn code(&self, _: B256, holder: Address, at: B256) -> Result<Bytes, BackendError> {
        self.one(Want::Code { holder, at })
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Result<Bytes, BackendError> {
        let call = json!({ "to": to, "data": hex::encode_prefixed(data) });
        let params = json!([call, { "blockHash": at }]);
        let result = self.rpc.find(Call::new("eth_call", params, "that call"))?;
        Ok(hex(&self.rpc, &result, "a call result")?)
    }

    fn block_of(&self, transaction: B256) -> Result<Option<B256>, BackendError> {
        let method = "eth_getTransactionByHash";
        let what = format!("transaction {transaction}");
        let found = self
            .rpc
            .find(Call::new(method, json!([transaction]), what))?;
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Place {
            #[serde(default)]
            block_hash: Option<B256>,
        }
        serde_json::from_str::<Place>(found.get())
            .map(|place| place.block_hash)
            .map_err(|_| {
                let node = self.rpc.endpoint();
                node.failed("a block hash that is not one").into()
            })
    }

    fn subscribe(&self, after: B256, wait: Duration) -> Result<B256, BackendError> {
        let until = Instant::now() + wait;
        loop {
            let head = self.head()?;
            let left = until.saturating_duration_since(Instant::now());
            if head != after || left.is_zero() {
                return Ok(head);
            }
            thread::sleep(left.min(POLL));
        }
    }

    fn access_hint(&self, runs: &[Expected], at: B256) -> Vec<Option<Places>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Listed {
            access_list: Vec<Entry>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Entry {
            address: Address,
            storage_keys: Vec<U256>,
        }
        let call = |run: &Expected| {
            let mut of = json!({ "from": run.from, "to": run.to, "data": run.data });
            if !run.value.is_zero() {
                of["value"] = json!(run.value);
            }
            let params = json!([of, { "blockHash": at }]);
            Call::new("eth_createAccessList", params, "that access list")
        };
        let read = |said: Json| {
            let listed: Listed = serde_json::from_str(said.get()).ok()?;
            let mut places = Places::new();
            for Entry {
                address,
                storage_keys,
            } in listed.access_list
            {
                places.entry(address).or_default().extend(storage_keys);
            }
            Some(places)
        };
        let calls: Vec<Call> = runs.iter().map(call).collect();
        let said = self.rpc.ask(&calls, None).into_iter();
        said.map(|said| said.ok().and_then(read)).collect()
    }

    fn patience(&self) -> Option<Duration> {
        Some(self.patience)
    }

    fn fetch_batch(
        &self,
        wants: &[Want],
        patience: Option<Duration>,
    ) -> Vec<Result<Bytes, BackendError>> {
        let answers = self.ask(wants.iter().map(call_for).collect(), patience);
        let answers = wants.iter().zip(answers);
        answers
            .map(|(want, answer)| wanted(&self.rpc, want, answer?))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::served::Served;

    /// A node that answers `eth_getCode` with the holder's address.
    fn answer(call: &Value) -> Value {
        let result = match call["method"].as_str().unwrap() {
            "eth_chainId" => json!("0x88bb0"),
            "eth_getCode" => call["params"][0].clone(),
            other => panic!("{other}"),
        };
        json!({ "jsonrpc": "2.0", "id": call["id"], "result": result })
    }

    fn codes(count: u8) -> Vec<Want> {
        let holder = Address::repeat_byte;
        let at = B256::ZERO;
        (1..=count)
            .map(|of| Want::Code {
                holder: holder(of),
                at,
            })
            .collect()
    }

    /// Whether each code came from the account it was asked of.
    fn right(answers: &[Result<Bytes, BackendError>]) -> bool {
        let is_it = |(of, code): (u8, &Result<Bytes, BackendError>)| {
            code.as_ref().is_ok_and(|code| code[..] == [of; 20])
        };
        (1..).zip(answers).all(is_it)
    }

    /// Change Lists can come from another node, in the same batch.
    #[test]
    fn each_question_goes_to_the_node_that_has_the_answer() {
        let node = |list: &'static str| {
            Served::by(move |_, body| {
                let calls: Vec<Value> = serde_json::from_slice(body).unwrap();
                let one = |call: &Value| match call["method"].as_str() {
                    Some(LISTS) => json!({ "id": call["id"], "result": [list] }),
                    _ => answer(call),
                };
                let answers: Vec<Value> = calls.iter().map(one).collect();
                (200, json!(answers).to_string())
            })
        };
        let (rpc, lists) = (node("wrong"), node("right"));
        let rpc = VerifiedRpc::new(Chain::Hoodi, &rpc.url, Some(&lists.url));
        let mut wants = codes(2);
        wants.insert(1, Want::ChangeList(B256::ZERO));
        let mut answers = rpc.fetch_batch(&wants, None);
        assert_eq!(answers.remove(1).unwrap()[..], *b"[\"right\"]");
        assert!(right(&answers));
    }

    /// Nothing listens on port 1, and the error names the host alone.
    #[test]
    fn an_unreachable_node_is_named_without_its_key() {
        let node = VerifiedRpc::new(Chain::Hoodi, "http://127.0.0.1:1/v2/SECRET", None);
        let error = node.head().unwrap_err().to_string();
        assert!(error.starts_with("http://127.0.0.1:1: "), "{error}");
        assert!(!error.contains("SECRET"), "{error}");
    }

    /// A node can be without the Change List of an old block, and nobody who
    /// keeps old state is better at that.
    #[test]
    fn only_state_is_too_old() {
        let node = Served::by(|_, body| {
            let refused = |call: &Value| match call["method"].as_str().unwrap() {
                "eth_chainId" => answer(call),
                _ => json!({ "id": call["id"], "error": {
                    "code": 4444, "message": "pruned history unavailable" } }),
            };
            let calls: Vec<Value> = serde_json::from_slice(body).unwrap();
            (
                200,
                json!(calls.iter().map(refused).collect::<Vec<_>>()).to_string(),
            )
        });
        let rpc = VerifiedRpc::new(Chain::Hoodi, &node.url, None);
        let (account, at) = (Address::ZERO, B256::ZERO);
        let slots = Vec::new();
        let wants = [
            Want::Proof { account, slots, at },
            Want::Code {
                holder: account,
                at,
            },
            Want::ChangeList(at),
            Want::Header(BlockId::Hash(at)),
        ];
        let is_old = |answer: &Result<Bytes, _>| matches!(answer, Err(BackendError::TooOld(_)));
        let answers = rpc.fetch_batch(&wants, None);
        assert_eq!(
            answers.iter().map(is_old).collect::<Vec<_>>(),
            [true, true, false, false]
        );
        assert!(matches!(answers[2], Err(BackendError::NotFound(_))));
    }
}
