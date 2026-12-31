//! The seam to a node, and the node over HTTP behind it.

use std::time::Duration;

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

    /// The result of each call in their order, as it was served. A node that
    /// has no such thing says `null`. All calls go out together, so they take
    /// one round trip.
    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>>;
}

/// A node over HTTP.
pub struct LiveRpc(Node);

impl LiveRpc {
    /// The node at `url`, on whatever chain it is. Nothing is sent yet.
    pub fn new(url: &str) -> Self {
        Self(Node::on_any_chain(Endpoint::new(url).within(ANSWER)))
    }
}

impl ChainRpc for LiveRpc {
    fn name(&self) -> String {
        self.0.endpoint().name().into()
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        let calls: Vec<Call> = calls
            .iter()
            .map(|call| Call::new(call.method, call.params.clone(), "it"))
            .collect();
        let null = || to_raw_value(&()).expect("null is JSON");
        self.0
            .hear(&calls, None)
            .into_iter()
            .map(|answer| answer.or_else(|none| none.heard.map_or_else(|| Ok(null()), Err)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use alloy_primitives::{Address, B256};
    use serde_json::json;

    use super::*;
    use crate::{ContractCall, Failure, Pinned, Rpc, served::Served};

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
            let failed = rpc.simulate(&[], AT).unwrap_err();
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
}
