//! Where one chain's data comes from.

use std::{path::Path, sync::Arc};

use alloy_primitives::B256;
use ethm_providers::ReplayRpc;
use serde::{Deserialize, Serialize};

use crate::{
    BackendError, BeaconLightClient, Chain, ChosenBlock, FixtureBackend, RecordedHead,
    RpcUntrusted, SourceRepo, Sourcify, SourcifyOver, State, StateBackend, Store, TrustedHead,
    VerifiedRpc,
};

/// Where a chain's data comes from. An address the user did not give is
/// the chain's default.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Endpoints {
    /// A JSON-RPC URL, or `fixture:<absolute path>` for a recording: of a whole
    /// chain in a directory, or of what one node said in a file.
    pub rpc: Option<String>,
    /// Where Change Lists come from when not from `rpc`.
    pub bal_rpc: Option<String>,
    /// A beacon node URL for the light client, or `none` to trust no head.
    pub beacon: Option<String>,
    /// The beacon block root to start the light client from.
    pub checkpoint: Option<B256>,
}

/// Why a chain could not be opened.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// An address is not one. It is not printed: the rest of it may be a key.
    #[error("an endpoint is an http:// or https:// URL")]
    Url,
    /// A recording cannot be read.
    #[error(transparent)]
    Recording(#[from] BackendError),
}

/// The parts of a chain that was opened.
pub struct Opened {
    /// Where its data comes from.
    pub backend: Arc<dyn StateBackend>,
    /// Who vouches for its heads.
    pub trust: Arc<dyn TrustedHead>,
    /// Where source comes from.
    pub sources: Arc<dyn SourceRepo>,
}

impl Endpoints {
    /// The chain, read from here. What is worth keeping is kept in
    /// `cache`. Nothing is sent yet.
    pub fn open(&self, chain: Chain, cache: &Path) -> Result<State, OpenError> {
        let Opened {
            backend,
            trust,
            sources,
        } = self.parts(chain, cache)?;
        let store = Store::new(cache);
        Ok(State::new(chain, backend, trust, sources, store))
    }

    /// The same in its parts, for a caller that puts something in front of
    /// one.
    pub fn parts(&self, chain: Chain, cache: &Path) -> Result<Opened, OpenError> {
        let rpc = self.rpc.as_deref().unwrap_or(chain.config().rpc_url);
        if let Some(recording) = rpc.strip_prefix("fixture:") {
            if Path::new(recording).is_file() {
                return self.said_once(Path::new(recording));
            }
            let recording = Arc::new(FixtureBackend::open(recording, chain)?);
            return Ok(Opened {
                backend: recording.clone(),
                trust: match self.beacon.as_deref() {
                    Some("none") => Arc::new(RpcUntrusted),
                    _ => Arc::new(RecordedHead(recording.clone())),
                },
                sources: recording,
            });
        }
        let beacon = match self.beacon.as_deref() {
            Some("none") => None,
            beacon => Some(beacon.unwrap_or(chain.config().beacon_url)),
        };
        let all = [Some(rpc), self.bal_rpc.as_deref(), beacon];
        let is_url = |url: &str| url.starts_with("http://") || url.starts_with("https://");
        if !all.into_iter().flatten().all(is_url) {
            return Err(OpenError::Url);
        }
        Ok(Opened {
            backend: Arc::new(VerifiedRpc::new(chain, rpc, self.bal_rpc.as_deref())),
            trust: match beacon {
                Some(beacon) => Arc::new(BeaconLightClient::new(
                    chain,
                    beacon,
                    self.checkpoint,
                    Store::new(cache),
                )),
                None => Arc::new(RpcUntrusted),
            },
            sources: Arc::new(Sourcify::default()),
        })
    }

    /// What a node said once, checked as it is when a node says it now.
    fn said_once(&self, recording: &Path) -> Result<Opened, OpenError> {
        let unread = |it: &dyn std::fmt::Display| BackendError::NotFound(it.to_string());
        let node = ReplayRpc::open(recording).map_err(|it| unread(&it))?;
        let node = Arc::new(node);
        let hash = node.recording().block_hash.parse::<B256>();
        let hash = hash.map_err(|it| unread(&it))?;
        Ok(Opened {
            backend: Arc::new(VerifiedRpc::over(node.clone())),
            trust: match self.beacon.as_deref() {
                Some("none") => Arc::new(RpcUntrusted),
                _ => Arc::new(ChosenBlock(hash)),
            },
            sources: Arc::new(SourcifyOver(node)),
        })
    }
}
