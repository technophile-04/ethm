//! Where one network's data comes from.

use std::{path::Path, sync::Arc};

use alloy_primitives::B256;
use serde::{Deserialize, Serialize};

use crate::{
    BackendError, BeaconLightClient, FixtureBackend, Network, RecordedHead, RpcUntrusted,
    SourceRepo, Sourcify, State, StateBackend, Store, TrustedHead, VerifiedRpc,
};

/// Where a network's data comes from. An address the user did not give is
/// the network's default.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Endpoints {
    /// A JSON-RPC URL, or `fixture:<absolute path>` for a recording.
    pub rpc: Option<String>,
    /// Where Change Lists come from when not from `rpc`.
    pub bal_rpc: Option<String>,
    /// A beacon node URL for the light client, or `none` to trust no head.
    pub beacon: Option<String>,
    /// The beacon block root to start the light client from.
    pub checkpoint: Option<B256>,
}

/// Why a network could not be opened.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// An address is not one. It is not printed: the rest of it may be a key.
    #[error("an endpoint is an http:// or https:// URL")]
    Url,
    /// A recording cannot be read.
    #[error(transparent)]
    Recording(#[from] BackendError),
}

/// The parts of a network that was opened.
pub struct Opened {
    /// Where its data comes from.
    pub backend: Arc<dyn StateBackend>,
    /// Who vouches for its heads.
    pub trust: Arc<dyn TrustedHead>,
    /// Where source comes from.
    pub sources: Arc<dyn SourceRepo>,
}

impl Endpoints {
    /// The network, read from here. What is worth keeping is kept in
    /// `cache`. Nothing is sent yet.
    pub fn open(&self, network: Network, cache: &Path) -> Result<State, OpenError> {
        let Opened {
            backend,
            trust,
            sources,
        } = self.parts(network, cache)?;
        let store = Store::new(cache);
        // Only a reader who says so trusts no head. A beacon node that does
        // not answer is something else.
        Ok(if self.trusts_no_head() {
            State::untrusted(network, backend, sources, store)
        } else {
            State::new(network, backend, trust, sources, store)
        })
    }

    fn trusts_no_head(&self) -> bool {
        self.beacon.as_deref() == Some("none")
    }

    /// The same in its parts, for a caller that puts something in front of
    /// one.
    pub fn parts(&self, network: Network, cache: &Path) -> Result<Opened, OpenError> {
        let rpc = self.rpc.as_deref().unwrap_or(network.config().rpc_url);
        if let Some(recording) = rpc.strip_prefix("fixture:") {
            let recording = Arc::new(FixtureBackend::open(recording, network)?);
            return Ok(Opened {
                backend: recording.clone(),
                trust: if self.trusts_no_head() {
                    Arc::new(RpcUntrusted)
                } else {
                    Arc::new(RecordedHead(recording.clone()))
                },
                sources: recording,
            });
        }
        let beacon = (!self.trusts_no_head()).then(|| {
            let beacon = self.beacon.as_deref();
            beacon.unwrap_or(network.config().beacon_url)
        });
        let all = [Some(rpc), self.bal_rpc.as_deref(), beacon];
        let is_url = |url: &str| url.starts_with("http://") || url.starts_with("https://");
        if !all.into_iter().flatten().all(is_url) {
            return Err(OpenError::Url);
        }
        Ok(Opened {
            backend: Arc::new(VerifiedRpc::new(network, rpc, self.bal_rpc.as_deref())),
            trust: match beacon {
                Some(beacon) => Arc::new(BeaconLightClient::new(
                    network,
                    beacon,
                    self.checkpoint,
                    Store::new(cache),
                )),
                None => Arc::new(RpcUntrusted),
            },
            sources: Arc::new(Sourcify::default()),
        })
    }
}
