//! What is asked in the recordings under `fixtures/rpc`. `cargo xtask
//! record-rpc` asks it of a live node, and the tests ask it of the recording,
//! so the two cannot drift apart.

#![allow(dead_code, reason = "each user of this file needs a part of it")]

use alloy_primitives::{Address, B256, Bytes, U256, address, b256, bytes};
use ethm_providers::{ContractCall, LogFilter, Selector, Unsent};

pub(crate) const USDC: Address = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");
pub(crate) const DAI: Address = address!("6B175474E89094C44Da98b954EedeAC495271d0F");
pub(crate) const WETH: Address = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");
pub(crate) const POOL_MANAGER: Address = address!("000000000004444c5dc75cB358380D2e3dE08A90");
/// `vitalik.eth`.
pub(crate) const VITALIK: Address = address!("d8dA6BF26964aF9D7eEd9e03E53415D37aA96045");
/// Nobody has code here.
pub(crate) const EMPTY: Address = address!("00000000000000000000000000000000deadbeef");

pub(crate) const DECIMALS: Bytes = bytes!("313ce567");
pub(crate) const SYMBOL: Bytes = bytes!("95d89b41");
const OWNER: Bytes = bytes!("8da5cb5b");

/// `transferFrom` of more than anybody has. DAI gives a reason, and WETH
/// reverts with nothing.
const TOO_MUCH: Bytes = bytes!(
    "23b872dd"
    "00000000000000000000000000000000000000000000000000000000deadbeef"
    "000000000000000000000000000000000000000000000000000000000000dead"
    "00ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
);

/// What a card of a few tokens needs.
pub(crate) fn tokens() -> Vec<ContractCall> {
    let of = |token| [SYMBOL, DECIMALS].map(|data| ContractCall::new(token, data));
    [USDC, DAI, WETH].into_iter().flat_map(of).collect()
}

/// The same on Base.
pub(crate) fn tokens_on_base() -> Vec<ContractCall> {
    let of = |token| [SYMBOL, DECIMALS].map(|data| ContractCall::new(token, data));
    [
        address!("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
        address!("4200000000000000000000000000000000000006"),
    ]
    .into_iter()
    .flat_map(of)
    .collect()
}

/// Calls that each end in another way: a value, a reason, a bare revert, an
/// address with no code, and a value again.
pub(crate) fn endings() -> Vec<ContractCall> {
    vec![
        ContractCall::new(USDC, DECIMALS),
        ContractCall::new(DAI, TOO_MUCH),
        ContractCall::new(WETH, TOO_MUCH),
        ContractCall::new(EMPTY, DECIMALS),
        ContractCall::new(POOL_MANAGER, OWNER),
    ]
}

/// Calls by somebody.
pub(crate) fn as_somebody() -> Vec<ContractCall> {
    let mut calls = tokens();
    calls.truncate(2);
    calls[1].from = Some(VITALIK);
    calls
}

/// The decimals of a proxy, asked by nobody.
pub(crate) fn decimals() -> Unsent {
    Unsent {
        to: Some(USDC),
        data: DECIMALS,
        ..Unsent::default()
    }
}

/// Wrapping one wei, then a transfer that has no arguments.
pub(crate) fn transactions() -> Vec<Unsent> {
    let transaction = |to, value, data| Unsent {
        from: VITALIK,
        to: Some(to),
        value,
        data,
        ..Unsent::default()
    };
    vec![
        transaction(WETH, U256::ONE, bytes!("d0e30db0")),
        transaction(USDC, U256::ZERO, bytes!("a9059cbb")),
    ]
}

/// `OwnershipTransferred(address,address)` of any contract, which a public node gives for one
/// block at a time.
pub(crate) fn new_owners() -> LogFilter {
    LogFilter {
        addresses: Vec::new(),
        topics: vec![vec![b256!(
            "8be0079c531659141344cd1fd0a4f28419497f9722a3daafe3b4186f6b6457e0"
        )]],
    }
}

/// How many blocks [`new_owners`] is asked over.
pub(crate) const WINDOW: u64 = 8;

/// The slot of an ERC-1967 implementation.
pub(crate) const IMPLEMENTATION: B256 =
    b256!("360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc");

/// Names, and the addresses they are known to have.
pub(crate) const NAMES: [(&str, Option<Address>); 5] = [
    ("vitalik.eth", Some(VITALIK)),
    // The test of ENS for a client that uses the Universal Resolver. One that
    // does not gets 0x1111….
    (
        "ur.integration-tests.eth",
        Some(address!("2222222222222222222222222222222222222222")),
    ),
    // The resolver is set for `offchaindemo.eth`, and a gateway has the rest.
    ("test.offchaindemo.eth", None),
    ("jesse.base.eth", None),
    ("nosuchname-zzz-123.eth", None),
];

/// `executeBatch`, the `Transfer` event, and an error of Uniswap v4.
pub(crate) const SELECTORS: [Selector; 3] = [
    Selector::Function(alloy_primitives::fixed_bytes!("34fcd5be")),
    Selector::Event(b256!(
        "ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef"
    )),
    Selector::Function(alloy_primitives::fixed_bytes!("5212cba1")),
];
