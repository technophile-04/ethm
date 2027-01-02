//! What a question is answered with.
//!
//! [`Engine`] is asked `show`, `call`, `sim`, `logs`, `tail`, `diff`, `why` and
//! `source` on the told path (ADR 0014) and gives an [`Answer`]: typed, for one chain,
//! held to one block, with a [`Trust`] that says where its values and its
//! names came from. `logs`, `call` and `sim` can be asked with a `State` too.
//! Then the logs are those that the headers commit to, and a call or a
//! transaction runs here on what was proven.
//!
//! [`proven`] has the other path: what `inspect`, `--writes`, `--check-slot` and
//! `source --verify` say, from checked state alone. What went wrong on either is a
//! [`Failed`], and its kind is what an exit code is made of.
//!
//! The rules that live here and nowhere else:
//!
//! - what a target is ([`Target`]). Text that the chain supplied never says
//!   which address is meant: a token can call itself anything.
//! - how events and errors are decoded, and whose ABI is tried first.
//! - which logs a question means, and what they come to: `logs/picked.rs`.
//! - what an account gained and lost, from the logs of token movements, and
//!   that every sum is exact: `total.rs`.
//! - which token an integer is an amount of ([`UnitRules`]). An integer that
//!   no rule and no `--unit` speaks of is never scaled.
//! - what a node and a run here say differently of a transaction, and that
//!   none of it is left out: `sim/compared.rs` (ADR 0019).
//! - why a transaction reverted, by running it again: `replay.rs`.
//! - in which blocks a View moved, and that one which no node answered for is
//!   none of them: `why.rs`.
//! - which names the storage writes of a simulation get: `writes.rs`. The
//!   kernel gives them, and this crate says what it is given.
//! - which part of a file is a function, and in what order those with one name
//!   are shown: `source/functions.rs`.
//! - what a session remembers of its looks on the proven path, and when it
//!   forgets that: `proven/memory.rs`. The daemon keeps it on disk.
//! - the Trust Badge (ADR 0015).
//!
//! What is asked of a node, and in how many round trips, is a rule of
//! `ethm-providers`. How a function's arguments are read and what it returns is
//! decoded is one of `ethm-views`. The names and symbols in an answer are text
//! from outside, and only `ethm-cli` prints them.

#![forbid(unsafe_code)]

mod amount;
mod answer;
mod badge;
mod call;
mod decode;
mod diff;
mod engine;
mod events;
mod failed;
mod known;
mod logs;
pub mod proven;
mod replay;
mod show;
mod sim;
mod source;
mod spans;
mod tail;
mod target;
mod total;
mod units;
mod why;
mod writes;

pub use amount::{Amount, Price, Token};
pub use answer::{
    ActivityCard, ActivityLine, Answer, At, Authorized, BlockCard, BlockLine, BlockOutcome, Blocks,
    CallCard, Called, CalledFunction, CodeCard, ContractCard, Data, DecodedError, DecodedEvent,
    DiffCard, EnsCard, Flow, Followed, Found, Further, Group, GroupKey, Kind, LogsCard, Money,
    Moved, Named, NamedView, NetLine, Older, Party, Primary, ProxyCard, Read, ReadChange, Reading,
    Recent, ResolvedName, Returned, RunChange, Sent, Shown, SourceCard, StorageRoot, Subject,
    TailBlock, TailCard, TailTransaction, Tailed, TransactionCard, ViewMove, WalletCard, Wrong,
};
pub use badge::{NameWord, Trust, ValueWord};
pub use call::{CallText, Calls, Function, MOST_CALLS, OutputSelector};
pub use decode::panic_words;
pub use diff::{DiffAsked, USUAL_DIFF};
pub use engine::{
    Asked, Engine, HandleError, Handles, Meant, NoHandles, QueryError, Sources, no_label,
};
pub use failed::{Failed, FailedKind};
pub use logs::{BlocksAsked, Last, LogsAsked, LogsForm, MOST_EVENTS, MOST_WHOLE, USUAL_BLOCKS};
pub use replay::ReplayCard;
pub use show::{MOST_HISTORY, USUAL_HISTORY};
pub use sim::{
    Allowed, Approval, Compared, Difference, Differs, Does, Ended, FrameCard, MOST_TRIED, SimAsked,
    SimSpec, SimulationCard, Stopped, TriedCard, TxText, Way, hex,
};
pub use source::{SourceFound, SourceLines, SourcePart, SourceWant};
pub use tail::{MOST_TAIL, MOST_TAIL_WHOLE, TailAsked, USUAL_TAIL};
pub use target::{BlockAt, Target};
pub use units::{UnitRules, UnitRulesError};
pub use why::{Ending, USUAL_WHY, ViewGap, ViewStep, WhyAsked, WhyCard};
pub use writes::Proofs;
