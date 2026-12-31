//! The warm process behind the CLI.
//!
//! This crate owns sessions, the handles in them, `--delta` baselines, `tail`
//! cursors and the Views a session follows, the protocol between the `ethm`
//! binary and its daemon, and how one daemon per user is started, replaced and
//! stopped.
//!
//! [`Client::connect`] gives a line to a running daemon of this same build.
//! [`Client::ask`] sends one [`Request`] and gives typed data back. The
//! daemon formats nothing: what a line looks like is the CLI's, and so the
//! CLI says which things it printed, with [`Client::mint`], and gets their
//! handles.
//!
//! There are two paths, and they share nothing but the sessions. [`Request::Read`]
//! is answered from checked state, and [`Request::Ask`] by what a node says,
//! see ADR 0014.
//!
//! No request in one session changes the answer to a request in another.
//! What sessions share is checked chain data, which is the same for all. It
//! can only add: what one session fetched is still there for another when the
//! node has stopped serving it, and then an answer stands where "not
//! available" would have.

#![forbid(unsafe_code)]

mod answer;
mod client;
mod home;
mod protocol;
mod server;
mod session;
mod told;
mod wire;

pub use client::{Build, Client, ConnectError};
pub use home::Home;
pub use protocol::{
    Answer, Asked, Baseline, BlockLine, Card, ChainLine, Changes, Cursor, Failed, FailedKind,
    GivenFile, GivenLayout, Inspected, LayoutLine, LiveValue, LogCheck, Moved, Names, NodeLine,
    PROTOCOL, Query, Question, RangeDiff, Read, RegistryAt, RegistryLine, Reorg, Reply, Request,
    ResolvedName, Seen, Sent, SessionLine, Shown, Since, SlotCheck, SlotVerdict, SourceAnswer,
    SourceLine, SourcePart, SourceWant, Standing, Status, TAIL, Tail, TailBlock, Target, Thing,
    Token, Upgrade, ValuePlace, Verb, Version, Viewed, Why, Written,
};
pub use server::{ServeError, serve};
