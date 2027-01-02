//! The seam to a node, and the node over HTTP behind it.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{
    Value,
    value::{RawValue, to_raw_value},
};

use crate::{
    endpoint::Endpoint,
    json_rpc::{Call, Node},
};

/// How long a node may take. Somebody waits for the answer.
const ANSWER: Duration = Duration::from_secs(10);
/// How long an archive may take. Another one can be asked in its place, and one
/// of them stalls now and then for as long as somebody waits.
const ARCHIVE_ANSWER: Duration = Duration::from_secs(4);

/// One JSON-RPC call.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcCall {
    /// The method.
    pub method: &'static str,
    /// Its parameters.
    pub params: Value,
}

/// Why a call has no result, as it was heard. What it means is for
/// [`Rpc`](crate::Rpc) to say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum RpcError {
    /// The node answered with an error of JSON-RPC.
    #[error("{message} (code {code})")]
    Refused {
        /// Its code.
        code: i64,
        /// Its own words, without anything of the URL that may be a key.
        message: String,
        /// What it gives with them. For a call that reverts these are the
        /// bytes of the revert.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<String>,
        /// The HTTP status, when that says of a failure too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
    },
    /// It answered with this HTTP status and nothing else of use.
    #[error("answered {0}")]
    Status(u16),
    /// It did not answer.
    #[error("{0}")]
    Silent(String),
}

/// A node, which is the only provider that has to be there.
///
/// Every answer is told: nothing here or above it was checked.
pub trait ChainRpc: Send + Sync {
    /// The scheme and the host. Never a path or a key.
    fn name(&self) -> String;

    /// Whether it is on the public internet. Any other node can be on a chain
    /// that somebody resets, and nothing that it says of a block is kept.
    fn is_public(&self) -> bool;

    /// The result of each call in their order, as it was served. A node that
    /// has no such thing says `null`. All calls go out together, so they take
    /// one round trip.
    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>>;

    /// The same, when nobody wants an answer to what is sent after
    /// `last_start`. It is for a node that sends calls again on its own.
    fn send_until(
        &self,
        calls: &[RpcCall],
        _last_start: Option<Instant>,
    ) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.send(calls)
    }
}

/// A node over HTTP.
pub struct LiveRpc(Node);

impl LiveRpc {
    /// The node at `url`, on whatever chain it is. Nothing is sent yet.
    pub fn new(url: &str) -> Self {
        Self(Node::on_any_chain(Endpoint::new(url).within(ANSWER)))
    }

    /// The same for one of the archives of a chain.
    pub(crate) fn archive(url: &str) -> Self {
        let endpoint = Endpoint::new(url).within(ARCHIVE_ANSWER).once();
        Self(Node::on_any_chain(endpoint))
    }
}

impl ChainRpc for LiveRpc {
    fn name(&self) -> String {
        self.0.endpoint().name().into()
    }

    fn is_public(&self) -> bool {
        self.0.endpoint().is_public()
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        self.send_until(calls, None)
    }

    fn send_until(
        &self,
        calls: &[RpcCall],
        last_start: Option<Instant>,
    ) -> Vec<Result<Box<RawValue>, RpcError>> {
        let calls: Vec<Call> = calls
            .iter()
            .map(|call| Call::new(call.method, call.params.clone(), "it"))
            .collect();
        let null = || to_raw_value(&()).expect("null is JSON");
        self.0
            .hear(&calls, None, last_start)
            .into_iter()
            .map(|answer| answer.or_else(|none| none.heard.map_or_else(|| Ok(null()), Err)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use alloy_primitives::{Address, B256, Bytes};
    use serde_json::json;
    use ureq::{
        config::Config,
        http::Uri,
        unversioned::{
            resolver::{ResolvedSocketAddrs, Resolver},
            transport::{DefaultConnector, NextTimeout},
        },
    };

    use super::*;
    use crate::{
        BlockRef, Called, ContractCall, Failure, Pinned, ReplayRpc, Rpc, StateOverrides, ToldCache,
        hosts::Noted, served::Served,
    };

    const AT: Pinned = Pinned {
        number: 1,
        hash: B256::ZERO,
    };

    /// A node that answers each call with what `answer` gives for its method.
    fn node(answer: impl Fn(&str) -> Value + Send + Sync + 'static) -> Served {
        Served::by(move |_, body| {
            let one = |call: &Value| {
                let mut said = answer(call["method"].as_str().unwrap());
                said["id"] = call["id"].clone();
                said
            };
            let said = match serde_json::from_slice(body).unwrap() {
                Value::Array(calls) => calls.iter().map(one).collect(),
                call => one(&call),
            };
            (200, said.to_string())
        })
    }

    fn call(method: &'static str) -> RpcCall {
        let params = json!([]);
        RpcCall { method, params }
    }

    #[test]
    fn a_result_an_error_and_nothing_are_told_apart() {
        let node = node(|method| match method {
            "eth_chainId" => json!({ "result": "0x1" }),
            "eth_call" => json!({ "error": {
                "code": 3, "message": "execution reverted", "data": "0xabcd" } }),
            _ => json!({ "result": null }),
        });
        let calls = ["eth_chainId", "eth_call", "eth_getTransactionByHash"].map(call);
        let answers = LiveRpc::new(&node.url).send(&calls);
        let answers: Vec<_> = answers
            .iter()
            .map(|it| it.as_ref().map(|it| it.get()))
            .collect();
        let reverted = RpcError::Refused {
            code: 3,
            message: "execution reverted".into(),
            data: Some("0xabcd".into()),
            status: None,
        };
        assert_eq!(answers, [Ok("\"0x1\""), Err(&reverted), Ok("null")]);
        assert_eq!(node.bodies().len(), 1);
    }

    /// The words are `publicnode`'s for a method it does not have.
    #[test]
    fn a_method_that_is_not_there_is_asked_for_once() {
        let node = node(|method| {
            json!({ "error": { "code": -32601,
                "message": format!("the method {method} does not exist/is not available") } })
        });
        let rpc = Rpc::new(Arc::new(LiveRpc::new(&node.url)), None);
        for _ in 0..3 {
            let failed = rpc
                .simulate(&[], &StateOverrides::default(), None, AT)
                .unwrap_err();
            assert_eq!(failed.failure, Failure::Unsupported);
            assert_eq!(
                failed.to_string(),
                format!("{} does not have eth_simulateV1", node.url)
            );
        }
        assert_eq!(node.bodies().len(), 1);
    }

    #[test]
    fn a_node_that_is_asked_too_often_says_so() {
        let node = Served::by(|_, _| (429, "slow down".into()));
        let rpc = Rpc::new(Arc::new(LiveRpc::new(&node.url)), None);
        let calls = vec![ContractCall::new(Address::ZERO, vec![1]); 3];
        for failed in rpc.call_batch(&calls, AT) {
            assert_eq!(failed.unwrap_err().failure, Failure::RateLimited);
        }
    }

    /// The cut at 200 characters goes through the key, so the key has to be out
    /// before. The bytes of a revert stay as they are.
    #[test]
    fn no_part_of_a_key_is_in_what_a_node_said() {
        const KEY: &str = "k3y-0123456789abcdef";
        let node = node(|_| {
            json!({ "error": { "code": -32000, "data": format!("see /v2/{KEY}"),
                "message": format!("{} /v2/{KEY} is not here", "x".repeat(185)) } })
        });
        let live = LiveRpc::new(&format!("{}/v2/{KEY}", node.url));
        assert_eq!(live.name(), node.url);
        let said = format!("{:?}", live.send(&[call("eth_call")]));
        assert!(!said.contains("k3y"), "{said}");
        let rpc = Rpc::new(Arc::new(live), None);
        let failed = rpc.chain_id().unwrap_err();
        assert!(matches!(failed.failure, Failure::Refused(_)));
        assert!(!failed.to_string().contains("k3"), "{failed}");
    }

    /// The words of a parser repeat the text it could not read, and a node can
    /// give its own URL for an answer.
    #[test]
    fn what_is_no_answer_is_not_repeated() {
        const KEY: &str = "k3y-0123456789abcdef";
        let node = node(|_| json!({ "result": format!("/v2/{KEY}") }));
        let live = LiveRpc::new(&format!("{}/v2/{KEY}", node.url));
        let rpc = Rpc::new(Arc::new(live), None);
        let failures = [
            rpc.chain_id().unwrap_err(),
            rpc.block(BlockRef::Latest).unwrap_err(),
            rpc.code(Address::ZERO, AT).unwrap_err(),
            rpc.call(&ContractCall::new(Address::ZERO, vec![1]), AT)
                .unwrap_err(),
        ];
        for failed in failures {
            assert!(!format!("{failed:?} {failed}").contains("k3y"), "{failed}");
        }
    }

    /// A key can be hex, and then it looks like the bytes of a revert.
    #[test]
    fn a_key_in_hex_is_taken_out_of_the_data_of_an_error() {
        const KEY: &str = "0123456789abcdef0123456789abcdef";
        for (in_url, data) in [
            (KEY.to_owned(), format!("0x{KEY}")),
            (format!("0x{KEY}"), format!("0x{KEY}")),
            (format!("0x{KEY}"), format!("0xffff{KEY}ffff")),
            (KEY.to_uppercase(), format!("0x{KEY}")),
        ] {
            let node = node(
                move |_| json!({ "error": { "code": -32000, "message": "no", "data": data } }),
            );
            let live = LiveRpc::new(&format!("{}/v2/{in_url}", node.url));
            let said = format!("{:?}", live.send(&[call("eth_call")]));
            assert!(!said.contains(KEY), "{said}");
        }
    }

    /// What a contract says when it reverts is not the node's to say, whatever
    /// words it uses.
    #[test]
    fn a_contract_cannot_take_a_method_from_a_node() {
        let why = "0x08c379a0";
        for error in [
            json!({ "code": 3, "message": "execution reverted: method not found", "data": why }),
            json!({ "code": -32000, "message": "method not found", "data": why }),
            json!({ "code": -32000, "message": "execution reverted: unsupported method" }),
        ] {
            let has_data = error["data"].is_string();
            let node = node(move |_| json!({ "error": error }));
            let rpc = Rpc::new(Arc::new(LiveRpc::new(&node.url)), None);
            let expected = match has_data {
                true => Bytes::from_static(&[0x08, 0xc3, 0x79, 0xa0]),
                false => Bytes::new(),
            };
            for _ in 0..2 {
                let called = rpc.call(&ContractCall::new(Address::ZERO, vec![1]), AT);
                assert_eq!(called, Ok(Called::Reverted(expected.clone())));
                let failed = rpc
                    .simulate(&[], &StateOverrides::default(), None, AT)
                    .unwrap_err();
                assert!(matches!(failed.failure, Failure::Refused(_)), "{failed}");
            }
            assert_eq!(node.bodies().len(), 4);
        }
    }

    /// Every node has the methods that everything else needs. One that says it
    /// does not is asked again.
    #[test]
    fn a_method_that_every_node_has_is_never_given_up() {
        let node = node(|_| json!({ "error": { "code": -32601, "message": "method not found" } }));
        let rpc = Rpc::new(Arc::new(LiveRpc::new(&node.url)), None);
        for _ in 0..2 {
            assert_eq!(rpc.chain_id().unwrap_err().failure, Failure::Unsupported);
        }
        assert_eq!(node.bodies().len(), 2);
    }

    /// A gateway in front of a node has JSON of its own, which has neither a
    /// result nor an error.
    #[test]
    fn a_status_is_heard_before_a_missing_result() {
        let down = |status| Failure::Unreachable(format!("answered {status}"));
        for (status, said, expected) in [
            (429, r#"{"message":"slow down"}"#, Failure::RateLimited),
            (503, r#"{"message":"slow down"}"#, down(503)),
            (403, r#"{"message":"slow down"}"#, down(403)),
            (502, r#"{"error":"bad gateway"}"#, down(502)),
        ] {
            let node = Served::by(move |_, _| (status, said.into()));
            let rpc = Rpc::new(Arc::new(LiveRpc::new(&node.url)), None);
            assert_eq!(rpc.chain_id().unwrap_err().failure, expected);
            let calls = vec![ContractCall::new(Address::ZERO, vec![1]); 3];
            for failed in rpc.call_batch(&calls, AT) {
                assert_eq!(failed.unwrap_err().failure, expected);
            }
            let live = LiveRpc::new(&node.url);
            for answer in live.send(&[call("eth_call"), call("eth_getCode")]) {
                assert_eq!(answer.unwrap_err(), RpcError::Status(status));
            }
        }
    }

    /// Some nodes send a status of 5xx along with an error of JSON-RPC. What the
    /// error says goes first, and the status says what it is when nothing else
    /// does.
    #[test]
    fn an_error_with_a_status_of_the_server_is_about_the_moment() {
        let down = |said: &str| Failure::Unreachable(said.into());
        const LATER: &str = "Archive temporarily unavailable, try again later";
        for (code, message, expected) in [
            (-32603, "Service unavailable", down("Service unavailable")),
            (-32000, LATER, down(LATER)),
            (-32601, "method not found", Failure::Unsupported),
            (-32000, "missing trie node 0xab", Failure::TooOld),
        ] {
            let said = json!({ "id": 1, "error": { "code": code, "message": message } });
            let node = Served::by(move |_, _| (503, said.to_string()));
            let rpc = Rpc::new(Arc::new(LiveRpc::new(&node.url)), None);
            assert_eq!(rpc.chain_id().unwrap_err().failure, expected);
        }
        let node = Served::by(|_, _| {
            let said = r#"{"id":1,"error":{"code":3,"message":"no","data":"0xabcd"}}"#;
            (500, said.into())
        });
        let rpc = Rpc::new(Arc::new(LiveRpc::new(&node.url)), None);
        let called = rpc.call(&ContractCall::new(Address::ZERO, vec![1]), AT);
        assert_eq!(called, Ok(Called::Reverted(vec![0xab, 0xcd].into())));
    }

    /// The same JSON for a batch can mean that it takes one call at a time.
    #[test]
    fn a_batch_that_is_refused_by_its_status_is_asked_one_by_one() {
        let node = Served::by(|_, body| match serde_json::from_slice(body).unwrap() {
            Value::Array(_) => (400, r#"{"message":"no arrays"}"#.into()),
            _ => (200, r#"{"id":1,"result":"0x1"}"#.into()),
        });
        let live = LiveRpc::new(&node.url);
        for answer in live.send(&[call("eth_chainId"), call("eth_gasPrice")]) {
            assert_eq!(answer.unwrap().get(), "\"0x1\"");
        }
    }

    /// Calls as a user wrote them, on a node that takes no batch: nobody calls
    /// them still, and they are of one block.
    #[test]
    fn calls_by_themselves_do_not_need_a_batch() {
        let node = Served::by(|_, body| {
            let call = serde_json::from_slice::<Value>(body).unwrap();
            if call.is_array() {
                return (400, r#"{"message":"no arrays"}"#.into());
            }
            let result = match call["method"].as_str().unwrap() {
                "eth_call" => {
                    assert_eq!(call["params"][0].get("from"), None);
                    json!(B256::ZERO)
                }
                _ => {
                    let hash = B256::repeat_byte(1);
                    json!({ "number": "0x1", "hash": hash, "parentHash": hash, "timestamp": "0x1", "miner": Address::ZERO, "gasLimit": "0x1" })
                }
            };
            (200, json!({ "id": 1, "result": result }).to_string())
        });
        let rpc = Rpc::new(Arc::new(LiveRpc::new(&node.url)), None);
        let query = crate::StateQuery {
            alone: vec![ContractCall::new(Address::ZERO, vec![1]); 3],
            ..crate::StateQuery::default()
        };
        let answer = rpc.read(BlockRef::Latest, &query).unwrap();
        assert_eq!(answer.head.hash, B256::repeat_byte(1));
        let nobody = Called::Returned(B256::ZERO.into());
        assert_eq!(answer.alone, vec![Ok(nobody); 3]);
        // The head, the batch that was refused and the three calls.
        assert_eq!(node.bodies().len(), 5);
    }

    /// Leads every name to one address, as somebody's own name server can.
    struct LeadsTo(std::net::SocketAddr);

    impl Resolver for LeadsTo {
        fn resolve(
            &self,
            _: &Uri,
            _: &Config,
            _: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            let mut found = self.empty();
            found.push(self.0);
            Ok(found)
        }
    }

    impl std::fmt::Debug for LeadsTo {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("LeadsTo")
        }
    }

    /// A name says nothing about where it leads. Such a node is this machine,
    /// and its chain can be reset.
    #[test]
    fn nothing_is_kept_of_a_public_name_that_leads_to_this_machine() {
        let recording = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/rpc/hoodi-block.json.gz"
        );
        let recording = ReplayRpc::open(recording.as_ref()).unwrap();
        let recording = recording.recording().clone();
        let node = node(move |_| {
            let mut all = recording.exchanges.iter();
            let said = all.find(|it| it.method.starts_with("eth_getBlockBy"));
            let said = said.unwrap();
            json!({ "result": said.result })
        });
        let address = node.url.trim_start_matches("http://").parse().unwrap();
        let agent = ureq::Agent::with_parts(
            Config::default(),
            DefaultConnector::default(),
            Noted(LeadsTo(address)),
        );
        let mut endpoint = Endpoint::new("http://leads-here.example");
        endpoint.agent = Box::leak(Box::new(agent));
        let live = Arc::new(LiveRpc(Node::on_any_chain(endpoint)));

        let home = std::env::temp_dir().join(format!("ethm-alias-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let rpc = Rpc::new(live.clone(), Some(ToldCache::new(&home)));
        rpc.block(BlockRef::Latest).unwrap();
        assert!(!live.is_public());
        assert!(!home.exists());
    }
}
