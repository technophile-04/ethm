//! The warm process behind the CLI.
//!
//! This crate owns sessions, the handle tables, baselines and cursors, and the
//! head and reorg feed. It answers typed requests with typed data and never
//! formats text.

#![forbid(unsafe_code)]
