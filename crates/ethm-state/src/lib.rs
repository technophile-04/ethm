//! Where chain data comes from, and what makes it safe to use.
//!
//! This crate owns the backend seam ([`StateBackend`]), which block hashes
//! are trusted ([`TrustedHead`]), the per-network constants ([`Network`]),
//! the slot journal, prior values, and what code an account runs at a point
//! inside a block ([`CodeIdentity`]).
//!
//! A backend hands over raw bytes and nothing it says is trusted. [`State`]
//! is the only reader of a backend, and every byte it returns went through
//! [`ethm_core::verify`] first. There are two exceptions. An ENS name only a
//! node can resolve here, and [`State::resolve_name`] says so. And a dev node
//! cannot prove the state it made, so a reader who trusts no head reads it by
//! its word ([`State::untrusted`], ADR 0014).
//!
//! A block comes in two tiers: [`Listed`], its header and what it changed, and
//! [`Block`], all of it. A reader takes the first until it needs the second,
//! see ADR 0010.
//!
//! Everything blocks. A reader that waits on the network waits in its own
//! thread, see ADR 0007.

#![forbid(unsafe_code)]

mod backend;
mod beacon;
mod dev_node;
mod endpoints;
mod fixture;
mod identity;
mod journal;
mod known;
mod network;
mod private;
mod reader;
mod recorded;
mod rpc;
#[cfg(test)]
mod served;
mod source;
mod state;
mod store;
mod trust;

pub use backend::{
    AccountPart, BackendError, BlockId, Capabilities, ServedBlock, StateBackend, Want,
};
pub use beacon::BeaconLightClient;
pub use endpoints::{Endpoints, OpenError, Opened};
pub use fixture::FixtureBackend;
pub use identity::{CodeIdentity, Delegate, DelegationRules, ProxyPattern, RulesError, Target};
pub use journal::{Advance, Field, Journal};
pub use network::{Network, NetworkConfig, UnknownNetwork};
pub use private::{private_dir, write_private};
pub use reader::StateReader;
pub use recorded::{HeaderFrom, RecordedBlock, RecordedError};
pub use rpc::{Endpoint, VerifiedRpc};
pub use source::{Fetched, Source, SourceMatch, SourceRepo, Sourcify};
pub use state::{Block, HeadView, Listed, ProofBudget, State, StateError, StatePoint, in_parallel};
pub use store::Store;
pub use trust::{Anchor, HeadTrust, RecordedHead, RpcUntrusted, TrustError, TrustedHead};
