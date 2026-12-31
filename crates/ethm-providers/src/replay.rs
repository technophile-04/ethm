//! What a node, a repository and a gateway once answered, given again.

use std::{
    fs,
    io::{self, Read},
    path::Path,
    sync::{Mutex, PoisonError},
};

use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{
    Value,
    value::{RawValue, to_raw_value},
};

use crate::{
    chain_rpc::{ChainRpc, RpcCall, RpcError},
    endpoint::EndpointError,
    hosts,
    web::{Fetch, Web},
};

/// What a gzip file starts with.
const GZIP: [u8; 2] = [0x1f, 0x8b];

/// A recorded exchange. `cargo xtask record-rpc` writes it, and nobody writes
/// one by hand: that would be a node that may not exist.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Recording {
    /// The scheme and host of the node.
    pub node: String,
    /// What the node calls itself.
    pub client: String,
    /// The chain it is on.
    pub chain_id: u64,
    /// The block the questions are about.
    pub block: u64,
    /// That block's hash.
    pub block_hash: String,
    /// What the node was asked, each question once.
    pub exchanges: Vec<Exchange>,
    /// What was fetched beside the node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fetched: Vec<Fetched>,
}

impl Recording {
    /// Reads a file that [`Recording::packed`] wrote, or the same as plain
    /// JSON.
    pub fn open(file: &Path) -> Result<Self, RecordingError> {
        let failed = |problem: String| RecordingError {
            file: file.display().to_string(),
            problem,
        };
        if file.is_dir() {
            return Err(failed(
                "it is a recorded chain, and only what is proven is read from one".into(),
            ));
        }
        let mut bytes = fs::read(file).map_err(|error| failed(error.to_string()))?;
        if bytes.starts_with(&GZIP) {
            let mut json = Vec::new();
            let mut packed = MultiGzDecoder::new(&*bytes);
            packed
                .read_to_end(&mut json)
                .map_err(|error| failed(error.to_string()))?;
            bytes = json;
        }
        serde_json::from_slice(&bytes).map_err(|error| failed(error.to_string()))
    }

    /// The bytes of its file. They have no time in them, so that the same
    /// recording is the same file.
    pub fn packed(&self) -> io::Result<Vec<u8>> {
        let mut packed = GzEncoder::new(Vec::new(), Compression::best());
        serde_json::to_writer(&mut packed, self)?;
        packed.finish()
    }
}

/// One question to a node, and its answer. With neither a result nor an error
/// the answer was `null`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Exchange {
    /// The method.
    pub method: String,
    /// Its parameters.
    pub params: Value,
    /// The result as it was served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Box<RawValue>>,
    /// Why there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// One URL, and what it served.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fetched {
    /// The URL.
    pub url: String,
    /// What was sent to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// The HTTP status.
    pub status: u16,
    /// The body of the answer.
    pub answer: String,
}

/// A recording cannot be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the recording {file} cannot be read: {problem}")]
pub struct RecordingError {
    file: String,
    problem: String,
}

/// A node, and the web beside it, that answer what a [`Recording`] has.
///
/// It remembers what it was asked, which is what a budget of round trips is
/// held to.
pub struct ReplayRpc {
    recording: Recording,
    asked: Mutex<Vec<Vec<RpcCall>>>,
}

impl ReplayRpc {
    /// Answers from this recording.
    pub fn new(recording: Recording) -> Self {
        Self {
            recording,
            asked: Mutex::default(),
        }
    }

    /// Answers from a file.
    pub fn open(file: &Path) -> Result<Self, RecordingError> {
        Recording::open(file).map(Self::new)
    }

    /// The recording.
    pub fn recording(&self) -> &Recording {
        &self.recording
    }

    /// What the node was asked so far: the calls of each round trip.
    pub fn asked(&self) -> Vec<Vec<RpcCall>> {
        let asked = self.asked.lock();
        asked.unwrap_or_else(PoisonError::into_inner).clone()
    }
}

fn json(value: &impl Serialize) -> Box<RawValue> {
    to_raw_value(value).expect("it is JSON")
}

impl ChainRpc for ReplayRpc {
    fn name(&self) -> String {
        self.recording.node.clone()
    }

    /// By its name: nothing is looked up for a recording.
    fn is_public(&self) -> bool {
        hosts::url_may_be_public(&self.recording.node)
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        let asked = self.asked.lock();
        asked
            .unwrap_or_else(PoisonError::into_inner)
            .push(calls.to_vec());
        let answer = |call: &RpcCall| {
            let known = self
                .recording
                .exchanges
                .iter()
                .find(|it| it.method == call.method && it.params == call.params);
            match known.map(|it| (&it.result, &it.error)) {
                Some((_, Some(error))) => Err(error.clone()),
                Some((Some(result), None)) => Ok(result.clone()),
                Some((None, None)) => Ok(json(&())),
                // It was asked before the recording began, and is kept with it.
                None if call.method == "eth_chainId" => {
                    Ok(json(&format!("{:#x}", self.recording.chain_id)))
                }
                None => Err(RpcError::Silent(format!(
                    "the recording has no answer to {} {}",
                    call.method, call.params
                ))),
            }
        };
        calls.iter().map(answer).collect()
    }
}

impl Web for ReplayRpc {
    fn fetch(&self, fetch: &Fetch) -> Result<(u16, Vec<u8>), EndpointError> {
        let known = self
            .recording
            .fetched
            .iter()
            .find(|it| it.url == fetch.url && it.body == fetch.body);
        known
            .map(|it| (it.status, it.answer.clone().into_bytes()))
            .ok_or_else(|| EndpointError::Unreachable {
                endpoint: self.recording.node.clone(),
                problem: format!("the recording has no answer from {}", fetch.url),
            })
    }
}
