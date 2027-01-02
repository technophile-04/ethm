//! Which code an account runs, at a point inside a block.
//!
//! A proxy keeps its storage and borrows its code, so the layout to read it
//! with is its implementation's. That changes with every upgrade, so the
//! question is always asked at the block and index being read, never at the
//! head. Every pattern here is read from proven state or from the code
//! itself. One that is found and cannot be followed is said to be
//! unresolved, and nothing is guessed.

use std::collections::BTreeMap;

use alloy_primitives::{Address, B256, KECCAK256_EMPTY, U256, b256, hex};
use ethm_eip8317::{Erc1967Role, Root};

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

    /// Whether the address is in the code itself. Every other one is looked up
    /// in the storage of whoever runs the code.
    pub fn is_in_code(self) -> bool {
        matches!(self, Self::Minimal | Self::Delegation)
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

/// The rules this build was made with.
const BUILT_IN: &str = include_str!("../rules/delegation.json");

/// Why bytes are not delegation rules.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not delegation rules: {0}")]
pub struct RulesError(String);

/// Proxies that no standard slot tells, known by the hash of their code: each
/// with the slot that holds the address of the code they run.
///
/// The standards are not in here. They hold for any code, so they are part of
/// the program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegationRules(BTreeMap<B256, (ProxyPattern, U256)>);

impl Default for DelegationRules {
    fn default() -> Self {
        Self::parse(BUILT_IN.as_bytes()).expect("a test reads the file in the program")
    }
}

impl DelegationRules {
    /// The file with the rules of this build.
    pub fn built_in() -> &'static [u8] {
        BUILT_IN.as_bytes()
    }

    /// Reads a rule file. A pattern this build does not know is refused: a
    /// proxy that is followed the wrong way gives wrong names.
    pub fn parse(json: &[u8]) -> Result<Self, RulesError> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            delegation: u64,
            rules: Vec<Rule>,
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Rule {
            pattern: ProxyPattern,
            #[serde(default, rename = "about")]
            _about: String,
            slot: U256,
            code_hashes: Vec<B256>,
        }
        let file: File =
            serde_json::from_slice(json).map_err(|error| RulesError(error.to_string()))?;
        if file.delegation != 1 {
            return Err(RulesError(format!(
                "`delegation` must be 1, found {}",
                file.delegation
            )));
        }
        let mut rules = BTreeMap::new();
        for rule in file.rules {
            if rule.pattern != ProxyPattern::Safe {
                return Err(RulesError(format!(
                    "`{}` is not told by a code hash",
                    rule.pattern.name()
                )));
            }
            for code_hash in rule.code_hashes {
                let known = rules.insert(code_hash, (rule.pattern, rule.slot));
                if known.is_some_and(|known| known != (rule.pattern, rule.slot)) {
                    return Err(RulesError(format!("{code_hash} is in two rules")));
                }
            }
        }
        Ok(Self(rules))
    }

    /// The slots that can say whose code runs behind code with this hash, in
    /// the order they are looked at.
    pub fn pointers(&self, code_hash: B256) -> Vec<(ProxyPattern, U256)> {
        proxy_slots()
            .into_iter()
            .chain(self.of(code_hash))
            .collect()
    }

    /// How the code with this hash names the code it runs, and the slot.
    fn of(&self, code_hash: B256) -> Option<(ProxyPattern, U256)> {
        self.0.get(&code_hash).copied()
    }

    /// Every slot in the rules. With the standards' own these are all slots
    /// that can say whose code runs.
    pub fn slots(&self) -> impl Iterator<Item = U256> {
        self.0.values().map(|(_, slot)| *slot)
    }
}

/// Whose code runs, by the values of the slots of
/// [`DelegationRules::pointers`]. The first with an address in it decides.
pub fn pointed(
    pointers: &[(ProxyPattern, U256)],
    values: &[U256],
) -> Option<(ProxyPattern, Address)> {
    pointers
        .iter()
        .zip(values)
        .find_map(|((pattern, _), value)| Some((*pattern, as_address(*value)?)))
}

/// The slots of the standards.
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

/// The address in the code itself: an EIP-7702 designator or a minimal
/// proxy, in the EIP-1167 form or the shorter one with `PUSH0`.
pub fn in_code(code: &[u8]) -> Option<(ProxyPattern, Address)> {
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

#[cfg(test)]
mod tests {
    use alloy_primitives::{address, keccak256};

    use super::*;

    #[test]
    fn the_zeppelinos_slot_is_the_hash_of_its_name() {
        assert_eq!(keccak256("org.zeppelinos.proxy.implementation"), ZEPPELINOS);
    }

    /// The code of a proxy that Safe's factory 1.4.1 made, and code that is
    /// in no rule.
    #[test]
    fn a_rule_file_says_which_slot_names_the_code() {
        let safe = b256!("d7d408ebcd99b2b70be43e20253d6d92a8ea8fab29bd3be7f55b10032331fb4c");
        let rules = DelegationRules::default();
        assert_eq!(rules.of(safe), Some((ProxyPattern::Safe, U256::ZERO)));
        assert_eq!(rules.of(KECCAK256_EMPTY), None);

        let file = |pattern: &str, slot: &str| {
            format!(
                r#"{{"delegation":1,"rules":[
                    {{"pattern":"safe","slot":"0x0","code_hashes":["{safe}"]}},
                    {{"pattern":"{pattern}","slot":"{slot}","code_hashes":["{safe}"]}}]}}"#
            )
        };
        assert!(DelegationRules::parse(file("safe", "0x0").as_bytes()).is_ok());
        for (pattern, slot) in [("safe", "0x1"), ("beacon", "0x0"), ("diamond", "0x0")] {
            let read = DelegationRules::parse(file(pattern, slot).as_bytes());
            assert!(read.is_err(), "{pattern} {slot}");
        }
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
}
