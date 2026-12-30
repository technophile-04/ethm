//! Which code an account runs, at a point inside a block.
//!
//! A proxy keeps its storage and borrows its code, so the layout to read it
//! with is its implementation's. That changes with every upgrade, so the
//! question is always asked at the block and index being read, never at the
//! head. Every pattern here is read from proven state or from the code
//! itself. One that is found and cannot be followed is said to be
//! unresolved, and nothing is guessed.

use alloy_primitives::{Address, B256, KECCAK256_EMPTY, U256, b256, hex};
use ethm_eip8317::{Erc1967Role, Root};
use serde_json::Value;

/// How a proxy names its implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProxyPattern {
    /// The ERC-1967 implementation slot.
    Erc1967,
    /// The ERC-1967 beacon slot: another contract names the implementation.
    Beacon,
    /// The implementation slot of early OpenZeppelin proxies.
    ZeppelinOs,
    /// EIP-1167: the address is in the code.
    Minimal,
    /// EIP-7702: an account with a key delegates to the address in its code.
    Delegation,
    /// A Safe proxy, known by its code hash, with the address in slot 0.
    Safe,
}

impl ProxyPattern {
    /// The words as printed.
    pub fn name(self) -> &'static str {
        match self {
            Self::Erc1967 => "erc1967",
            Self::Beacon => "erc1967 beacon",
            Self::ZeppelinOs => "zeppelinos",
            Self::Minimal => "eip1167",
            Self::Delegation => "eip7702",
            Self::Safe => "safe",
        }
    }
}

/// The code behind a proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Target {
    /// How it was found.
    pub pattern: ProxyPattern,
    /// The account whose code runs.
    pub address: Address,
    /// `keccak256` of that code at the same point.
    pub code_hash: B256,
    /// The beacon that names it, for that pattern.
    pub beacon: Option<Address>,
}

/// Whether an account runs its own code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delegate {
    /// No known proxy pattern is in use. That is not a proof that the code
    /// delegates nowhere: a diamond, for one, is not recognised.
    None,
    /// It runs the code of another account.
    To(Target),
    /// It is a proxy of this pattern, and nothing proven here says what the
    /// contract it asks answers.
    Unresolved {
        /// The pattern.
        pattern: ProxyPattern,
        /// The contract it asks.
        ask: Address,
    },
}

/// The code of an account at one point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CodeIdentity {
    /// The account.
    pub account: Address,
    /// `keccak256` of its own code.
    pub code_hash: B256,
    /// The code it borrows.
    pub delegate: Delegate,
}

impl CodeIdentity {
    /// Whether the account has code at all.
    pub fn has_code(&self) -> bool {
        self.code_hash != KECCAK256_EMPTY && !self.code_hash.is_zero()
    }

    /// The account whose code decides what storage means, with that code's
    /// hash: the implementation behind a proxy, or the account itself.
    /// `None` when it is a proxy that cannot be followed.
    pub fn running(&self) -> Option<(Address, B256)> {
        match self.delegate {
            Delegate::None => Some((self.account, self.code_hash)),
            Delegate::To(target) => Some((target.address, target.code_hash)),
            Delegate::Unresolved { .. } => None,
        }
    }
}

/// `keccak256("org.zeppelinos.proxy.implementation")`.
const ZEPPELINOS: B256 = b256!("7050c9e0f4ca769c69bd3a8ef740bc37934f8e2c036e5a723fd8ee048ed3f8c3");

/// The runtime code of Safe proxies, versions 1.0.0, 1.1.1 and 1.3.0, as
/// `proxyRuntimeCode()` of each factory on mainnet returns it.
const SAFE_PROXIES: [B256; 4] = [
    b256!("f8fffcb9b9c73fbc4ffb6dc52f0001fa998951e0d4177894b1b899f7732b6eaf"),
    b256!("aea7d4252f6245f301e540cfbee27d3a88de543af8e49c5c62405d5499fab7e5"),
    b256!("b89c1b3bdf2cf8827818646bce9a8f6e372885f8c55e5c07acbd307cb133b000"),
    // Version 1.4.1, whose factory has no such function: the code of a live
    // proxy it made on Sepolia.
    b256!("d7d408ebcd99b2b70be43e20253d6d92a8ea8fab29bd3be7f55b10032331fb4c"),
];

/// The slots that can name an implementation, in the order they are looked
/// at. The first with an address in it decides.
pub(crate) fn proxy_slots() -> [(ProxyPattern, U256); 3] {
    [
        (
            ProxyPattern::Erc1967,
            Root::Erc1967(Erc1967Role::Implementation).eval(),
        ),
        (
            ProxyPattern::Beacon,
            Root::Erc1967(Erc1967Role::Beacon).eval(),
        ),
        (ProxyPattern::ZeppelinOs, U256::from_be_bytes(ZEPPELINOS.0)),
    ]
}

pub(crate) fn is_safe_proxy(code_hash: B256) -> bool {
    SAFE_PROXIES.contains(&code_hash)
}

/// The address in the code itself: an EIP-7702 designator or a minimal
/// proxy, in the EIP-1167 form or the shorter one with `PUSH0`.
pub(crate) fn in_code(code: &[u8]) -> Option<(ProxyPattern, Address)> {
    const FORMS: [(&[u8], &[u8], ProxyPattern); 3] = [
        (&hex!("ef0100"), &[], ProxyPattern::Delegation),
        (
            &hex!("363d3d373d3d3d363d73"),
            &hex!("5af43d82803e903d91602b57fd5bf3"),
            ProxyPattern::Minimal,
        ),
        (
            &hex!("365f5f375f5f365f73"),
            &hex!("5af43d5f5f3e5f3d91602a57fd5bf3"),
            ProxyPattern::Minimal,
        ),
    ];
    FORMS.iter().find_map(|(before, after, pattern)| {
        let address = code.strip_prefix(*before)?.strip_suffix(*after)?;
        Some((*pattern, Address::try_from(address).ok()?))
    })
}

/// A slot value as the address it holds, or `None` when it is zero or has
/// bits no address has.
pub(crate) fn as_address(value: U256) -> Option<Address> {
    (!value.is_zero() && (value >> 160_usize).is_zero())
        .then(|| Address::from_word(B256::from(value)))
}

/// The slot a beacon keeps its implementation in, from the layout the
/// compiler emitted for the beacon's own code. It has to be the only address
/// with that name.
pub(crate) fn beacon_slot(layout: &Value) -> Option<U256> {
    let mut named = layout["storage"].as_array()?.iter().filter(|entry| {
        let label = entry["label"].as_str().unwrap_or_default();
        let ty = entry["type"].as_str().unwrap_or_default();
        label.trim_start_matches('_') == "implementation"
            && (ty == "t_address" || ty.starts_with("t_contract("))
            && entry["offset"] == 0
    });
    let slot = named.next()?["slot"].as_str()?.parse().ok()?;
    named.next().is_none().then_some(slot)
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{address, keccak256};
    use serde_json::json;

    use super::*;

    #[test]
    fn the_zeppelinos_slot_is_the_hash_of_its_name() {
        assert_eq!(keccak256("org.zeppelinos.proxy.implementation"), ZEPPELINOS);
    }

    /// The example code of EIP-1167, and the designator form of EIP-7702.
    #[test]
    fn an_address_in_the_code_is_read_only_from_the_exact_forms() {
        let target = address!("bebebebebebebebebebebebebebebebebebebebe");
        let minimal = hex!(
            "363d3d373d3d3d363d73bebebebebebebebebebebebebebebebebebebebe5af43d82803e903d91602b57fd5bf3"
        );
        assert_eq!(in_code(&minimal), Some((ProxyPattern::Minimal, target)));
        assert_eq!(in_code(&minimal[..44]), None);
        assert_eq!(in_code(&[&minimal[..], &[0]].concat()), None);

        let delegation = hex!("ef0100bebebebebebebebebebebebebebebebebebebebe");
        assert_eq!(
            in_code(&delegation),
            Some((ProxyPattern::Delegation, target))
        );
        assert_eq!(in_code(&delegation[..22]), None);
        assert_eq!(in_code(&[]), None);
    }

    /// Two entries that could both be it, or a type that holds more than an
    /// address, leave the beacon unresolved.
    #[test]
    fn a_beacon_slot_is_taken_only_when_one_entry_can_be_it() {
        let entry = |label: &str, slot: &str, ty: &str| json!({ "label": label, "slot": slot, "offset": 0, "type": ty });
        let layout = |entries: Vec<Value>| json!({ "storage": entries });
        let owner = entry("_owner", "0", "t_address");
        let implementation = entry("_implementation", "1", "t_address");
        assert_eq!(
            beacon_slot(&layout(vec![owner.clone(), implementation.clone()])),
            Some(U256::from(1))
        );
        assert_eq!(beacon_slot(&layout(vec![owner])), None);
        assert_eq!(
            beacon_slot(&layout(vec![
                implementation,
                entry("implementation", "2", "t_address")
            ])),
            None
        );
        assert_eq!(
            beacon_slot(&layout(vec![entry("implementation", "2", "t_uint256")])),
            None
        );
    }
}
