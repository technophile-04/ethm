//! What is asked of somebody else, and nothing about whether it is true.
//!
//! There are four seams, one for each kind of question (ADR 0017):
//!
//! - [`ChainRpc`], a node. [`LiveRpc`] asks one over HTTP and [`ReplayRpc`]
//!   answers from a recording. [`Rpc`] is what others ask it through.
//! - [`AbiProvider`], what code is called inside. [`AbiLookup`] asks all of
//!   them in one order.
//! - [`NameProvider`], names for addresses: [`EnsUniversal`] and [`Labels`].
//! - [`HistoryProvider`], what an account did: [`RecentLogs`] of a node, and
//!   [`RecordedHistory`].
//!
//! This crate owns the HTTP transport ([`Endpoint`]): the connections, how
//! long an answer may take and how large it may be, when a request is sent
//! again, and that no key in a URL is ever printed. It owns how a node is
//! asked ([`Rpc`]), which chains are known ([`ChainProfile`]), the order in
//! which names are looked for, how far a gateway that a contract names is
//! followed, and what of all this is kept ([`ToldCache`]).
//!
//! What it returns is told and not checked. It links no crate that checks or
//! decodes, so nothing here can turn an answer into a checked input. That is
//! done above, in `ethm-state`, with the bytes as they were served. `cargo
//! xtask guardrails` holds that rule.
//!
//! Everything blocks, see ADR 0007.

#![forbid(unsafe_code)]

mod abi;
mod answers;
mod archive;
mod cache;
mod chain_rpc;
mod endpoint;
mod failure;
mod history;
mod hosts;
mod json_rpc;
mod names;
mod ordered;
mod parallel;
mod private;
mod profile;
mod replay;
mod rpc;
#[cfg(test)]
mod served;
mod web;

pub use abi::{
    AbiLookup, AbiProvider, Code, Described, FunctionName, GivenAbi, GivenAbiError, LocalArtifacts,
    Looked, NameOrigin, Selector, Sourcify, Wanted,
};
pub use answers::{
    Authorization, Block, BlockRange, BlockRef, Log, Mined, Pinned, Receipt, Transaction,
};
pub use archive::AskedArchive;
pub use cache::ToldCache;
pub use chain_rpc::{ChainRpc, LiveRpc, RpcCall, RpcError};
pub use endpoint::{Endpoint, EndpointError};
pub use failure::{Failure, RpcFailure};
pub use history::{Activity, HistoryProvider, RecentLogs, RecordedHistory};
pub use json_rpc::{Call, Node};
pub use names::{
    EnsUniversal, Label, LabelKind, Labels, LabelsError, NameProvider, Resolution, Resolved,
    ResolvedBy, UNIVERSAL_RESOLVER,
};
pub use ordered::{NotOneChain, OrderedLogs};
pub use parallel::in_parallel;
pub use private::{is_own_dir, private_dir, write_private};
pub use profile::{
    ChainError, ChainId, ChainProfile, EvmRules, HOODI, MAINNET, NodeChoice, SEPOLIA,
};
pub use replay::{Exchange, Fetched, Recording, RecordingError, ReplayRpc};
pub use rpc::{
    AccessEntry, AccessList, AccountState, CallBlock, Called, ContractCall, ETH, Enough, GasPrice,
    Head, Hints, LogFilter, MULTICALL3, NewestLogs, NextBlock, Rpc, SentTransaction, Simulated,
    SimulatedLog, StateAnswer, StateOverrides, StateQuery, Unsent, WholeBlock,
};
pub use web::{Fetch, FetchFrom, LiveWeb, Web};

/// Why a provider gave no answer. The answer it was asked for goes on without
/// it and says so.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    /// It was not reached.
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
    /// The node it needs did not answer.
    #[error(transparent)]
    Node(#[from] RpcFailure),
    /// What it said is of no use.
    #[error("{provider}: {problem}")]
    Odd {
        /// Who that is.
        provider: String,
        /// What was wrong with it.
        problem: String,
    },
}
