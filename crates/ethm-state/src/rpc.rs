//! Ethereum JSON-RPC as a backend.

use std::{
    collections::HashMap,
    io::Read,
    net::IpAddr,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes, U256, hex, keccak256};
use ethm_core::{verify, wire};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use crate::{
    backend::{AccountPart, BackendError, BlockId, Capabilities, ServedBlock, StateBackend, Want},
    network::Network,
    state::in_parallel,
};

const CONNECT: Duration = Duration::from_secs(5);
const ANSWER: Duration = Duration::from_secs(30);
/// How long to wait for a proof of old state. The public node a network has
/// by default is made to serve the newest blocks. It undoes one block after
/// another for older state, and that took up to 29 seconds for one proof 80
/// blocks back, where a node that keeps all state takes a tenth of one. Who
/// names a node has chosen it, and waits longer.
const OLD_BY_DEFAULT: Duration = Duration::from_millis(800);
const OLD_BY_CHOICE: Duration = Duration::from_secs(10);
/// How often to ask for the head while waiting for a new one. A slot is 12
/// seconds.
const POLL: Duration = Duration::from_secs(2);
/// The largest answer to read. A full mainnet block with its receipts is a
/// few megabytes.
const MAX_ANSWER: u64 = 128 << 20;
/// Calls in one request. Public nodes take about a hundred, and a smaller
/// batch is answered sooner beside others.
const BATCH: usize = 24;
/// Open connections to keep for the next request, and for how long. A new
/// one takes three round trips, and somebody who works with a contract asks
/// again within a minute.
const IDLE: usize = 8;
const IDLE_AGE: Duration = Duration::from_secs(55);

/// How long to wait before a request is sent again.
const PAUSE: Duration = Duration::from_millis(400);

/// The method that a node of its own can be named for.
const LISTS: &str = "eth_getBlockAccessList";

/// The connections of this process. Every endpoint uses them.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_connect(Some(CONNECT))
            .http_status_as_error(false)
            .max_idle_connections(IDLE * 4)
            .max_idle_connections_per_host(IDLE)
            .max_idle_age(IDLE_AGE)
            .user_agent("ethm")
            .build()
            .new_agent()
    })
}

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
    /// The largest answer to read.
    most: u64,
    /// How long to wait for one.
    longest: Duration,
}

impl Endpoint {
    /// The endpoint at `url`. Nothing is sent yet.
    pub fn new(url: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').into(),
            name: public_name(url),
            most: MAX_ANSWER,
            longest: ANSWER,
        }
    }

    /// The same endpoint, waited for at most this long. For questions that
    /// make a node work.
    #[must_use]
    pub fn within(mut self, longest: Duration) -> Self {
        self.longest = longest;
        self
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
    /// fails and an answer that says to come back are tried once more. An
    /// answer that is longer than what is read is `None`. With `patience`, the
    /// time starts when it is sent, and no answer after it is `TooOld`.
    fn send(
        &self,
        path: &str,
        body: Option<&Value>,
        patience: Option<Duration>,
    ) -> Result<Option<Served>, BackendError> {
        let until = patience.map(|patience| Instant::now() + patience);
        let left = || until.map(|until| until.saturating_duration_since(Instant::now()));
        let url = format!("{}{path}", self.url);
        // An answer cannot send a reader on to a server that anyone in
        // between can speak for.
        let tls = url.starts_with("https://");
        let once = || -> Result<Served, ureq::Error> {
            let longest = left().map_or(self.longest, |left| left.min(self.longest));
            if longest.is_zero() {
                return Err(ureq::Error::Timeout(ureq::Timeout::Global));
            }
            let response = match body {
                Some(body) => agent()
                    .post(&url)
                    .config()
                    .https_only(tls)
                    .timeout_global(Some(longest))
                    .build()
                    .header("content-type", "application/json")
                    .send(body.to_string())?,
                None => agent()
                    .get(&url)
                    .config()
                    .https_only(tls)
                    .timeout_global(Some(longest))
                    .build()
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
        let whole = |answer: Result<Served, ureq::Error>| match answer {
            Ok((_, bytes)) if bytes.len() as u64 > self.most => Ok(None),
            Err(_) if left().is_some_and(|left| left.is_zero()) => {
                Err(BackendError::TooOld(format!(
                    "{} gave no proof of it in {:.1} s",
                    self.name,
                    patience.unwrap_or_default().as_secs_f32()
                )))
            }
            answer => answer.map(Some).map_err(|error| self.failed(error)),
        };
        let first = once();
        let again = match &first {
            Ok((status, _)) => *status == 429 || *status >= 500,
            Err(_) => true,
        };
        if !again || left().is_some_and(|left| left <= PAUSE) {
            return whole(first);
        }
        thread::sleep(PAUSE);
        whole(once())
    }

    /// The same for one question, whose answer has to fit.
    fn send_one(
        &self,
        path: &str,
        body: Option<&Value>,
        patience: Option<Duration>,
    ) -> Result<Served, BackendError> {
        self.send(path, body, patience)?.ok_or_else(|| {
            self.failed(format!(
                "the answer is over {} MB, which is the most that is read",
                self.most >> 20
            ))
        })
    }

    /// `GET`s a path. `None` is an answer of 404.
    pub fn get(&self, path: &str) -> Result<Option<Vec<u8>>, BackendError> {
        match self.send_one(path, None, None)? {
            (200, body) => Ok(Some(body)),
            (404, _) => Ok(None),
            (status, _) => Err(self.failed(format!("answered {status}"))),
        }
    }

    /// Calls a JSON-RPC method and gives its `result`. Nothing in it was
    /// checked. `what` is what it asks for, for the message that there is
    /// none.
    pub fn call(
        &self,
        method: &'static str,
        params: Value,
        what: &str,
    ) -> Result<Value, BackendError> {
        let result = self.ask(&Call::new(method, params, what), None)?;
        serde_json::from_str(result.get()).map_err(|error| self.failed(error))
    }

    fn ask(&self, call: &Call, patience: Option<Duration>) -> Result<Json, BackendError> {
        let (status, body) = self.send_one("", Some(&call.request(1)), patience)?;
        let answer = serde_json::from_slice(&body).map_err(|_| {
            let method = call.method;
            self.failed(format!("{method} answered {status} with no JSON"))
        })?;
        self.read(status, call, &answer)
    }

    /// The `result` in a JSON-RPC answer. No result means that there is no
    /// such thing.
    fn read(&self, status: u16, call: &Call, answer: &Answer<'_>) -> Result<Json, BackendError> {
        let Some(error) = &answer.error else {
            return answer.result.map(ToOwned::to_owned).ok_or_else(|| {
                BackendError::NotFound(format!("{} does not have {}", self.name, call.what))
            });
        };
        let method = call.method;
        let message: String = error["message"]
            .as_str()
            .unwrap_or("an error with no message")
            .chars()
            .take(200)
            .collect();
        if method == LISTS && says_no_method(&error["code"]) {
            return Err(BackendError::NoChangeList(format!(
                "{} does not serve Change Lists (EIP-7928): it refused {method}: {}",
                self.name,
                message.replace(&self.url, &self.name)
            )));
        }
        if says_later(status, &error["code"], &message) {
            return Err(self.failed(format!("{method}: {message}")));
        }
        let refused = format!(
            "{} refused {method}: {}",
            self.name,
            message.replace(&self.url, &self.name)
        );
        Err(if call.is_state && says_too_old(&error["code"], &message) {
            BackendError::TooOld(refused)
        } else {
            BackendError::NotFound(refused)
        })
    }
}

/// The status and the body of an answer.
type Served = (u16, Vec<u8>);

/// JSON as it was served.
type Json = Box<RawValue>;

/// One JSON-RPC call.
struct Call {
    method: &'static str,
    params: Value,
    /// What it asks for, for the message that there is none.
    what: String,
    /// Whether it is about state, which a node can be without for an old
    /// block that it has.
    is_state: bool,
}

impl Call {
    fn new(method: &'static str, params: Value, what: impl Into<String>) -> Self {
        Self {
            method,
            params,
            what: what.into(),
            is_state: matches!(
                method,
                "eth_getProof"
                    | "eth_getCode"
                    | "eth_call"
                    | "eth_getStorageAt"
                    | "eth_getBalance"
                    | "eth_getTransactionCount"
            ),
        }
    }

    fn chain_id() -> Self {
        Self::new("eth_chainId", json!([]), "a chain id")
    }

    fn header(id: BlockId, full: bool) -> Self {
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
        Self::new(method, json!([id, full]), what)
    }

    fn change_list(hash: B256) -> Self {
        let what = "the block's change list";
        Self::new(LISTS, json!([hash]), what)
    }

    fn receipts(hash: B256) -> Self {
        let what = "the block's receipts";
        Self::new("eth_getBlockReceipts", json!([hash]), what)
    }

    fn of(want: &Want) -> Self {
        match want {
            Want::Header(id) => Self::header(*id, false),
            Want::ChangeList(hash) => Self::change_list(*hash),
            Want::Proof { account, slots, at } => {
                let slots: Vec<B256> = slots.iter().map(|slot| B256::from(*slot)).collect();
                let params = json!([account, slots, { "blockHash": at }]);
                Self::new("eth_getProof", params, "that state")
            }
            Want::Code { holder, at } => {
                let params = json!([holder, { "blockHash": at }]);
                Self::new("eth_getCode", params, "that code")
            }
            Want::Unproven { account, part, at } => {
                let at = json!({ "blockHash": at });
                let (method, params) = match part {
                    AccountPart::Balance => ("eth_getBalance", json!([account, at])),
                    AccountPart::Nonce => ("eth_getTransactionCount", json!([account, at])),
                    AccountPart::Code => ("eth_getCode", json!([account, at])),
                    AccountPart::Slot(slot) => {
                        let slot = B256::from(*slot);
                        ("eth_getStorageAt", json!([account, slot, at]))
                    }
                };
                Self::new(method, params, "that state")
            }
        }
    }

    fn request(&self, id: usize) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": self.method, "params": self.params })
    }
}

/// A JSON-RPC answer. The result can be megabytes, so it is passed on as it
/// is, and only the check of it reads it.
#[derive(Deserialize)]
struct Answer<'a> {
    #[serde(default)]
    id: Value,
    #[serde(borrow, default)]
    result: Option<&'a RawValue>,
    #[serde(default)]
    error: Option<Value>,
}

/// Several requests for the state of one old block.
struct Old {
    /// How long each is waited for, from when it is sent. A node that has the
    /// state can still be asked for more than it takes at one time.
    patience: Duration,
    /// Why the first of them had none. The others are then not sent.
    gone: OnceLock<BackendError>,
}

impl Old {
    fn new(patience: Duration) -> Self {
        Self {
            patience,
            gone: OnceLock::new(),
        }
    }

    fn patience(old: Option<&Self>) -> Option<Duration> {
        old.map(|old| old.patience)
    }

    fn gone(&self) -> Option<BackendError> {
        self.gone.get().cloned()
    }

    /// Takes note of an error that says the state is not there.
    fn seen(old: Option<&Self>, error: BackendError) -> BackendError {
        if let Some(old) = old
            && matches!(error, BackendError::TooOld(_))
        {
            let _ = old.gone.set(error.clone());
        }
        error
    }
}

/// One node, which several calls can be sent to in one request.
struct Node {
    network: Network,
    endpoint: Endpoint,
    /// Whether it was seen to be on the network. The check is for a clear
    /// message: data of another chain fails its checks anyway.
    on_network: OnceLock<()>,
    /// Whether it refused more than one call in a request.
    one_by_one: OnceLock<()>,
}

impl Node {
    fn new(network: Network, url: &str) -> Self {
        Self {
            network,
            endpoint: Endpoint::new(url),
            on_network: OnceLock::new(),
            one_by_one: OnceLock::new(),
        }
    }

    fn find(&self, call: Call) -> Result<Json, BackendError> {
        let mut answers = self.ask(&[call], None);
        answers.pop().expect("each call has an answer")
    }

    /// The answer to each call, in their order.
    fn ask(&self, calls: &[Call], patience: Option<Duration>) -> Vec<Result<Json, BackendError>> {
        let old = patience.map(Old::new);
        let some: Vec<&[Call]> = calls.chunks(BATCH).collect();
        let answers = in_parallel(&some, |calls| self.together(calls, old.as_ref()));
        let answers = calls.iter().zip(answers.into_iter().flatten());
        answers
            .map(|(call, answer)| match answer {
                // Only state is ever too old. The rest was just late.
                Err(BackendError::TooOld(why)) if !call.is_state => Err(self.endpoint.failed(why)),
                answer => answer,
            })
            .collect()
    }

    /// Asks in one request. What only the batch was too much for is asked
    /// again by itself.
    fn together(&self, calls: &[Call], old: Option<&Old>) -> Vec<Result<Json, BackendError>> {
        if let Some(gone) = old.and_then(Old::gone) {
            return vec![Err(gone); calls.len()];
        }
        let greets = self.on_network.get().is_none();
        if self.one_by_one.get().is_some() || (calls.len() == 1 && !greets) {
            return self.each(calls, old);
        }
        let failed = |error: BackendError| vec![Err(error); calls.len()];
        // The number of a call is its place, and the greeting comes last.
        let mut requests: Vec<Value> = (0..).zip(calls).map(|(id, it)| it.request(id)).collect();
        if greets {
            requests.push(Call::chain_id().request(calls.len()));
        }
        let (status, body) =
            match self
                .endpoint
                .send("", Some(&Value::Array(requests)), Old::patience(old))
            {
                Ok(Some(answered)) => answered,
                // Each answer can still be short enough by itself.
                Ok(None) => return self.each(calls, old),
                Err(error) => return failed(Old::seen(old, error)),
            };
        let Ok(answers) = serde_json::from_slice::<Vec<Answer<'_>>>(&body) else {
            // One answer for all of them, or none.
            let one = serde_json::from_slice::<Answer<'_>>(&body);
            let refused = one.map(|one| self.endpoint.read(status, &calls[0], &one));
            return match refused {
                Ok(Err(
                    BackendError::NotFound(_)
                    | BackendError::TooOld(_)
                    | BackendError::NoChangeList(_),
                )) => {
                    let _ = self.one_by_one.set(());
                    self.each(calls, old)
                }
                Ok(Err(later)) => failed(later),
                _ if status == 429 || status >= 500 => {
                    failed(self.endpoint.failed(format!("answered {status}")))
                }
                _ => self.each(calls, old),
            };
        };
        let mut answers: HashMap<u64, Answer<'_>> = answers
            .into_iter()
            .filter_map(|answer| Some((answer.id.as_u64()?, answer)))
            .collect();
        if greets && let Some(id) = answers.remove(&(calls.len() as u64)) {
            let id = self.endpoint.read(status, &Call::chain_id(), &id);
            if let Err(other) = self.greeted(id) {
                return failed(other);
            }
        }
        let mut found: Vec<Option<Result<Json, BackendError>>> = (0..)
            .zip(calls)
            .map(|(id, call)| {
                let answer = answers.remove(&id)?;
                let read = self.endpoint.read(status, call, &answer);
                match read.map_err(|error| Old::seen(old, error)) {
                    Err(BackendError::Unreachable { .. }) => None,
                    Err(BackendError::NotFound(why)) if is_too_much(&why) => None,
                    read => Some(read),
                }
            })
            .collect();
        let again: Vec<&Call> = found
            .iter()
            .zip(calls)
            .filter_map(|(found, call)| found.is_none().then_some(call))
            .collect();
        let again = in_parallel(&again, |call| self.alone(call, old));
        let missing = found.iter_mut().filter(|found| found.is_none());
        for (missing, answer) in missing.zip(again) {
            *missing = Some(answer);
        }
        found.into_iter().flatten().collect()
    }

    fn each(&self, calls: &[Call], old: Option<&Old>) -> Vec<Result<Json, BackendError>> {
        if self.on_network.get().is_none()
            && let Err(other) = self.greeted(self.alone(&Call::chain_id(), old))
        {
            return vec![Err(other); calls.len()];
        }
        in_parallel(calls, |call| self.alone(call, old))
    }

    fn alone(&self, call: &Call, old: Option<&Old>) -> Result<Json, BackendError> {
        if let Some(gone) = old.and_then(Old::gone) {
            return Err(gone);
        }
        let answer = self.endpoint.ask(call, Old::patience(old));
        answer.map_err(|error| Old::seen(old, error))
    }

    /// Takes a node's chain id.
    fn greeted(&self, id: Result<Json, BackendError>) -> Result<(), BackendError> {
        let id = text(&id?).and_then(|id| u64::from_str_radix(id.strip_prefix("0x")?, 16).ok());
        if id != Some(self.network.chain_id()) {
            return Err(self.endpoint.failed(format!(
                "is chain {}, and {} is chain {}",
                id.map_or("unknown".into(), |id| id.to_string()),
                self.network,
                self.network.chain_id()
            )));
        }
        let _ = self.on_network.set(());
        Ok(())
    }

    fn header_rlp(&self, block: &[u8]) -> Result<Bytes, BackendError> {
        wire::header_rlp(block).map(Bytes::from).map_err(|error| {
            self.endpoint
                .failed(format!("a header that is not one: {error}"))
        })
    }

    fn hex(&self, value: &RawValue, what: &str) -> Result<Bytes, BackendError> {
        text(value)
            .and_then(|text| hex::decode(text).ok())
            .map(Bytes::from)
            .ok_or_else(|| self.endpoint.failed(format!("{what} that is not hex")))
    }

    fn word(&self, value: &RawValue) -> Result<Bytes, BackendError> {
        text(value)
            .and_then(|text| U256::from_str_radix(text.strip_prefix("0x")?, 16).ok())
            .map(|word| word.to_be_bytes::<32>().into())
            .ok_or_else(|| self.endpoint.failed("a number that is not one"))
    }

    /// The bytes a reader wants, from the answer that has them.
    fn bytes(&self, want: &Want, answer: Json) -> Result<Bytes, BackendError> {
        match want {
            Want::Header(_) => self.header_rlp(answer.get().as_bytes()),
            Want::Code { .. }
            | Want::Unproven {
                part: AccountPart::Code,
                ..
            } => self.hex(&answer, "code"),
            Want::Unproven { .. } => self.word(&answer),
            Want::ChangeList(_) | Want::Proof { .. } => Ok(bytes(answer).into()),
        }
    }
}

/// Whether an error says that the node has no such method, or lets nobody use
/// it. The codes are those of JSON-RPC and of EIP-1474.
fn says_no_method(code: &Value) -> bool {
    matches!(code.as_i64(), Some(-32601 | -32004))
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

/// Whether an error says that the node does not keep state from so long ago.
/// No standard gives this a code, and each client has its own words for it.
fn says_too_old(code: &Value, message: &str) -> bool {
    const WORDS: [&str; 6] = [
        // Reth, and the public nodes that run it.
        "maximum proof window",
        // Geth.
        "historical state",
        "missing trie node",
        // Services that sell it.
        "archive",
        // Erigon and Nethermind.
        "pruned",
        "state is not available",
    ];
    let message = message.to_ascii_lowercase();
    code.as_i64() == Some(4444) || WORDS.iter().any(|word| message.contains(word))
}

/// Whether an error is about how much was asked for in one request.
fn is_too_much(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    ["batch", "too large", "response size"]
        .iter()
        .any(|word| message.contains(word))
}

fn bytes(json: Json) -> Vec<u8> {
    String::from(Box::<str>::from(json)).into_bytes()
}

fn text(json: &RawValue) -> Option<&str> {
    serde_json::from_str(json.get()).ok()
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
    pub fn new(network: Network, rpc_url: &str, bal_rpc_url: Option<&str>) -> Self {
        Self {
            rpc: Node::new(network, rpc_url),
            change_lists: bal_rpc_url.map(|url| Node::new(network, url)),
            patience: if rpc_url == network.config().rpc_url {
                OLD_BY_DEFAULT
            } else {
                OLD_BY_CHOICE
            },
        }
    }

    /// The answer to each call, in their order, from the node that has it.
    fn ask(&self, calls: Vec<Call>, patience: Option<Duration>) -> Vec<Result<Json, BackendError>> {
        let Some(node) = &self.change_lists else {
            return self.rpc.ask(&calls, patience);
        };
        let is_list: Vec<bool> = calls.iter().map(|call| call.method == LISTS).collect();
        let (lists, others): (Vec<Call>, Vec<Call>) =
            calls.into_iter().partition(|call| call.method == LISTS);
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
        let name = self.rpc.endpoint.name();
        let name = match &self.change_lists {
            Some(lists) => format!("{name}, change lists from {}", lists.endpoint.name()),
            None => name.into(),
        };
        Capabilities { name, live: true }
    }

    fn client(&self) -> Result<String, BackendError> {
        // The one that serves state, and not one for Change Lists alone.
        let call = Call::new("web3_clientVersion", json!([]), "a client name");
        let name = self.rpc.find(call)?;
        let name = text(&name).map(str::to_owned);
        name.ok_or_else(|| self.rpc.endpoint.failed("a client name that is not one"))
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
            Call::header(BlockId::Hash(hash), true),
            Call::receipts(hash),
            Call::change_list(hash),
        ];
        let answers = self.ask(calls, None);
        let [block, receipts, change_list] =
            <[_; 3]>::try_from(answers).expect("each call has an answer");
        let block = block?;
        let body: Body = serde_json::from_str(block.get())
            .map_err(|_| self.rpc.endpoint.failed("a block without transactions"))?;
        let header_rlp = self.rpc.header_rlp(block.get().as_bytes())?;
        let change_list = change_list.map_err(|error| match error {
            // Its header says that there is none to be had.
            BackendError::NotFound(why)
                if verify::header(&header_rlp, hash)
                    .is_ok_and(|header| header.change_list_hash().is_none()) =>
            {
                BackendError::NoChangeList(format!("{why}, and its header commits to none"))
            }
            error => error,
        })?;
        Ok(ServedBlock {
            header_rlp,
            change_list: bytes(change_list),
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
        self.rpc.hex(&result, "a call result")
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
            .map_err(|_| self.rpc.endpoint.failed("a block hash that is not one"))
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

    fn patience(&self) -> Option<Duration> {
        Some(self.patience)
    }

    fn fetch_batch(
        &self,
        wants: &[Want],
        patience: Option<Duration>,
    ) -> Vec<Result<Bytes, BackendError>> {
        let answers = self.ask(wants.iter().map(Call::of).collect(), patience);
        let answers = wants.iter().zip(answers);
        answers
            .map(|(want, answer)| self.rpc.bytes(want, answer?))
            .collect()
    }
}

#[cfg(test)]
mod tests {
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

    fn sizes(node: &Served) -> Vec<usize> {
        let size = |body: Vec<u8>| match serde_json::from_slice(&body).unwrap() {
            Value::Array(calls) => calls.len(),
            _ => 0,
        };
        node.bodies().into_iter().map(size).collect()
    }

    /// A filter in front of a node can refuse the method alone, in a batch, or
    /// the whole batch for it. Another method is only not there.
    #[test]
    fn a_node_that_refuses_change_lists_says_that_it_has_none() {
        let refused = |id: &Value| {
            let error = json!({ "code": -32601, "message": "Method is not allowed" });
            json!({ "jsonrpc": "2.0", "id": id, "error": error })
        };
        for takes_batches in [true, false] {
            let node = Served::by(move |_, body| {
                let one = |call: &Value| match call["method"].as_str().unwrap() {
                    "eth_chainId" => answer(call),
                    _ => refused(&call["id"]),
                };
                let said = match serde_json::from_slice(body).unwrap() {
                    Value::Array(calls) if takes_batches => calls.iter().map(one).collect(),
                    Value::Array(_) => refused(&Value::Null),
                    call => one(&call),
                };
                (200, said.to_string())
            });
            let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
            let wants = [Want::ChangeList(B256::ZERO), codes(1).remove(0)];
            let answers = rpc.fetch_batch(&wants, None);
            let Err(BackendError::NoChangeList(why)) = &answers[0] else {
                panic!("{:?}", answers[0]);
            };
            assert!(why.contains("Method is not allowed"), "{why}");
            assert!(matches!(answers[1], Err(BackendError::NotFound(_))));
        }
    }

    /// A block object as Anvil served it, whose header commits to no list.
    #[test]
    fn no_list_of_a_block_that_commits_to_none_is_not_a_block_that_is_gone() {
        let recorded = include_str!("../../../fixtures/dev-node/anvil-weth.json");
        let recorded: Value = serde_json::from_str(recorded).unwrap();
        let phase = &recorded["phases"][1];
        let hash: B256 = serde_json::from_value(phase["head"].clone()).unwrap();
        let block = phase["answers"]["eth_getBlockByNumber [\"latest\",false]"]["result"].clone();
        for commits in [false, true] {
            let mut block = block.clone();
            if commits {
                block["blockAccessListHash"] = json!(B256::ZERO);
            }
            let node = Served::by(move |_, body| {
                let calls: Vec<Value> = serde_json::from_slice(body).unwrap();
                let answers = calls.iter().map(|call| {
                    let result = match call["method"].as_str().unwrap() {
                        "eth_chainId" => json!("0x1"),
                        "eth_getBlockByHash" => block.clone(),
                        "eth_getBlockReceipts" => json!([]),
                        "eth_getBlockAccessList" => Value::Null,
                        other => panic!("{other}"),
                    };
                    json!({ "jsonrpc": "2.0", "id": call["id"], "result": result })
                });
                (200, answers.collect::<Value>().to_string())
            });
            let rpc = VerifiedRpc::new(Network::Mainnet, &node.url, None);
            let error = rpc.block(hash).unwrap_err();
            let none = matches!(error, BackendError::NoChangeList(_));
            assert_eq!(none, !commits, "{error}");
        }
    }

    #[test]
    fn a_word_is_a_number_of_any_length() {
        let node = Served::by(|_, body| {
            let calls: Vec<Value> = serde_json::from_slice(body).unwrap();
            let answers = calls.iter().map(|call| {
                let result = match call["method"].as_str().unwrap() {
                    "eth_chainId" => "0x88bb0",
                    "eth_getBalance" => "0x0",
                    "eth_getTransactionCount" => "0x1a5",
                    "eth_getStorageAt" => {
                        assert_eq!(call["params"][1], json!(B256::with_last_byte(2)));
                        "0x0000000000000000000000000000000000000000000000000000000000000012"
                    }
                    "eth_getCode" => "0x",
                    other => panic!("{other}"),
                };
                json!({ "jsonrpc": "2.0", "id": call["id"], "result": result })
            });
            (200, answers.collect::<Value>().to_string())
        });
        let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
        let parts = [
            AccountPart::Balance,
            AccountPart::Nonce,
            AccountPart::Slot(U256::from(2)),
            AccountPart::Code,
        ];
        let (account, at) = (Address::ZERO, B256::ZERO);
        let wants = parts.map(|part| Want::Unproven { account, part, at });
        let answers: Vec<Bytes> = rpc
            .fetch_batch(&wants, None)
            .into_iter()
            .map(|it| it.unwrap())
            .collect();
        let word = |of: u64| Bytes::from(U256::from(of).to_be_bytes::<32>());
        assert_eq!(answers, [word(0), word(0x1a5), word(18), Bytes::new()]);
    }

    #[test]
    fn many_questions_are_one_request_with_the_greeting_in_it() {
        let node = Served::by(|_, body| {
            let calls: Vec<Value> = serde_json::from_slice(body).unwrap();
            // A node may answer in any order.
            let answers: Vec<Value> = calls.iter().rev().map(answer).collect();
            (200, json!(answers).to_string())
        });
        let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
        assert!(right(&rpc.fetch_batch(&codes(10), None)));
        assert_eq!(sizes(&node), [11]);
        // The node is known by now, and too much for one request is several.
        assert!(right(&rpc.fetch_batch(&codes(60), None)));
        let mut more = sizes(&node)[1..].to_vec();
        more.sort_unstable();
        assert_eq!(more, [12, 24, 24]);
    }

    /// Some nodes take one call at a time and say so in one answer.
    #[test]
    fn a_node_that_takes_no_batch_is_asked_one_by_one() {
        let node = Served::by(|_, body| {
            let said = match serde_json::from_slice(body).unwrap() {
                Value::Array(_) => {
                    json!({ "id": null, "error": { "code": -32600, "message": "no batches" } })
                }
                call => answer(&call),
            };
            (200, said.to_string())
        });
        let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
        assert!(right(&rpc.fetch_batch(&codes(5), None)));
        // It is not tried again: one refused batch, the greeting and five.
        assert!(right(&rpc.fetch_batch(&codes(5), None)));
        assert_eq!(sizes(&node).iter().filter(|size| **size > 0).count(), 1);
        assert_eq!(node.bodies().len(), 12);
    }

    /// Answers that are too long together can each be short enough. One that
    /// is too long by itself is refused, and the node is not to blame for it.
    #[test]
    fn a_batch_whose_answers_are_too_long_together_is_asked_one_by_one() {
        let node = Served::by(|_, body| {
            let said = match serde_json::from_slice(body).unwrap() {
                Value::Array(calls) => json!(calls.iter().map(answer).collect::<Vec<_>>()),
                call => answer(&call),
            };
            (200, said.to_string())
        });
        let mut rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
        let one = answer(&Call::of(&codes(1)[0]).request(1)).to_string().len();
        rpc.rpc.endpoint.most = one as u64;
        assert!(right(&rpc.fetch_batch(&codes(5), None)));

        rpc.rpc.endpoint.most -= 1;
        for answer in rpc.fetch_batch(&codes(5), None) {
            let error = answer.unwrap_err().to_string();
            assert!(error.contains("the answer is over"), "{error}");
        }
    }

    /// One question of a batch is refused for the size of the others, one
    /// for the moment, one is left out, and one has no answer at all.
    #[test]
    fn what_a_batch_was_too_much_for_is_asked_again_by_itself() {
        let node = Served::by(|_, body| {
            let error = |call: &Value, message: &str| json!({ "id": call["id"], "error": { "code": -32000, "message": message } });
            let gone = |call: &Value| call["params"][0] == json!(Address::repeat_byte(4));
            let said = match serde_json::from_slice(body).unwrap() {
                Value::Array(calls) => json!(
                    calls
                        .iter()
                        .enumerate()
                        .filter(|(at, _)| *at != 2)
                        .map(|(at, call)| match at {
                            0 => error(call, "response too large"),
                            1 => error(call, "rate limit reached"),
                            _ if gone(call) => error(call, "header not found"),
                            _ => answer(call),
                        })
                        .collect::<Vec<_>>()
                ),
                call => answer(&call),
            };
            (200, said.to_string())
        });
        let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
        let mut answers = rpc.fetch_batch(&codes(6), None);
        let gone = answers.remove(3).unwrap_err();
        assert!(matches!(gone, BackendError::NotFound(_)), "{gone}");
        answers.insert(3, Ok(Address::repeat_byte(4).0.into()));
        assert!(right(&answers), "{answers:?}");
        assert_eq!(node.bodies().len(), 4);
    }

    #[test]
    fn a_node_of_another_chain_answers_nothing() {
        let node = Served::by(|_, body| {
            let calls: Vec<Value> = serde_json::from_slice(body).unwrap();
            let mut answers: Vec<Value> = calls.iter().map(answer).collect();
            answers.last_mut().unwrap()["result"] = json!("0x1");
            (200, json!(answers).to_string())
        });
        let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
        for answer in rpc.fetch_batch(&codes(3), None) {
            let error = answer.unwrap_err().to_string();
            assert!(error.contains("is chain 1, and hoodi"), "{error}");
        }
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
        let rpc = VerifiedRpc::new(Network::Hoodi, &rpc.url, Some(&lists.url));
        let mut wants = codes(2);
        wants.insert(1, Want::ChangeList(B256::ZERO));
        let mut answers = rpc.fetch_batch(&wants, None);
        assert_eq!(answers.remove(1).unwrap()[..], *b"[\"right\"]");
        assert!(right(&answers));
    }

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

    /// What nodes said when asked for state from long ago: public ones on
    /// mainnet and Hoodi, and clients in their sources.
    #[test]
    fn a_node_that_keeps_no_old_state_is_told_from_one_that_lacks_a_block() {
        for (code, message) in [
            (
                4444,
                "distance to target block exceeds maximum proof window",
            ),
            (4444, "pruned history unavailable"),
            (-32000, "state not available: historical state is pruned"),
            (-32000, "historical state 0xab is not available"),
            (-32000, "missing trie node 0xab (path )"),
            (-32701, "Archive requests require a personal token"),
        ] {
            assert!(says_too_old(&json!(code), message), "{message}");
        }
        for (code, message) in [
            (-32000, "header not found"),
            (-32601, "the method eth_getBlockAccessList does not exist"),
            (-32005, "daily request count exceeded"),
        ] {
            assert!(!says_too_old(&json!(code), message), "{message}");
        }
    }

    /// A public node that has to undo hundreds of blocks for a proof is
    /// silent for half a minute. The one who asks says how long is enough,
    /// and no second try goes past that.
    #[test]
    fn nobody_waits_for_an_answer_after_its_time() {
        let node = Served::by(|_, _| {
            thread::sleep(Duration::from_secs(5));
            (503, String::new())
        });
        let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
        let start = Instant::now();
        // More than is asked for at one time, and no more is asked then.
        for answer in rpc.fetch_batch(&codes(200), Some(Duration::from_millis(100))) {
            let error = answer.unwrap_err();
            assert!(matches!(error, BackendError::TooOld(_)), "{error:?}");
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(node.bodies().len() <= 6);
        // A header is not state, so another node is no better.
        let header = Want::Header(BlockId::Hash(B256::ZERO));
        let answers = rpc.fetch_batch(&[header], Some(Duration::from_millis(100)));
        assert!(matches!(answers[0], Err(BackendError::Unreachable { .. })));
    }

    /// A node that has all state is asked for a lot of it at once, and the last
    /// requests wait for the first. That is not the node's time.
    #[test]
    fn the_time_of_a_request_starts_when_it_is_sent() {
        let node = Served::by(|_, body| {
            let calls: Vec<Value> = serde_json::from_slice(body).unwrap();
            thread::sleep(Duration::from_millis(400));
            (
                200,
                json!(calls.iter().map(answer).collect::<Vec<_>>()).to_string(),
            )
        });
        let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
        let start = Instant::now();
        // Seven requests, and six go at one time.
        let patience = Duration::from_millis(700);
        assert!(right(&rpc.fetch_batch(&codes(150), Some(patience))));
        assert!(start.elapsed() > patience);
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
        let rpc = VerifiedRpc::new(Network::Hoodi, &node.url, None);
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
