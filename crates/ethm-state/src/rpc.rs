//! Ethereum JSON-RPC as a backend.

use std::{
    io::Read,
    net::IpAddr,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes, U256, hex, keccak256};
use ethm_core::wire;
use serde_json::{Value, json};

use crate::{
    backend::{BackendError, BlockId, Capabilities, ServedBlock, StateBackend},
    network::Network,
};

const CONNECT: Duration = Duration::from_secs(5);
const ANSWER: Duration = Duration::from_secs(30);
/// How often to ask for the head while waiting for a new one. A slot is 12
/// seconds.
const POLL: Duration = Duration::from_secs(2);
/// The largest answer to read. A full mainnet block with its receipts is a
/// few megabytes.
const MAX_ANSWER: u64 = 128 << 20;

/// A URL reduced to what is safe to print. The path, the query and the user
/// part of an RPC URL often hold a key.
pub(crate) fn public_name(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if scheme.is_empty() {
        host.into()
    } else {
        format!("{scheme}://{host}")
    }
}

/// One HTTP endpoint. What it says of itself and of its errors never has the
/// part of its URL that may be a key.
pub struct Endpoint {
    url: String,
    name: String,
    agent: ureq::Agent,
    /// The largest answer to read.
    most: u64,
}

impl Endpoint {
    /// The endpoint at `url`. Nothing is sent yet.
    pub fn new(url: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').into(),
            name: public_name(url),
            most: MAX_ANSWER,
            agent: ureq::Agent::config_builder()
                .timeout_connect(Some(CONNECT))
                .timeout_global(Some(ANSWER))
                .http_status_as_error(false)
                // An answer cannot send a reader on to a server that anyone
                // in between can speak for.
                .https_only(url.starts_with("https://"))
                .user_agent("ethm")
                .build()
                .new_agent(),
        }
    }

    /// Whether nobody between here and the server can read or change what is
    /// said: it is reached over TLS, or it is on this machine.
    pub fn is_private(&self) -> bool {
        let Ok(url) = self.url.parse::<ureq::http::Uri>() else {
            return false;
        };
        let host = url.host().unwrap_or_default();
        let address = host.trim_start_matches('[').trim_end_matches(']');
        url.scheme_str() == Some("https")
            || host == "localhost"
            || address
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    }

    /// The scheme and the host.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn failed(&self, problem: impl ToString) -> BackendError {
        BackendError::Unreachable {
            endpoint: self.name.clone(),
            // The library may repeat the URL it was given.
            problem: problem.to_string().replace(&self.url, &self.name),
        }
    }

    /// Sends one request, a `POST` when there is a body. A connection that
    /// fails and an answer that says to come back are tried once more.
    fn send(&self, path: &str, body: Option<&Value>) -> Result<(u16, Vec<u8>), BackendError> {
        let url = format!("{}{path}", self.url);
        let once = || -> Result<(u16, Vec<u8>), ureq::Error> {
            let response = match body {
                Some(body) => self
                    .agent
                    .post(&url)
                    .header("content-type", "application/json")
                    .send(body.to_string())?,
                None => self
                    .agent
                    .get(&url)
                    .header("accept", "application/json")
                    .call()?,
            };
            let status = response.status().as_u16();
            let mut bytes = Vec::new();
            response
                .into_body()
                .into_reader()
                // One more says that there was more.
                .take(self.most + 1)
                .read_to_end(&mut bytes)?;
            Ok((status, bytes))
        };
        // A part of an answer is not one. The rest would not come the second
        // time, so it is not asked for again.
        let whole = |answer: Result<(u16, Vec<u8>), ureq::Error>| match answer {
            Ok((_, bytes)) if bytes.len() as u64 > self.most => Err(self.failed(format!(
                "the answer is over {} MB, which is the most that is read",
                self.most >> 20
            ))),
            answer => answer.map_err(|error| self.failed(error)),
        };
        let first = once();
        let again = match &first {
            Ok((status, _)) => *status == 429 || *status >= 500,
            Err(_) => true,
        };
        if !again {
            return whole(first);
        }
        thread::sleep(Duration::from_millis(400));
        whole(once())
    }

    /// `GET`s a path. `None` is an answer of 404.
    pub fn get(&self, path: &str) -> Result<Option<Vec<u8>>, BackendError> {
        match self.send(path, None)? {
            (200, body) => Ok(Some(body)),
            (404, _) => Ok(None),
            (status, _) => Err(self.failed(format!("answered {status}"))),
        }
    }

    /// Calls a JSON-RPC method and gives its `result`.
    fn call(&self, method: &str, params: Value) -> Result<Value, BackendError> {
        let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let (status, body) = self.send("", Some(&request))?;
        let mut answer: Value = serde_json::from_slice(&body)
            .map_err(|_| self.failed(format!("{method} answered {status} with no JSON")))?;
        if let Some(error) = answer.get("error").filter(|error| !error.is_null()) {
            let message: String = error["message"]
                .as_str()
                .unwrap_or("an error with no message")
                .chars()
                .take(200)
                .collect();
            if says_later(status, &error["code"], &message) {
                return Err(self.failed(format!("{method}: {message}")));
            }
            return Err(BackendError::NotFound(format!(
                "{} refused {method}: {}",
                self.name,
                message.replace(&self.url, &self.name)
            )));
        }
        Ok(answer["result"].take())
    }

    /// [`call`](Self::call) where no result means there is no such thing.
    fn find(&self, method: &str, params: Value, what: &str) -> Result<Value, BackendError> {
        match self.call(method, params)? {
            Value::Null => Err(BackendError::NotFound(format!(
                "{} does not have {what}",
                self.name
            ))),
            found => Ok(found),
        }
    }
}

/// Whether an error is about the moment and not about what was asked: a rate
/// limit, a node that is overloaded, a request that took too long. The code
/// is the one EIP-1474 gives a limit. The rest is only in the words.
fn says_later(status: u16, code: &Value, message: &str) -> bool {
    const WORDS: [&str; 8] = [
        "rate limit",
        "too many requests",
        "timeout",
        "timed out",
        "deadline exceeded",
        "over capacity",
        "temporarily",
        "try again",
    ];
    let message = message.to_ascii_lowercase();
    status == 429
        || status >= 500
        || code.as_i64() == Some(-32005)
        || WORDS.iter().any(|word| message.contains(word))
}

/// A node reached over JSON-RPC. What it serves is checked by
/// [`State`](crate::State), so any node will do, and a wrong one is caught.
pub struct VerifiedRpc {
    network: Network,
    rpc: Endpoint,
    /// Where Change Lists come from when `rpc` does not keep them.
    change_lists: Option<Endpoint>,
    /// Whether the endpoints were seen to be on the network.
    on_network: OnceLock<()>,
}

impl VerifiedRpc {
    /// A node at `rpc_url`. Change Lists come from `bal_rpc_url` when it is
    /// given: many nodes with old state do not serve them, and the other way
    /// round. Nothing is sent until something is asked.
    pub fn new(network: Network, rpc_url: &str, bal_rpc_url: Option<&str>) -> Self {
        Self {
            network,
            rpc: Endpoint::new(rpc_url),
            change_lists: bal_rpc_url.map(Endpoint::new),
            on_network: OnceLock::new(),
        }
    }

    /// The endpoint, once it was seen to be on the right chain. The check is
    /// for a clear message: data of another chain fails its checks anyway.
    fn rpc(&self) -> Result<&Endpoint, BackendError> {
        if self.on_network.get().is_none() {
            for endpoint in [Some(&self.rpc), self.change_lists.as_ref()]
                .into_iter()
                .flatten()
            {
                let id = endpoint.call("eth_chainId", json!([]))?;
                let id = quantity(&id);
                if id != Some(self.network.chain_id()) {
                    return Err(endpoint.failed(format!(
                        "is chain {}, and {} is chain {}",
                        id.map_or("unknown".into(), |id| id.to_string()),
                        self.network,
                        self.network.chain_id()
                    )));
                }
            }
            let _ = self.on_network.set(());
        }
        Ok(&self.rpc)
    }

    fn block_object(&self, id: BlockId, full: bool) -> Result<Value, BackendError> {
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
        self.rpc()?.find(method, json!([id, full]), &what)
    }

    fn header_rlp(&self, block: &Value) -> Result<Bytes, BackendError> {
        wire::header_rlp(&bytes(block))
            .map(Bytes::from)
            .map_err(|error| {
                self.rpc
                    .failed(format!("a header that is not one: {error}"))
            })
    }

    fn hex(&self, value: &Value, what: &str) -> Result<Bytes, BackendError> {
        value
            .as_str()
            .and_then(|text| hex::decode(text).ok())
            .map(Bytes::from)
            .ok_or_else(|| self.rpc.failed(format!("{what} that is not hex")))
    }
}

fn bytes(value: &Value) -> Vec<u8> {
    value.to_string().into_bytes()
}

fn quantity(value: &Value) -> Option<u64> {
    u64::from_str_radix(value.as_str()?.strip_prefix("0x")?, 16).ok()
}

impl StateBackend for VerifiedRpc {
    fn capabilities(&self) -> Capabilities {
        let name = match &self.change_lists {
            Some(lists) => format!("{}, change lists from {}", self.rpc.name(), lists.name()),
            None => self.rpc.name().into(),
        };
        Capabilities { name, live: true }
    }

    fn head(&self) -> Result<B256, BackendError> {
        self.header(BlockId::Latest).map(keccak256)
    }

    fn header(&self, id: BlockId) -> Result<Bytes, BackendError> {
        self.header_rlp(&self.block_object(id, false)?)
    }

    fn block(&self, hash: B256) -> Result<ServedBlock, BackendError> {
        let rpc = self.rpc()?;
        let lists = self.change_lists.as_ref().unwrap_or(rpc);
        // Three requests that do not depend on each other. All are by hash,
        // so a reorg in between cannot mix two blocks.
        let (block, receipts, change_list) = thread::scope(|scope| {
            let receipts = scope.spawn(|| {
                rpc.find(
                    "eth_getBlockReceipts",
                    json!([hash]),
                    "the block's receipts",
                )
            });
            let change_list = scope.spawn(|| {
                lists.find(
                    "eth_getBlockAccessList",
                    json!([hash]),
                    "the block's change list",
                )
            });
            let block = self.block_object(BlockId::Hash(hash), true);
            let died = |_| Err(rpc.failed("the request stopped"));
            (
                block,
                receipts.join().unwrap_or_else(died),
                change_list.join().unwrap_or_else(died),
            )
        });
        let block = block?;
        Ok(ServedBlock {
            header_rlp: self.header_rlp(&block)?,
            change_list: bytes(&change_list?),
            transactions: bytes(&block["transactions"]),
            receipts: bytes(&receipts?),
        })
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Result<Vec<u8>, BackendError> {
        let slots: Vec<B256> = slots.iter().map(|slot| B256::from(*slot)).collect();
        self.rpc()?
            .find(
                "eth_getProof",
                json!([account, slots, { "blockHash": at }]),
                "that state",
            )
            .map(|proof| bytes(&proof))
    }

    fn code(&self, _: B256, holder: Address, at: B256) -> Result<Bytes, BackendError> {
        let code = self.rpc()?.find(
            "eth_getCode",
            json!([holder, { "blockHash": at }]),
            "that code",
        )?;
        self.hex(&code, "code")
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Result<Bytes, BackendError> {
        let call = json!({ "to": to, "data": hex::encode_prefixed(data) });
        let result =
            self.rpc()?
                .find("eth_call", json!([call, { "blockHash": at }]), "that call")?;
        self.hex(&result, "a call result")
    }

    fn block_of(&self, transaction: B256) -> Result<Option<B256>, BackendError> {
        let found = self.rpc()?.find(
            "eth_getTransactionByHash",
            json!([transaction]),
            &format!("transaction {transaction}"),
        )?;
        match &found["blockHash"] {
            Value::Null => Ok(None),
            hash => hash
                .as_str()
                .and_then(|hash| hash.parse().ok())
                .map(Some)
                .ok_or_else(|| self.rpc.failed("a block hash that is not one")),
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key in the path, the query or the user part is never printed.
    #[test]
    fn a_url_is_printed_without_what_may_be_a_key() {
        for url in [
            "https://node.example/v2/SECRET",
            "https://node.example/?key=SECRET",
            "https://user:SECRET@node.example",
            "https://node.example?apikey=SECRET#SECRET",
        ] {
            assert_eq!(public_name(url), "https://node.example", "{url}");
        }
        assert_eq!(
            public_name("http://localhost:8545"),
            "http://localhost:8545"
        );
    }

    /// What nodes say when they do not have old state, and what they say when
    /// they have no time.
    #[test]
    fn a_node_that_is_busy_did_not_say_that_it_has_nothing() {
        for (status, code, message) in [
            (429, -32000, "slow down"),
            (503, -32603, "upstream"),
            (200, -32005, "daily request count exceeded"),
            (200, -32000, "Rate limit reached"),
            (200, -32002, "request timed out"),
            (200, -32000, "context deadline exceeded"),
        ] {
            assert!(says_later(status, &json!(code), message), "{message}");
        }
        for (code, message) in [
            (-32000, "missing trie node 0xab (path )"),
            (-32000, "header not found"),
            (
                -32602,
                "distance to target block exceeds maximum proof window",
            ),
            (-32002, "No state available for block"),
            (-32601, "the method eth_getBlockAccessList does not exist"),
            (4444, "pruned history unavailable"),
        ] {
            assert!(!says_later(200, &json!(code), message), "{message}");
        }
    }

    /// An answer that is too long is said to be, and its first part is not
    /// taken for all of it.
    #[test]
    fn an_answer_that_is_too_long_is_not_cut() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.read(&mut [0; 1024]).unwrap();
                let answer =
                    "HTTP/1.1 200 OK\r\ncontent-length: 9\r\nconnection: close\r\n\r\n123456789";
                std::io::Write::write_all(&mut stream, answer.as_bytes()).unwrap();
            }
        });
        let most = |most| Endpoint {
            most,
            ..Endpoint::new(&url)
        };
        assert_eq!(most(9).get("/").unwrap().unwrap(), b"123456789");
        let error = most(8).get("/").unwrap_err().to_string();
        assert!(error.contains("the answer is over"), "{error}");
    }

    #[test]
    fn only_tls_and_this_machine_are_private() {
        for url in [
            "https://registry.example/v1",
            "http://localhost:8080",
            "http://127.0.0.1/",
            "http://[::1]:80/x",
        ] {
            assert!(Endpoint::new(url).is_private(), "{url}");
        }
        for url in [
            "http://registry.example",
            "http://localhost@registry.example",
            "http://localhost.registry.example",
            "http://127.0.0.1.registry.example",
            "http://192.168.1.2",
        ] {
            assert!(!Endpoint::new(url).is_private(), "{url}");
        }
    }

    /// Nothing listens on port 1, and the error names the host alone.
    #[test]
    fn an_unreachable_node_is_named_without_its_key() {
        let node = VerifiedRpc::new(Network::Hoodi, "http://127.0.0.1:1/v2/SECRET", None);
        let error = node.head().unwrap_err().to_string();
        assert!(error.starts_with("http://127.0.0.1:1: "), "{error}");
        assert!(!error.contains("SECRET"), "{error}");
    }
}
