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
//! [`BlockInput`], and [`decode`] turns that into a [`FactStream`].

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod canon;
mod change_list;
mod decode;
mod fact;
mod hints;
mod input;
mod search;
mod sets;
mod standards;
pub mod verify;
pub mod wire;

pub use canon::CanonError;
pub use change_list::{ChangeList, ValueGrade};
pub use decode::{NeedSet, decode, needs};
pub use fact::{
    Class, Coord, Coverage, CrossCheck, Event, FORMAT, Fact, FactStream, Grades, KeyOrigin,
    NamedValue, Naming, PlaceGrade, StreamHeader, Subject, TrustGrade, Verdict,
};
pub use hints::{HintError, HintSet, KeyHint};
pub use input::{BlockInput, InputError, TxView};
pub use sets::{AssignError, LayoutSet, Prestate};
pub use verify::{Header, VerifyError};
