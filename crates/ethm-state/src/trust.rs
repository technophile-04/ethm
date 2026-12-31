//! Which block hashes are trusted.
//!
//! Everything else hangs off these: a header is checked against a trusted
//! hash, and every other byte against a header.

use std::sync::Arc;

use alloy_primitives::B256;
use ethm_providers::EndpointError;

use crate::{backend::BackendError, fixture::FixtureBackend};

/// The blocks a source of trust vouches for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor {
    /// The newest one. It can still be undone.
    pub latest: B256,
    /// The newest final one.
    pub finalized: B256,
}

/// How headers are trusted, for a reader to judge.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum HeadTrust {
    /// They are not: a node said so.
    Unchecked,
    /// They are the blocks of a recording.
    Recorded,
    /// A sync committee signed for them.
    SyncCommittee {
        /// Where the first committee came from.
        checkpoint: String,
        /// The newest beacon slot a committee signed for.
        slot: u64,
    },
}

/// Why nothing is vouched for right now.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    /// The source could not be reached.
    #[error(transparent)]
    Backend(#[from] BackendError),
    /// What the source served does not hold.
    #[error("the light client refused {what}: {why}")]
    Refused {
        /// Which message.
        what: &'static str,
        /// What is wrong with it.
        why: String,
    },
}

impl From<EndpointError> for TrustError {
    fn from(error: EndpointError) -> Self {
        Self::Backend(error.into())
    }
}

/// A source of trusted block hashes.
pub trait TrustedHead: Send + Sync {
    /// The blocks vouched for now. `None` says that this source never
    /// vouches for any.
    fn anchor(&self) -> Result<Option<Anchor>, TrustError>;

    /// The blocks vouched for as far as that is known already. Nobody is asked
    /// and nothing is waited for.
    fn at_hand(&self) -> Option<Anchor>;

    /// How the answers of [`anchor`](Self::anchor) come to be trusted.
    fn trust(&self) -> HeadTrust;
}

/// What another source has at hand. While it has nothing, nothing is trusted,
/// and that is no failure.
pub(crate) struct AtHand(pub(crate) Arc<dyn TrustedHead>);

impl TrustedHead for AtHand {
    fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
        Ok(self.0.at_hand())
    }

    fn at_hand(&self) -> Option<Anchor> {
        self.0.at_hand()
    }

    fn trust(&self) -> HeadTrust {
        self.0.trust()
    }
}

/// Trust in nothing. Headers come from the node that serves everything else,
/// so they are marked unverified and no value is graded `chain`.
#[derive(Clone, Copy, Debug, Default)]
pub struct RpcUntrusted;

impl TrustedHead for RpcUntrusted {
    fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
        Ok(None)
    }

    fn at_hand(&self) -> Option<Anchor> {
        None
    }

    fn trust(&self) -> HeadTrust {
        HeadTrust::Unchecked
    }
}

/// The block that a recording of a node is of. Whoever uses the recording has
/// chosen to trust its hash, and everything in it is checked from there.
#[derive(Clone, Copy, Debug)]
pub struct ChosenBlock(pub B256);

impl TrustedHead for ChosenBlock {
    fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
        Ok(self.at_hand())
    }

    fn at_hand(&self) -> Option<Anchor> {
        Some(Anchor {
            latest: self.0,
            finalized: self.0,
        })
    }

    fn trust(&self) -> HeadTrust {
        HeadTrust::Recorded
    }
}

/// The heads of a recording. Whoever uses a recording has chosen to trust
/// its `HEAD` file, and everything in it is checked from there.
pub struct RecordedHead(pub Arc<FixtureBackend>);

impl TrustedHead for RecordedHead {
    fn anchor(&self) -> Result<Option<Anchor>, TrustError> {
        let (latest, finalized) = self.0.heads()?;
        Ok(Some(Anchor { latest, finalized }))
    }

    fn at_hand(&self) -> Option<Anchor> {
        self.anchor().ok().flatten()
    }

    fn trust(&self) -> HeadTrust {
        HeadTrust::Recorded
    }
}
