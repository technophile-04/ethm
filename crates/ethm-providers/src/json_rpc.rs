//! JSON-RPC over an [`Endpoint`]: many questions in one request, and what an
//! error of a node says.

use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use crate::{
    chain_rpc::{ChainRpc, RpcCall, RpcError},
    endpoint::{Endpoint, EndpointError, OUT_OF_TIME, is_over_in},
    failure::reverted,
    parallel::in_parallel,
};

/// Calls in one request. Public nodes take about a hundred, and a smaller
/// batch is answered sooner beside others.
const BATCH: usize = 24;

/// The most of a node's own words that is passed on. They are cut after the
/// URL was taken out of them.
const WORDS: usize = 2_000;

/// Why a call has no result.
#[derive(Clone, Debug)]
pub(crate) struct NoResult {
    /// What is said of it to a caller who knows no more than bytes.
    pub(crate) error: EndpointError,
    /// What went wrong as it was heard. Without it the node said that there
    /// is no such thing.
    pub(crate) heard: Option<RpcError>,
}

impl From<EndpointError> for NoResult {
    fn from(error: EndpointError) -> Self {
        let heard = Some(RpcError::Silent(match &error {
            EndpointError::Unreachable { problem, .. } => problem.clone(),
            EndpointError::NotFound(why) | EndpointError::TooOld(why) => why.clone(),
        }));
        Self { error, heard }
    }
}

type Found = Result<Json, NoResult>;

impl Endpoint {
    /// Calls a JSON-RPC method and gives its `result`. Nothing in it was
    /// checked. `what` is what it asks for, for the message that there is
    /// none.
    pub fn call(
        &self,
        method: &'static str,
        params: Value,
        what: &str,
    ) -> Result<Value, EndpointError> {
        let call = Call::new(method, params, what);
        let result = self
            .ask(&call, Limits::default())
            .map_err(|none| none.error)?;
        serde_json::from_str(result.get()).map_err(|error| self.failed(error))
    }

    fn ask(&self, call: &Call, limits: Limits<'_>) -> Found {
        let request = call.request(1);
        let answer = self.send_until("", Some(&request), limits.patience(), limits.last_start)?;
        let (status, body) = self.fits(answer)?;
        let answer = serde_json::from_slice(&body).map_err(|_| {
            let method = call.method;
            NoResult {
                error: self.failed(format!("{method} answered {status} with no JSON")),
                heard: Some(RpcError::Status(status)),
            }
        })?;
        self.read(status, call, &answer)
    }

    /// The `result` in a JSON-RPC answer. No result means that there is no
    /// such thing.
    fn read(&self, status: u16, call: &Call, answer: &Answer<'_>) -> Found {
        // What stands in front of a node has JSON of its own, and an error of
        // JSON-RPC has a code.
        let has_code = |error: &Value| error["code"].is_number();
        let is_answer = answer.result.is_some() || answer.error.as_ref().is_some_and(has_code);
        if !is_answer && !(200..300).contains(&status) {
            return Err(self.only_status(status));
        }
        let Some(error) = &answer.error else {
            return answer
                .result
                .map(ToOwned::to_owned)
                .ok_or_else(|| NoResult {
                    error: EndpointError::NotFound(format!(
                        "{} does not have {}",
                        self.name(),
                        call.what
                    )),
                    heard: None,
                });
        };
        let said = error["message"]
            .as_str()
            .unwrap_or("an error with no message");
        let without_key = self.without_key(said);
        let heard = RpcError::Refused {
            code: error["code"].as_i64().unwrap_or_default(),
            message: without_key.chars().take(WORDS).collect(),
            data: error["data"].as_str().map(|data| self.without_key(data)),
            status: (!(200..300).contains(&status)).then_some(status),
        };
        // What kind of error it is comes from the node's own words.
        let error = self.meant(call, status, &error["code"], said, &heard);
        Err(NoResult {
            error,
            heard: Some(match status {
                429 => RpcError::Status(status),
                _ => heard,
            }),
        })
    }

    /// What an error of a node means to a caller who knows no more than bytes.
    fn meant(
        &self,
        call: &Call,
        status: u16,
        code: &Value,
        said: &str,
        heard: &RpcError,
    ) -> EndpointError {
        let method = call.method;
        let start = |text: &str| text.chars().take(200).collect::<String>();
        let message = start(said);
        let shown = match heard {
            RpcError::Refused { message, .. } => start(message),
            other => other.to_string(),
        };
        let refused = format!("{} refused {method}: {shown}", self.name());
        // A contract chooses the words it reverts with.
        if reverted(method, heard).is_some() {
            EndpointError::NotFound(refused)
        } else if says_later(status, code, &message) {
            self.failed(format!("{method}: {shown}"))
        } else if call.is_state && says_too_old(code, &message) {
            EndpointError::TooOld(refused)
        } else {
            EndpointError::NotFound(refused)
        }
    }

    /// What was heard of a node behind the seam, as if this had asked it.
    fn heard(&self, call: &Call, said: Result<Json, RpcError>) -> Found {
        let heard = match said {
            Ok(said) if said.get() != "null" => return Ok(said),
            Ok(_) => {
                let error =
                    EndpointError::NotFound(format!("{} does not have {}", self.name(), call.what));
                return Err(NoResult { error, heard: None });
            }
            Err(heard) => heard,
        };
        let error = match &heard {
            RpcError::Refused {
                code,
                message,
                status,
                ..
            } => {
                let status = status.unwrap_or(200);
                self.meant(call, status, &json!(code), message, &heard)
            }
            other => self.failed(other),
        };
        let heard = Some(heard);
        Err(NoResult { error, heard })
    }

    /// An answer of which the HTTP status is all that is of use.
    fn only_status(&self, status: u16) -> NoResult {
        NoResult {
            error: self.failed(format!("answered {status}")),
            heard: Some(RpcError::Status(status)),
        }
    }
}

/// JSON as it was served.
type Json = Box<RawValue>;

/// One JSON-RPC call.
pub struct Call {
    method: &'static str,
    params: Value,
    /// What it asks for, for the message that there is none.
    what: String,
    /// Whether it is about state, which a node can be without for an old
    /// block that it has.
    is_state: bool,
}

impl Call {
    /// A call of `method`. `what` is what it asks for, for the message that
    /// there is none.
    pub fn new(method: &'static str, params: Value, what: impl Into<String>) -> Self {
        Self {
            method,
            params,
            what: what.into(),
            is_state: matches!(method, "eth_getProof" | "eth_getCode" | "eth_call"),
        }
    }

    /// The method it calls.
    pub fn method(&self) -> &'static str {
        self.method
    }

    fn sent(&self) -> RpcCall {
        RpcCall {
            method: self.method,
            params: self.params.clone(),
        }
    }

    fn chain_id() -> Self {
        Self::new("eth_chainId", json!([]), "a chain id")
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
    gone: OnceLock<NoResult>,
}

impl Old {
    fn new(patience: Duration) -> Self {
        Self {
            patience,
            gone: OnceLock::new(),
        }
    }

    fn gone(&self) -> Option<NoResult> {
        self.gone.get().cloned()
    }

    /// Takes note of an error that says the state is not there.
    fn seen(old: Option<&Self>, error: impl Into<NoResult>) -> NoResult {
        let error = error.into();
        if let Some(old) = old
            && matches!(error.error, EndpointError::TooOld(_))
        {
            let _ = old.gone.set(error.clone());
        }
        error
    }
}

/// What ends the asking.
#[derive(Clone, Copy, Default)]
struct Limits<'a> {
    old: Option<&'a Old>,
    /// Nothing is sent after this.
    last_start: Option<Instant>,
}

impl Limits<'_> {
    fn patience(self) -> Option<Duration> {
        self.old.map(|old| old.patience)
    }
}

/// One node, which many calls can be sent to in one request.
///
/// It is asked for its chain id along with the first calls, and one of another
/// chain answers nothing. That is for a clear message, and no reason to
/// believe the rest: nothing a node says is checked here.
pub struct Node {
    endpoint: Endpoint,
    /// Who answers in place of what is at the endpoint: a recording.
    stands_in: Option<Arc<dyn ChainRpc>>,
    /// The chain it must be on: its id, and its name for the message. A node
    /// that anyone may name can be on any.
    chain: Option<(u64, String)>,
    /// Whether it was seen to be on that chain.
    on_chain: OnceLock<()>,
    /// Whether it refused more than one call in a request.
    one_by_one: OnceLock<()>,
}

impl Node {
    /// The node at `url`, which must be on the chain with this id. Nothing is
    /// sent yet.
    pub fn new(url: &str, chain_id: u64, chain_name: &str) -> Self {
        Self {
            chain: Some((chain_id, chain_name.into())),
            ..Self::on_any_chain(Endpoint::new(url))
        }
    }

    /// The node there, whichever chain it is on.
    pub(crate) fn on_any_chain(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            stands_in: None,
            chain: None,
            on_chain: OnceLock::new(),
            one_by_one: OnceLock::new(),
        }
    }

    /// A node behind the seam that the told path has, such as what one said
    /// once. The caller knows which chain it is on.
    pub fn over(rpc: Arc<dyn ChainRpc>) -> Self {
        Self {
            stands_in: Some(rpc.clone()),
            ..Self::on_any_chain(Endpoint::new(&rpc.name()))
        }
    }

    /// Whether it still has to say which chain it is on.
    fn greets(&self) -> bool {
        self.chain.is_some() && self.on_chain.get().is_none()
    }

    /// Where it is reached.
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// The `result` of one call, as it was served.
    pub fn find(&self, call: Call) -> Result<Json, EndpointError> {
        let mut answers = self.ask(&[call], None);
        answers.pop().expect("each call has an answer")
    }

    /// The `result` of each call, in their order. With `patience`, nobody
    /// waits longer than that for a request, from when it is sent. State that
    /// did not come in time is [`TooOld`](EndpointError::TooOld).
    pub fn ask(
        &self,
        calls: &[Call],
        patience: Option<Duration>,
    ) -> Vec<Result<Json, EndpointError>> {
        let answers = calls.iter().zip(self.hear(calls, patience, None));
        answers
            .map(|(call, answer)| match answer.map_err(|none| none.error) {
                // Only state is ever too old. The rest was just late.
                Err(EndpointError::TooOld(why)) if !call.is_state => Err(self.endpoint.failed(why)),
                answer => answer,
            })
            .collect()
    }

    /// The same with what the node itself said when there is no result.
    /// Nothing is sent after `last_start`, and nothing tried once more.
    pub(crate) fn hear(
        &self,
        calls: &[Call],
        patience: Option<Duration>,
        last_start: Option<Instant>,
    ) -> Vec<Found> {
        if let Some(rpc) = &self.stands_in {
            let asked: Vec<RpcCall> = calls.iter().map(Call::sent).collect();
            let said = rpc.send_until(&asked, last_start);
            let said = calls.iter().zip(said);
            return said
                .map(|(call, said)| self.endpoint.heard(call, said))
                .collect();
        }
        let old = patience.map(Old::new);
        let limits = Limits {
            old: old.as_ref(),
            last_start,
        };
        let some: Vec<&[Call]> = calls.chunks(BATCH).collect();
        let answers = in_parallel(&some, |calls| self.together(calls, limits));
        answers.into_iter().flatten().collect()
    }

    /// Asks in one request. What only the batch was too much for is asked
    /// again by itself.
    fn together(&self, calls: &[Call], limits: Limits<'_>) -> Vec<Found> {
        if let Some(why) = self.is_over(limits) {
            return vec![Err(why); calls.len()];
        }
        let greets = self.greets();
        if self.one_by_one.get().is_some() || (calls.len() == 1 && !greets) {
            return self.each(calls, limits);
        }
        let failed = |none: NoResult| vec![Err(none); calls.len()];
        // The number of a call is its place, and the greeting comes last.
        let mut requests: Vec<Value> = (0..).zip(calls).map(|(id, it)| it.request(id)).collect();
        if greets {
            requests.push(Call::chain_id().request(calls.len()));
        }
        let (status, body) = match self.endpoint.send_until(
            "",
            Some(&Value::Array(requests)),
            limits.patience(),
            limits.last_start,
        ) {
            Ok(Some(answered)) => answered,
            // Each answer can still be short enough by itself.
            Ok(None) => return self.each(calls, limits),
            Err(error) => return failed(Old::seen(limits.old, error)),
        };
        let Ok(answers) = serde_json::from_slice::<Vec<Answer<'_>>>(&body) else {
            // One answer for all of them, or none.
            let one = serde_json::from_slice::<Answer<'_>>(&body);
            let refused = one.map(|one| self.endpoint.read(status, &calls[0], &one));
            let is_busy = status == 429 || status >= 500;
            return match refused {
                Ok(Err(
                    NoResult {
                        error: EndpointError::NotFound(_) | EndpointError::TooOld(_),
                        ..
                    }
                    | NoResult {
                        heard: Some(RpcError::Status(_)),
                        ..
                    },
                )) if !is_busy => {
                    let _ = self.one_by_one.set(());
                    self.each(calls, limits)
                }
                Ok(Err(later)) => failed(later),
                _ if is_busy => failed(self.endpoint.only_status(status)),
                _ => self.each(calls, limits),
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
        let mut found: Vec<Option<Found>> = (0..)
            .zip(calls)
            .map(|(id, call)| {
                let answer = answers.remove(&id)?;
                let read = self.endpoint.read(status, call, &answer);
                let read = read.map_err(|none| Old::seen(limits.old, none));
                match read.as_ref().map_err(|none| &none.error) {
                    Err(EndpointError::Unreachable { .. }) => None,
                    Err(EndpointError::NotFound(why)) if is_too_much(why) => None,
                    _ => Some(read),
                }
            })
            .collect();
        let again: Vec<&Call> = found
            .iter()
            .zip(calls)
            .filter_map(|(found, call)| found.is_none().then_some(call))
            .collect();
        let again = in_parallel(&again, |call| self.alone(call, limits));
        let missing = found.iter_mut().filter(|found| found.is_none());
        for (missing, answer) in missing.zip(again) {
            *missing = Some(answer);
        }
        found.into_iter().flatten().collect()
    }

    fn each(&self, calls: &[Call], limits: Limits<'_>) -> Vec<Found> {
        if self.greets()
            && let Err(other) = self.greeted(self.alone(&Call::chain_id(), limits))
        {
            return vec![Err(other); calls.len()];
        }
        in_parallel(calls, |call| self.alone(call, limits))
    }

    fn alone(&self, call: &Call, limits: Limits<'_>) -> Found {
        if let Some(why) = self.is_over(limits) {
            return Err(why);
        }
        let answer = self.endpoint.ask(call, limits);
        answer.map_err(|error| Old::seen(limits.old, error))
    }

    /// Why nothing more is sent, when that is so.
    fn is_over(&self, limits: Limits<'_>) -> Option<NoResult> {
        let gone = limits.old.and_then(Old::gone);
        let is_late = is_over_in(Duration::ZERO, limits.last_start);
        gone.or_else(|| is_late.then(|| self.endpoint.failed(OUT_OF_TIME).into()))
    }

    /// Takes a node's chain id.
    fn greeted(&self, id: Found) -> Result<(), NoResult> {
        let Some((expected, name)) = &self.chain else {
            return Ok(());
        };
        let id = text(&id?).and_then(|id| u64::from_str_radix(id.strip_prefix("0x")?, 16).ok());
        if id != Some(*expected) {
            // No word of this is the node's, and the name of the chain can be
            // in the URL too.
            return Err(EndpointError::Unreachable {
                endpoint: self.endpoint.name().into(),
                problem: format!(
                    "is chain {}, and {name} is chain {expected}",
                    id.map_or("unknown".into(), |id| id.to_string()),
                ),
            }
            .into());
        }
        let _ = self.on_chain.set(());
        Ok(())
    }
}

/// Whether an error is about the moment and not about what was asked: a rate
/// limit, a node that is overloaded, a request that took too long. The code
/// is the one EIP-1474 gives a limit. The rest is only in the words.
pub(crate) fn says_later(status: u16, code: &Value, message: &str) -> bool {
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
/// No standard gives this a code, and each client has its own words for it. One
/// that says to try again is not about what is kept, whatever it names.
pub(crate) fn says_too_old(code: &Value, message: &str) -> bool {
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
    const PASSING: [&str; 2] = ["temporarily", "try again"];
    let message = message.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| message.contains(word));
    code.as_i64() == Some(4444) || (has(&WORDS) && !has(&PASSING))
}

/// Whether an error is about how much was asked for in one request.
fn is_too_much(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    ["batch", "too large", "response size"]
        .iter()
        .any(|word| message.contains(word))
}

fn text(json: &RawValue) -> Option<&str> {
    serde_json::from_str(json.get()).ok()
}

#[cfg(test)]
mod tests {
    use std::{
        thread,
        time::{Duration, Instant},
    };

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

    fn holder(of: usize) -> String {
        format!("0x{}", format!("{of:02x}").repeat(20))
    }

    fn codes(count: usize) -> Vec<Call> {
        (1..=count)
            .map(|of| Call::new("eth_getCode", json!([holder(of)]), "that code"))
            .collect()
    }

    fn hoodi(node: &Served) -> Node {
        Node::new(&node.url, 560_048, "hoodi")
    }

    /// Whether each code came from the account it was asked of.
    fn right(answers: &[Result<Json, EndpointError>]) -> bool {
        let is_it = |(of, code): (usize, &Result<Json, EndpointError>)| {
            code.as_ref()
                .is_ok_and(|code| text(code) == Some(&holder(of)))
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

    #[test]
    fn many_questions_are_one_request_with_the_greeting_in_it() {
        let node = Served::by(|_, body| {
            let calls: Vec<Value> = serde_json::from_slice(body).unwrap();
            // A node may answer in any order.
            let answers: Vec<Value> = calls.iter().rev().map(answer).collect();
            (200, json!(answers).to_string())
        });
        let rpc = hoodi(&node);
        assert!(right(&rpc.ask(&codes(10), None)));
        assert_eq!(sizes(&node), [11]);
        // The node is known by now, and too much for one request is several.
        assert!(right(&rpc.ask(&codes(60), None)));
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
        let rpc = hoodi(&node);
        assert!(right(&rpc.ask(&codes(5), None)));
        // It is not tried again: one refused batch, the greeting and five.
        assert!(right(&rpc.ask(&codes(5), None)));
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
        let mut rpc = hoodi(&node);
        let one = answer(&codes(1)[0].request(1)).to_string().len();
        rpc.endpoint.most = one as u64;
        assert!(right(&rpc.ask(&codes(5), None)));

        rpc.endpoint.most -= 1;
        for answer in rpc.ask(&codes(5), None) {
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
            let gone = |call: &Value| call["params"][0] == json!(holder(4));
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
        let rpc = hoodi(&node);
        let mut answers = rpc.ask(&codes(6), None);
        let gone = answers.remove(3).unwrap_err();
        assert!(matches!(gone, EndpointError::NotFound(_)), "{gone}");
        answers.insert(3, Ok(serde_json::value::to_raw_value(&holder(4)).unwrap()));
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
        let rpc = Node::new(&format!("{}/hoodi", node.url), 560_048, "hoodi");
        for answer in rpc.ask(&codes(3), None) {
            let error = answer.unwrap_err().to_string();
            assert!(error.contains("is chain 1, and hoodi"), "{error}");
        }
    }

    /// A node can repeat what it was asked, in whole or in part, and its text
    /// is cut. No piece of a key is left at the cut or anywhere before it.
    #[test]
    fn a_node_that_repeats_its_url_does_not_show_the_key() {
        const KEY: &str = "k3y-0123456789abcdef";
        let node = Served::by(|path, body| {
            let call: Value = serde_json::from_slice(body).unwrap();
            let said = call["params"][0].as_str().unwrap().replace("PATH", path);
            let error = json!({ "code": -32000, "message": said });
            (200, json!({ "id": 1, "error": error }).to_string())
        });
        let host = &node.url;
        for url in [
            format!("{host}/v2/{KEY}"),
            format!("{host}/{KEY}/"),
            format!("{host}/?chain=1&apikey={KEY}"),
            format!("{host}/rpc?{KEY}"),
        ] {
            let endpoint = Endpoint::new(&url);
            for said in [
                format!("no route for {url}"),
                "no route for PATH".into(),
                format!("{KEY} is not a key"),
                // The cut goes through the key.
                format!("{} {url}", "x".repeat(199 - url.len() + 8)),
                format!("{} {KEY}", "x".repeat(190)),
                format!("{} PATH rate limit", "x".repeat(170)),
                format!("rate limit for PATH, {KEY}"),
            ] {
                let error = endpoint.call("eth_call", json!([said]), "it").unwrap_err();
                let error = error.to_string();
                assert!(!error.contains("k3y"), "{url}: {said}: {error}");
                assert!(error.contains(host.as_str()), "{error}");
            }
        }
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
            (-32000, "Archive temporarily unavailable, try again later"),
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
        let rpc = hoodi(&node);
        let start = Instant::now();
        // More than is asked for at one time, and no more is asked then.
        for answer in rpc.ask(&codes(200), Some(Duration::from_millis(100))) {
            let error = answer.unwrap_err();
            assert!(matches!(error, EndpointError::TooOld(_)), "{error:?}");
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(node.bodies().len() <= 6);
        // A header is not state, so another node is no better.
        let header = Call::new("eth_getBlockByHash", json!([]), "a block");
        let answers = rpc.ask(&[header], Some(Duration::from_millis(100)));
        assert!(matches!(answers[0], Err(EndpointError::Unreachable { .. })));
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
        let rpc = hoodi(&node);
        let start = Instant::now();
        // Seven requests, and six go at one time.
        let patience = Duration::from_millis(700);
        assert!(right(&rpc.ask(&codes(150), Some(patience))));
        assert!(start.elapsed() > patience);
    }
}
