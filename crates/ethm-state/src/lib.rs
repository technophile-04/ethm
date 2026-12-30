//! Where chain data comes from.
//!
//! This crate owns every network and disk access for chain data: the backend
//! seam, caching, the slot journal that supplies old values, rollback on a
//! reorg, and which code an account runs at a point in a block. Backends hand
//! over raw bytes, and nothing they say is trusted until `ethm-core` has
//! checked it.

#![forbid(unsafe_code)]
