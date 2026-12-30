//! Local runs of a contract's own read functions.
//!
//! This crate owns the Read Set recorded during a run, the rule for when a
//! View is stale, the attribution of a changed value to the writes that moved
//! it, and the identity test that lets a getter name a slot.

#![forbid(unsafe_code)]
