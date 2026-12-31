//! What a question is answered with.
//!
//! [`Engine`] is asked `show` and `call` on the told path (ADR 0014) and gives
//! an [`Answer`]: typed, for one chain, about one block, with a [`Trust`] that
//! says where its values and its names came from.
//!
//! The rules that live here and nowhere else:
//!
//! - what a target is ([`Target`]). Text that the chain supplied never says
//!   which address is meant: a token can call itself anything.
//! - how events and errors are decoded, and whose ABI is tried first.
//! - which token an integer is an amount of ([`UnitRules`]). An integer that
//!   no rule and no `--unit` speaks of is never scaled.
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
mod engine;
mod known;
mod show;
mod target;
mod units;

pub use amount::{Amount, Price, Token};
pub use answer::{
    Answer, At, BlockCard, BlockOutcome, CallCard, Called, CalledFunction, CodeCard, ContractCard,
    Data, DecodedError, DecodedEvent, EnsCard, Money, Moved, Named, NamedView, Party, Primary,
    ProxyCard, Read, Reading, Returned, Sent, Shown, SourceCard, TransactionCard, WalletCard,
    Wrong,
};
pub use badge::{NameWord, Trust, ValueWord};
pub use call::{CallText, Calls, Function, MOST_CALLS, OutputSelector};
pub use decode::panic_words;
pub use engine::{
    Asked, Engine, HandleError, Handles, Meant, NoHandles, QueryError, Sources, no_label,
};
pub use target::{Target, block_ref};
pub use units::{UnitRules, UnitRulesError};
