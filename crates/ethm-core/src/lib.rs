//! The pure Fact engine: same inputs, same bytes, on a laptop or in a browser.
//!
//! This crate owns what counts as checked bytes ([`verify`]), where candidate
//! keys come from, the Fact shape and its canonical encoding. It is `no_std`,
//! holds no state, and never touches a network, a clock or the EVM. Bytes
//! arrive from a caller and leave as checked values or as an error.
//!
//! Start at [`verify`]: it is the only code that can mint a [`Header`], or a
//! [`ChangeList`] graded [`ValueGrade::Chain`].

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod change_list;
pub mod verify;
pub mod wire;

pub use change_list::{ChangeList, ValueGrade};
pub use verify::{Header, VerifyError};
