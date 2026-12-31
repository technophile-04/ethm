//! The pure Fact engine: same inputs, same bytes, on a laptop or in a browser.
//!
//! This crate owns what counts as checked bytes ([`verify`]), where candidate
//! keys come from, the Fact shape and its canonical encoding ([`canon`]). It
//! is `no_std`, holds no state, and never touches a network, a clock or the
//! EVM. Bytes arrive from a caller and leave as checked values or as an
//! error.
//!
//! Start at [`verify`]: it is the only code that can mint a [`Header`], or a
//! [`ChangeList`] graded [`ValueGrade::Chain`]. Checked parts make a
//! [`BlockInput`], and [`RawBlock::check`] is the whole way there from what a
//! node served. [`prepare`] searches it once, and the [`PreparedBlock`]
//! says which prior values it could use and decodes into a [`FactStream`].
//! [`prepare_for`] does the same for a few accounts of the block.
//! [`json`] shows one to a reader.
//! What the search leaves without a place, [`Recipes`] and [`KeyHint`]s from
//! elsewhere can still place.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod canon;
mod change_list;
mod decode;
mod fact;
mod grid;
mod hints;
mod input;
pub mod json;
mod keys;
mod profile;
mod recipe;
mod search;
mod sets;
mod standards;
mod touched;
pub mod verify;
pub mod wire;

pub use canon::CanonError;
pub use change_list::{ChangeList, ValueGrade};
pub use decode::{
    AccountFacts, NeedSet, PreparedAccounts, PreparedBlock, Unplaced, decode, prepare, prepare_for,
};
pub use fact::{
    Class, Coord, Coverage, CrossCheck, Event, FORMAT, Fact, FactKind, FactStream, KeyOrigin,
    Naming, PlaceGrade, StorageFact, StreamHeader, TrustGrade, Verdict,
};
pub use hints::{HintError, HintSet, KeyHint};
pub use input::{BlockError, BlockInput, InputError, RawBlock, TxView};
pub use profile::FIXED_BELOW;
pub use recipe::{Recipe, RecipeError, Recipes};
pub use sets::{AssignError, LayoutSet, Prestate};
pub use verify::{Header, VerifyError};
