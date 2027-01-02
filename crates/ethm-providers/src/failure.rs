//! What it means that a node did not answer, and what to do about it.

use std::fmt;

use alloy_primitives::{Bytes, hex};

use crate::{
    chain_rpc::RpcError,
    json_rpc::{says_later, says_too_old},
};

/// The most of a node's own words that is shown.
const SHOWN: usize = 200;

/// Why a node gave no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// It does not have the method.
    Unsupported,
    /// It keeps no state or logs from so long ago.
    TooOld,
    /// It was asked for the logs of too many blocks at once.
    RangeTooWide,
    /// It was asked too often.
    RateLimited,
    /// It was not reached, or gave nothing that is an answer.
    Unreachable(String),
    /// It refused in these words.
    Refused(String),
}

/// A question that a node did not answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcFailure {
    /// The node's scheme and host.
    pub node: String,
    /// The method that was refused.
    pub method: &'static str,
    /// Why.
    pub failure: Failure,
}

impl RpcFailure {
    /// What the one who asked can do.
    pub fn hint(&self) -> &'static str {
        match &self.failure {
            Failure::Unsupported => "name a node that has this method with --rpc <url>",
            Failure::TooOld => {
                "ask about a newer block, or name a node that keeps all state with --rpc <url>"
            }
            Failure::RangeTooWide => {
                "name a contract, ask for fewer blocks, or name a node that searches more with --rpc <url>"
            }
            Failure::RateLimited => "wait a moment, or name a node of your own with --rpc <url>",
            Failure::Unreachable(_) => "try again, or name another node with --rpc <url>",
            Failure::Refused(_) => "check the question, or name another node with --rpc <url>",
        }
    }
}

impl fmt::Display for RpcFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { node, method, .. } = self;
        match &self.failure {
            Failure::Unsupported => write!(f, "{node} does not have {method}"),
            Failure::TooOld => write!(f, "{node} keeps nothing this old for {method}"),
            Failure::RangeTooWide => write!(f, "{node} refuses {method} over so many blocks"),
            Failure::RateLimited => write!(f, "{node} was asked too often, at {method}"),
            Failure::Unreachable(problem) => {
                write!(f, "{node} gave no answer to {method}: {problem}")
            }
            Failure::Refused(said) => write!(f, "{node} refused {method}: {said}"),
        }
    }
}

impl std::error::Error for RpcFailure {}

impl Failure {
    /// What an error means. The standards give few of them a code, so most of
    /// it is in the words, and each client has its own.
    pub(crate) fn of(method: &str, error: &RpcError) -> Self {
        let (code, said, status) = match error {
            RpcError::Status(429) | RpcError::Refused { code: 429, .. } => {
                return Self::RateLimited;
            }
            RpcError::Status(_) | RpcError::Silent(_) => {
                return Self::Unreachable(shown(&error.to_string()));
            }
            RpcError::Refused {
                code,
                message,
                status,
                ..
            } => (*code, message, status.unwrap_or(200)),
        };
        // From here on the words count, and a contract chooses its own.
        if reverted(method, error).is_some() {
            return Self::Refused(shown(said));
        }
        let words = said.to_ascii_lowercase();
        let has = |any: &[&str]| any.iter().any(|one| words.contains(one));
        let json = code.into();
        if code == -32601 || has(&UNSUPPORTED) {
            Self::Unsupported
        } else if has(&TOO_OFTEN) {
            Self::RateLimited
        } else if method == "eth_getLogs" && has(&TOO_WIDE) {
            Self::RangeTooWide
        } else if says_too_old(&json, said) {
            Self::TooOld
        } else if code == -32005 {
            // The code of EIP-1474 for a limit.
            Self::RateLimited
        } else if says_later(status, &json, said) {
            Self::Unreachable(shown(said))
        } else {
            Self::Refused(shown(said))
        }
    }
}

/// The methods that run a contract, so that it has a say in their errors.
const RUNS: [&str; 3] = ["eth_call", "eth_createAccessList", "eth_simulateV1"];

/// What a call reverted with, when the error is that it did. Geth and those
/// like it have a code for it, others give the bytes, and the rest say it.
pub(crate) fn reverted(method: &str, error: &RpcError) -> Option<Bytes> {
    const WORDS: [&str; 3] = ["revert", "vm execution error", "invalid opcode"];
    const NO_METHOD: i64 = -32601;
    let RpcError::Refused {
        code,
        message,
        data,
        ..
    } = error
    else {
        return None;
    };
    if !RUNS.contains(&method) {
        return None;
    }
    // Nethermind puts `Reverted ` in front of the bytes.
    let data = data.as_deref().unwrap_or_default();
    let bytes = data.rsplit(' ').next().unwrap_or_default();
    let bytes = hex::decode(bytes).unwrap_or_default();
    let message = message.to_ascii_lowercase();
    let says_so = *code != NO_METHOD && WORDS.iter().any(|word| message.contains(word));
    (*code == 3 || !bytes.is_empty() || says_so).then(|| bytes.into())
}

/// Where JSON stops being what was asked for. The parser's own words repeat
/// the text it could not read, and that can be anything: a node's own URL with
/// its key too.
pub(crate) fn unreadable(error: &serde_json::Error) -> String {
    format!(
        "not an answer to it, at line {}, column {}",
        error.line(),
        error.column()
    )
}

/// What `publicnode` says to several blocks with no contract named.
const NAME_A_CONTRACT: &str = "specify an address";

/// Whether a node gives the logs of more than one block only for a contract
/// that is named.
pub(crate) fn wants_a_contract(error: &RpcError) -> bool {
    let RpcError::Refused { message, .. } = error else {
        return false;
    };
    message.to_ascii_lowercase().contains(NAME_A_CONTRACT)
}

/// How many blocks a node says that it takes at once, when it says so with its
/// refusal.
pub(crate) fn most_blocks(error: &RpcError) -> Option<u64> {
    const BEFORE: [&str; 5] = [
        "limit of ",
        "block range ",
        "ranges over ",
        "limited to ",
        "up to a ",
    ];
    let RpcError::Refused { message, .. } = error else {
        return None;
    };
    let message = message.to_ascii_lowercase();
    let named = |before: &str| {
        let rest = message.split_once(before)?.1;
        let end = rest.find(|it: char| !it.is_ascii_digit() && it != ',');
        let digits = rest[..end.unwrap_or(rest.len())].replace(',', "");
        digits.parse().ok()
    };
    BEFORE.into_iter().find_map(named)
}

const UNSUPPORTED: [&str; 4] = [
    "method not found",
    "does not exist/is not available",
    "method not supported",
    "unsupported method",
];

/// Some count calls and some what a call costs them, in units of their own.
const TOO_OFTEN: [&str; 9] = [
    "rate limit",
    "too many request",
    "request count exceeded",
    "over capacity",
    "compute units",
    "throughput",
    "per second",
    "/second",
    "usage limit",
];

/// Of logs alone.
const TOO_WIDE: [&str; 12] = [
    NAME_A_CONTRACT,
    "block range",
    "range is too",
    "ranges over",
    "exceeds limit",
    "too many blocks",
    "more than",
    "too large",
    "response size",
    "limited to",
    "timeout",
    "timed out",
];

/// The start of it, on one line. The URL was taken out before, since half a
/// key is no longer found.
fn shown(said: &str) -> String {
    let start = said.chars().take(SHOWN);
    start
        .map(|it| if it.is_control() { ' ' } else { it })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(method: &str, code: i64, message: &str) -> Failure {
        let (message, data) = (message.into(), None);
        Failure::of(
            method,
            &RpcError::Refused {
                code,
                message,
                data,
                status: None,
            },
        )
    }

    /// The words of public nodes on 2 January 2027, and of clients in their
    /// sources.
    #[test]
    fn each_refusal_is_told_from_the_others() {
        use Failure::{RangeTooWide, RateLimited, TooOld, Unsupported};
        for (method, code, message, expected) in [
            (
                "debug_traceCall",
                -32601,
                "the method debug_traceCall does not exist/is not available",
                Unsupported,
            ),
            (
                "eth_getLogs",
                -32701,
                "Please specify an address in your request or, to remove restrictions, order a dedicated full node here: https://crypto.allnodes.com/eth/host",
                RangeTooWide,
            ),
            (
                "eth_getLogs",
                -32005,
                "query returned more than 10000 results",
                RangeTooWide,
            ),
            (
                "eth_getLogs",
                -32602,
                "query exceeds max block range 100000",
                RangeTooWide,
            ),
            (
                "eth_getLogs",
                -32602,
                "range 50400 exceeds limit of 10000",
                RangeTooWide,
            ),
            (
                "eth_getLogs",
                35,
                "ranges over 100 blocks are not supported",
                RangeTooWide,
            ),
            (
                "eth_getLogs",
                -32602,
                "Archive requests require a personal token. Get one at: https://crypto.allnodes.com/publicnode",
                TooOld,
            ),
            (
                "eth_getBalance",
                -32000,
                "missing trie node 0xab (path )",
                TooOld,
            ),
            (
                "eth_call",
                -32005,
                "daily request count exceeded",
                RateLimited,
            ),
            ("eth_getLogs", -32000, "Too Many Requests", RateLimited),
            (
                "eth_getTransactionCount",
                429,
                "Your app has exceeded its compute units per second capacity. If you have retries enabled, you can safely ignore this message.",
                RateLimited,
            ),
            (
                "eth_getLogs",
                15,
                "You reached Public endpoint rate limit, please upgrade to paid plan",
                RateLimited,
            ),
            (
                "eth_getLogs",
                -32005,
                "Rate limit exceeded. To obtain higher limits, please request a personal token or a dedicated node: https://crypto.allnodes.com/publicnode",
                RateLimited,
            ),
            (
                "eth_getBalance",
                -32016,
                "request limit reached: 25/second",
                RateLimited,
            ),
        ] {
            assert_eq!(of(method, code, message), expected, "{message}");
        }
        let most = |message: &str| {
            most_blocks(&RpcError::Refused {
                code: -32602,
                message: message.into(),
                data: None,
                status: None,
            })
        };
        assert_eq!(most("range 50399 exceeds limit of 10000"), Some(10_000));
        assert_eq!(most("query exceeds max block range 100000"), Some(100_000));
        assert_eq!(most("requests with up to a 2,000 block range"), Some(2_000));
        assert_eq!(most("query returned more than 10000 results"), None);
        assert_eq!(most("the block range is too wide"), None);
        let missing = "block not found: hash 0x11";
        assert_eq!(
            of("eth_call", -32001, missing),
            Failure::Refused(missing.into())
        );
        assert_eq!(Failure::of("eth_call", &RpcError::Status(429)), RateLimited);
        assert_eq!(
            Failure::of("eth_call", &RpcError::Status(502)),
            Failure::Unreachable("answered 502".into())
        );
    }
}
