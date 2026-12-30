//! Which layout describes an account.
//!
//! This crate owns the way from verified source to a Layout File
//! ([`from_source`]) and the choice of a layout for the code an account runs
//! at a point in a block ([`Layouts`]). The store and the scoring pipeline
//! for shared layouts are built here next.

#![forbid(unsafe_code)]

mod choose;
mod solc;

pub use choose::{ChooseError, Described, Given, LayoutGrade, Layouts};
pub use solc::{Converted, SolcError, from_source};
