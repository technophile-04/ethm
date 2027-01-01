//! Why there is no answer, in kinds that a caller can tell apart.

use ethm_providers::{ChainError, Failure, RpcFailure};
use ethm_registry::ChooseError;
use ethm_state::StateError;
use ethm_views::{CallError, ViewError};
use serde::{Deserialize, Serialize};

use crate::engine::{HandleError, QueryError};

/// Why there is no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedKind {
    /// The question has no answer, whatever the chain holds.
    Usage,
    /// Bytes did not pass their check.
    Check,
    /// The backend does not have it, or was not reached.
    Missing,
    /// The same, because it takes state from too long ago for this node.
    /// Another node can have it.
    TooOld,
    /// It was asked too often.
    Busy,
    /// It was not reached, or gave nothing that is an answer.
    Unreached,
    /// A name stands for nothing.
    NoName,
    /// Nobody has the source, or that part of it.
    NoSource,
    /// The handle was unused for so long that its place was given away.
    RefExpired,
    /// A reorg dropped what the handle names.
    RefReorged,
    /// The session's file could not be read or written.
    Session,
    /// A bug.
    Internal,
}

impl FailedKind {
    /// Whether the answer is only not there, and nothing is wrong.
    pub fn is_missing(self) -> bool {
        matches!(
            self,
            Self::Missing
                | Self::TooOld
                | Self::Busy
                | Self::Unreached
                | Self::NoName
                | Self::NoSource
        )
    }
}

/// A failure, in words that are not yet safe to print.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    /// Which kind.
    pub kind: FailedKind,
    /// What was expected and what was found. It can hold text from outside.
    pub message: String,
}

impl Failed {
    /// The question has no answer, whatever the chain holds.
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            kind: FailedKind::Usage,
            message: message.into(),
        }
    }

    /// Somebody who was asked does not have it.
    pub(crate) fn missing(message: impl Into<String>) -> Self {
        Self {
            kind: FailedKind::Missing,
            message: message.into(),
        }
    }
}

impl From<StateError> for Failed {
    fn from(error: StateError) -> Self {
        (&error).into()
    }
}

impl From<&StateError> for Failed {
    fn from(error: &StateError) -> Self {
        Self {
            kind: if error.is_too_old() {
                FailedKind::TooOld
            } else if error.is_missing() {
                FailedKind::Missing
            } else {
                FailedKind::Check
            },
            message: error.to_string(),
        }
    }
}

impl From<ChooseError> for Failed {
    fn from(error: ChooseError) -> Self {
        match error {
            ChooseError::State(error) => error.into(),
            ChooseError::Registry(_) => Self {
                kind: FailedKind::Check,
                message: error.to_string(),
            },
            ChooseError::Given(_) => Self::usage(error.to_string()),
        }
    }
}

impl From<ViewError> for Failed {
    fn from(error: ViewError) -> Self {
        match error {
            ViewError::State(error) => error.into(),
            ViewError::Evm(_) | ViewError::Code { .. } => Self {
                kind: FailedKind::Internal,
                message: error.to_string(),
            },
        }
    }
}

impl From<CallError> for Failed {
    fn from(error: CallError) -> Self {
        Self::usage(error.to_string())
    }
}

impl From<RpcFailure> for Failed {
    fn from(failure: RpcFailure) -> Self {
        let kind = match failure.failure {
            Failure::TooOld => FailedKind::TooOld,
            Failure::RateLimited => FailedKind::Busy,
            Failure::Unreachable(_) => FailedKind::Unreached,
            Failure::Unsupported | Failure::RangeTooWide | Failure::Refused(_) => {
                FailedKind::Missing
            }
        };
        Self {
            kind,
            message: failure.to_string(),
        }
    }
}

impl From<ChainError> for Failed {
    fn from(error: ChainError) -> Self {
        let kind = match error {
            ChainError::Node(failure) => return failure.into(),
            _ => FailedKind::Usage,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

impl From<QueryError> for Failed {
    fn from(error: QueryError) -> Self {
        let kind = match error {
            QueryError::Node(failure) => return failure.into(),
            QueryError::Proof(error) => return (&*error).into(),
            QueryError::Usage(_) | QueryError::Handle(HandleError::Wrong(_)) => FailedKind::Usage,
            QueryError::Handle(HandleError::Gone(_)) => FailedKind::RefExpired,
            QueryError::NoAddress(_) => FailedKind::NoName,
            QueryError::NoSource(_) => FailedKind::NoSource,
            QueryError::Provider(_) => FailedKind::Unreached,
            QueryError::Run(_) => FailedKind::Internal,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}
