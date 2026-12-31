//! Where chain data comes from, and what makes it safe to use.
//!
//! This crate owns the backend seam ([`StateBackend`]), which block hashes
//! are trusted ([`TrustedHead`]), the per-chain constants ([`Chain`]),
//! the slot journal, prior values, and what code an account runs at a point
//! inside a block ([`CodeIdentity`]).
//!
//! A backend hands over raw bytes and nothing it says is trusted. [`State`]
//! is the only reader of a backend, and every byte it returns went through
//! [`ethm_core::verify`] first. The one exception is an ENS name, which only
//! a node can resolve here, and [`State::resolve_name`] says so. What a
//! backend expects a run to read is no exception: it only says what to ask for
//! first (ADR 0018).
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
mod chain;
mod endpoints;
mod fixture;
mod identity;
mod journal;
mod known;
mod reader;
mod recorded;
mod rpc;
#[cfg(test)]
#[path = "../../ethm-providers/src/served.rs"]
mod served;
mod source;
mod state;
mod store;
mod trust;

pub use backend::{
    BackendError, BlockId, Capabilities, Expected, Places, ServedBlock, ServedReceipts,
    StateBackend, Want,
};
pub use beacon::BeaconLightClient;
pub use chain::{Chain, ChainConfig, UnknownChain};
pub use endpoints::{Endpoints, OpenError, Opened};
/// What a [`State`] gives a header as: one whose bytes were checked.
pub use ethm_core::Header;
pub use ethm_providers::{private_dir, write_private};
pub use fixture::FixtureBackend;
pub use identity::{
    CodeIdentity, Delegate, DelegationRules, ProxyPattern, RulesError, Target, in_code, pointed,
};
pub use journal::{Advance, Field, Journal};
pub use reader::StateReader;
pub use recorded::{HeaderFrom, RecordedBlock, RecordedError};
pub use rpc::VerifiedRpc;
pub use source::{Fetched, Source, SourceMatch, SourceRepo, Sourcify, SourcifyOver};
pub use state::{Block, Emitted, HeadView, Listed, ProofBudget, State, StateError, StatePoint};
pub use store::Store;
pub use trust::{
    Anchor, ChosenBlock, HeadTrust, RecordedHead, RpcUntrusted, TrustError, TrustedHead,
};
