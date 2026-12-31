//! Views: a contract's own read functions, run locally on checked state.
//!
//! This crate owns:
//!
//! - how the arguments of a call are read and its values decoded
//!   ([`ViewCall`], [`decoded`]);
//! - how a View is run, and what it read ([`eval`], [`ReadSet`]);
//! - whether a block can have moved it ([`staleness`], [`follow`]);
//! - what did move it, step by step ([`advance`]);
//! - whether a function is a getter that names a slot ([`probe_getter`]), and
//!   the Layout File such names make ([`probe_layout`]).
//!
//! It runs one call at a time on values that were checked already, and never
//! a transaction. So it can say between which two points of a block a View
//! moved and which writes lie between them, and not what the code that made
//! those writes was doing.
#![forbid(unsafe_code)]

mod argument;
mod call;
mod env;
mod getter;
mod layout;
mod reads;
mod record;
mod run;
mod sim;
mod source;
mod trial;
mod why;

pub use alloy_json_abi::{Function, JsonAbi, Param, StateMutability};
pub use argument::{Names, split};
pub use call::{CallError, Output, Value, ViewCall, called, decoded, function, written};
pub use env::BlockEnv;
pub use getter::{GetterProbe, GetterSlot, NotGetter, probe_getter, probe_told};
pub use layout::{LeftOut, ProbeError, ProbedLayout, probe_layout, probe_layout_told};
pub use reads::{EnvReads, ReadSet, Staleness, staleness};
pub use run::{
    Outcome, RunError, ViewError, ViewEval, ViewSpec, eval, eval_at, eval_calls_at, eval_told,
};
pub use sim::{Basis, Frame, FrameKind, NotSent, Ran, Simulation, SlotWrite, simulate};
pub use source::ToldState;
pub use why::{Cause, CauseStep, Followed, ViewDelta, advance, follow};
