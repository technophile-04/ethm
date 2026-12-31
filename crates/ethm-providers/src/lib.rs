//! What is asked of somebody else, and nothing about whether it is true.
//!
//! This crate owns the HTTP transport ([`Endpoint`]): the connections, how
//! long an answer may take and how large it may be, when a request is sent
//! again, and that no key in a URL is ever printed. On top of it is JSON-RPC
//! ([`Node`]): many calls in one request, and what an error of a node means.
//!
//! What it returns is told and not checked. It links no crate that checks or
//! decodes, so nothing here can turn an answer into a checked input. That is
//! done above, in `ethm-state`, with the bytes as they were served. `cargo
//! xtask guardrails` holds that rule.
//!
//! Everything blocks, see ADR 0007.

#![forbid(unsafe_code)]

mod endpoint;
mod json_rpc;
mod parallel;
#[cfg(test)]
mod served;

pub use endpoint::{Endpoint, EndpointError};
pub use json_rpc::{Call, Node};
pub use parallel::in_parallel;
