//! Amounts of tokens, and the price of one in another.

use alloy_primitives::{Address, U256, U512};
use ethm_providers::ChainProfile;
use serde::{Deserialize, Serialize};

/// The most decimals that make sense. A contract can say any number below 256.
const MOST_DECIMALS: u8 = 77;

/// A token as it describes itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    /// Its address, which is zero for the chain's own coin.
    pub address: Address,
    /// How many digits stand after the point.
    pub decimals: u8,
    /// What it calls itself. Anything can be in it.
    pub symbol: String,
}

impl Token {
    /// A chain's own coin. It has no symbol when nobody said what it is
    /// called.
    pub fn native(chain: &ChainProfile) -> Self {
        Self {
            address: Address::ZERO,
            decimals: 18,
            symbol: chain.coin.unwrap_or_default().into(),
        }
    }

    /// Whether it is the chain's own coin.
    pub fn is_native(&self) -> bool {
        self.address.is_zero()
    }

    /// A token with what it said of itself. None when it has no decimals, for
    /// then no number is an amount of it.
    pub(crate) fn said(address: Address, decimals: U256, symbol: String) -> Option<Self> {
        let decimals = u8::try_from(decimals).ok()?;
        (decimals <= MOST_DECIMALS).then_some(Self {
            address,
            decimals,
            symbol,
        })
    }
}

/// A quantity of a token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Amount {
    /// The whole number, without its sign. A sum can be larger than any one
    /// value on a chain.
    pub raw: U512,
    /// Whether it is less than nothing.
    pub negative: bool,
    /// The token.
    pub token: Token,
}

impl Amount {
    /// So many of the smallest part of a token.
    pub fn new(raw: U256, token: Token) -> Self {
        Self {
            raw: U512::from(raw),
            negative: false,
            token,
        }
    }

    /// The exact number of whole tokens.
    pub fn scaled(&self) -> String {
        let sign = if self.negative { "-" } else { "" };
        format!(
            "{sign}{}",
            pointed(&self.raw.to_string(), self.token.decimals.into())
        )
    }
}

/// What one token costs in another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Price {
    /// How many of `per` for one of `of`. It is at least one: the two tokens
    /// are in the order that makes it so.
    pub value: String,
    /// The token that is counted.
    pub of: Token,
    /// The token that costs so much.
    pub per: Token,
}

/// The digits after the point of a price.
const PLACES: u8 = 8;

impl Price {
    /// The price in a pool that keeps the square root of how many `token1` one
    /// `token0` is, times 2^96. None for a pool with no price yet.
    pub(crate) fn from_sqrt(sqrt: U256, token0: &Token, token1: &Token) -> Option<Self> {
        // More bits than a square root of a pool has, or more decimals than
        // any token, would overflow below.
        if sqrt.is_zero() || sqrt.bit_len() > 160 || token0.decimals.max(token1.decimals) > 36 {
            return None;
        }
        let ten = |power: u8| U512::from(10).pow(U512::from(power));
        let sqrt = U512::from(sqrt);
        let one = sqrt * sqrt * ten(token0.decimals);
        let other = (U512::ONE << 192_usize) * ten(token1.decimals);
        let (over, under, of, per) = match one >= other {
            true => (one, other, token1, token0),
            false => (other, one, token0, token1),
        };
        // 2^192 and 36 decimals leave room for eight digits more.
        let digits = over.checked_mul(ten(PLACES))? / under;
        Some(Self {
            value: pointed(&digits.to_string(), PLACES.into()),
            of: of.clone(),
            per: per.clone(),
        })
    }
}

/// Digits with a point `places` from the end, and no zeros after it that say
/// nothing.
fn pointed(digits: &str, places: usize) -> String {
    let digits = format!("{digits:0>width$}", width = places + 1);
    let (whole, part) = digits.split_at(digits.len() - places);
    match part.trim_end_matches('0') {
        "" => whole.into(),
        part => format!("{whole}.{part}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(at: u8, decimals: u8) -> Token {
        Token {
            address: Address::repeat_byte(at),
            decimals,
            symbol: String::new(),
        }
    }

    #[test]
    fn an_amount_is_exact() {
        for (raw, decimals, scaled) in [
            (0u128, 18, "0"),
            (1, 18, "0.000000000000000001"),
            (1_500_000, 6, "1.5"),
            (2_000_000, 6, "2"),
            (7, 0, "7"),
        ] {
            let amount = Amount::new(U256::from(raw), token(1, decimals));
            assert_eq!(amount.scaled(), scaled);
        }
        let less = Amount {
            negative: true,
            ..Amount::new(U256::from(250), token(1, 2))
        };
        assert_eq!(less.scaled(), "-2.5");
        let most = Amount::new(U256::MAX, token(1, 77)).scaled();
        assert_eq!(most.len(), 79, "{most}");
    }

    #[test]
    fn a_token_with_senseless_decimals_has_no_amounts() {
        let said = |decimals| Token::said(Address::ZERO, decimals, String::new());
        assert!(said(U256::from(77)).is_some());
        assert_eq!(said(U256::from(78)), None);
        assert_eq!(said(U256::MAX), None);
    }

    /// The first price of the example in the Uniswap v3 book: a square root of
    /// 5602277097478614198912276234240 is 5,000 of the second token for one of
    /// the first when both have 18 decimals.
    #[test]
    fn a_price_is_given_the_way_round_that_is_more_than_one() {
        let sqrt: U256 = "5602277097478614198912276234240".parse().unwrap();
        let (eth, usd) = (token(1, 18), token(2, 18));
        let price = Price::from_sqrt(sqrt, &eth, &usd).unwrap();
        assert!(
            price.value.starts_with("5000") || price.value.starts_with("4999.99"),
            "{price:?}"
        );
        assert_eq!(
            (price.of.address, price.per.address),
            (usd.address, eth.address)
        );

        // One to one, with 6 decimals against 18: a millionth of a millionth.
        let (usdc, weth) = (token(1, 6), token(2, 18));
        let price = Price::from_sqrt(U256::ONE << 96, &usdc, &weth).unwrap();
        assert_eq!(price.value, "1000000000000");
        assert_eq!(
            (price.of.address, price.per.address),
            (usdc.address, weth.address)
        );
        assert_eq!(Price::from_sqrt(U256::ZERO, &usdc, &weth), None);
        assert_eq!(Price::from_sqrt(U256::MAX, &usdc, &weth), None);
        // The widest that can be does not overflow.
        let widest = (U256::ONE << 160) - U256::ONE;
        assert!(Price::from_sqrt(widest, &token(1, 36), &token(2, 0)).is_some());
        assert!(Price::from_sqrt(U256::ONE, &token(1, 0), &token(2, 36)).is_some());
    }
}
