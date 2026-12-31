//! Sums that are exact, whatever is added up.

use alloy_primitives::{U256, U512};

/// What came and what went, kept apart until somebody asks what is left.
///
/// An event can say any number of 256 bits, and a token that lies says the
/// largest one again and again. Each side has 512 bits, which 2^256 such
/// numbers do not fill, so no sum here is ever cut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Total {
    plus: U512,
    minus: U512,
}

impl Total {
    /// Adds a number with its sign.
    pub(crate) fn add(&mut self, count: U256, negative: bool) {
        let side = if negative {
            &mut self.minus
        } else {
            &mut self.plus
        };
        *side += U512::from(count);
    }

    /// Adds all of another sum.
    pub(crate) fn merge(&mut self, other: Self) {
        self.plus += other.plus;
        self.minus += other.minus;
    }

    /// How much is left, without its sign.
    pub(crate) fn size(self) -> U512 {
        self.plus.abs_diff(self.minus)
    }

    /// Whether more went than came.
    pub(crate) fn is_negative(self) -> bool {
        self.minus > self.plus
    }

    pub(crate) fn is_zero(self) -> bool {
        self.plus == self.minus
    }
}
