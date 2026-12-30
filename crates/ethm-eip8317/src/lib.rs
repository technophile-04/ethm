//! EIP-8317 storage layouts.
//!
//! This crate owns the layout format and every rule the EIP states about it:
//! which files are valid, how a named entry maps to a slot, how a slot value
//! decodes, and which bits of a slot a value covers. It also owns the evidence
//! envelope that sits beside a layout file and says which name grades each
//! entry has earned.
//!
//! It is `no_std`, and it never fetches a file, searches for a key or decides
//! which layout applies to an account.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
