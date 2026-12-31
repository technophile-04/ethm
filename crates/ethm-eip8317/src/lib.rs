//! EIP-8317 storage layouts, pinned to `ethereum/EIPs@b02c5f5`.
//!
//! This crate owns the layout format and every rule the EIP states about it:
//! which files are valid, how a named entry maps to a slot, how a slot value
//! decodes, and which bits of a slot a value covers. It also owns the evidence
//! envelope that sits beside a layout file and says which name grades each
//! entry has earned, and the Slot Path that the formulas produce.
//!
//! It is `no_std`, and it never fetches a file, searches for a key or decides
//! which layout applies to an account.
//!
//! Start at [`Layout::parse`]. From a valid layout, [`Layout::slot_of`] goes
//! from a name to a place, [`Layout::locate`] from a place to the values that
//! sit there, and [`Layout::decode`] reads them out of a slot.
//! [`Layout::search_plan`] says where the hashed storage starts and what keys
//! it takes, for a search that starts from slots alone.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

#[cfg(feature = "declared")]
mod declared;
mod envelope;
mod file;
mod jcs;
mod layout;
mod locate;
mod path;
mod place;

#[cfg(feature = "declared")]
pub use declared::Declared;
pub use envelope::{
    Contradiction, ContradictionKind, EnvelopeError, Finding, LayoutEnvelope, NameGrade,
    NameGrades, Observation, Seen, Standing, Status, Strength, TESTED_BLOCKS, TESTED_WRITES,
};
pub use layout::{Clash, ComposeError, Layout, LayoutError, LayoutId, LayoutPart, PartRole};
pub use locate::{Decoded, EntryPath, Hit, Located, NamedValue, PathError, ValueKind};
pub use path::{
    BytesKeyEnc, Erc1967Role, HashOrder, KeyEnc, PathFormError, Root, SlotPath, Step, hash_key,
    hash_slot,
};
pub use place::{HashNode, HashStep, KeyType, ROOT_LIMIT, SearchPlan};
