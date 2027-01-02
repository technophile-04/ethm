//! ENS, through the Universal Resolver on mainnet.
//!
//! The contract finds the resolver of a name or of the nearest name above it
//! that has one ([ENSIP-10](https://docs.ens.domains/ensip/10)), in either
//! version of the registry, and calls it. So one call is enough, and a change
//! in how ENS keeps names is a change behind that address.

use std::sync::Arc;

use alloy_primitives::{Address, B256, Bytes, address, keccak256};
use alloy_sol_types::{SolCall, SolError, SolValue, sol};

use super::{NameProvider, Resolution, Resolved, ResolvedBy, ccip};
use crate::{
    ProviderError,
    answers::{BlockRef, Pinned},
    rpc::{Called, ContractCall, Rpc},
    web::{LiveWeb, Web},
};

/// The Universal Resolver.
pub const UNIVERSAL_RESOLVER: Address = address!("eEeEEEeE14D718C2B47D9923Deab1335E144EeEe");

/// The number of ETH in [SLIP-44](https://github.com/satoshilabs/slips/blob/master/slip-0044.md).
const ETH: u64 = 60;

sol! {
    function addr(bytes32 node) returns (address);
    function resolve(bytes name, bytes data) returns (bytes result, address resolver);
    function reverse(bytes lookupAddress, uint256 coinType)
        returns (string primary, address resolver, address reverseResolver);

    error ResolverNotFound(bytes name);
    error ResolverNotContract(bytes name, address resolver);
    error UnsupportedResolverProfile(bytes4 selector);
    error ResolverError(bytes errorData);
    error ReverseAddressMismatch(string primary, bytes primaryAddress);
    error HttpError(uint16 status, string message);
}

/// ENS as a node on mainnet sees it.
pub struct EnsUniversal {
    rpc: Arc<Rpc>,
    web: Arc<dyn Web>,
}

impl EnsUniversal {
    /// Asks `rpc`, which has to be on mainnet. That is where ENS is, whatever
    /// chain the question is about. No archive behind it is asked, for the
    /// answer to a name has no place to say so.
    pub fn new(rpc: Arc<Rpc>) -> Self {
        Self::over(rpc, Arc::new(LiveWeb))
    }

    /// The same with its gateways asked over `web`.
    pub fn over(rpc: Arc<Rpc>, web: Arc<dyn Web>) -> Self {
        let rpc = Arc::new(rpc.alone());
        Self { rpc, web }
    }

    /// One block for all steps of a lookup.
    fn pin(&self, at: BlockRef) -> Result<Pinned, ProviderError> {
        Ok(self.rpc.pin(at)?)
    }

    fn odd(&self, problem: &str) -> ProviderError {
        ProviderError::Odd {
            provider: self.name().into(),
            problem: problem.into(),
        }
    }

    /// Why a name has no address, when that is what a revert says.
    fn nothing(&self, reverted: &Bytes) -> Result<&'static str, ProviderError> {
        let selector: [u8; 4] = reverted
            .get(..4)
            .and_then(|it| it.try_into().ok())
            .unwrap_or_default();
        match selector {
            ResolverNotFound::SELECTOR => Ok("no resolver is set for it or for a name above it"),
            ResolverNotContract::SELECTOR => Ok("the resolver that is set for it has no code"),
            UnsupportedResolverProfile::SELECTOR => Ok("its resolver keeps no addresses"),
            ResolverError::SELECTOR => Ok("its resolver refused to answer"),
            HttpError::SELECTOR => Err(self.odd("a gateway gave no answer to it")),
            _ => Err(self.odd("the Universal Resolver reverted in a way that is not known")),
        }
    }
}

impl NameProvider for EnsUniversal {
    fn name(&self) -> &str {
        "ENS"
    }

    fn resolve(&self, name: &str, at: BlockRef) -> Result<Resolution, ProviderError> {
        let name = normalized(name).map_err(|why| self.odd(why))?;
        let at = self.pin(at)?;
        let call = resolveCall {
            data: addrCall {
                node: namehash(&name),
            }
            .abi_encode()
            .into(),
            name: dns_encoded(&name).into(),
        };
        let call = ContractCall::new(UNIVERSAL_RESOLVER, call.abi_encode());
        let called = self.rpc.call(&call, at)?;
        let followed = ccip::follow(&self.rpc, &*self.web, UNIVERSAL_RESOLVER, called, at)?;
        let returned = match followed.called {
            Called::Returned(returned) => returned,
            Called::Reverted(why) => return self.nothing(&why).map(Resolution::Nothing),
        };
        if returned.is_empty() {
            return Err(self.odd("there is no Universal Resolver at that block of that chain"));
        }
        let answer = resolveCall::abi_decode_returns(&returned)
            .map_err(|_| self.odd("the Universal Resolver gave no answer that is one"))?;
        let address = Address::abi_decode(&answer.result).unwrap_or_default();
        if address.is_zero() {
            return Ok(Resolution::Nothing("its resolver has no address for it"));
        }
        Ok(Resolution::Found(Resolved {
            name,
            address,
            by: ResolvedBy::Ens {
                resolver: answer.resolver,
                gateways: followed.gateways,
            },
        }))
    }

    /// A name is given only when it resolves to the address it is asked of,
    /// which the contract checks: anyone can claim any name for an address of
    /// their own.
    fn reverse(
        &self,
        addresses: &[Address],
        at: BlockRef,
    ) -> Result<Vec<Option<String>>, ProviderError> {
        if addresses.is_empty() {
            return Ok(Vec::new());
        }
        let at = self.pin(at)?;
        let call = |address: &Address| {
            let call = reverseCall {
                lookupAddress: Bytes::copy_from_slice(address.as_slice()),
                coinType: alloy_primitives::U256::from(ETH),
            };
            ContractCall::new(UNIVERSAL_RESOLVER, call.abi_encode())
        };
        let calls: Vec<ContractCall> = addresses.iter().map(call).collect();
        let mut names = Vec::with_capacity(addresses.len());
        for called in self.rpc.call_batch(&calls, at) {
            // A gateway that is down takes its own name and no other.
            let followed =
                ccip::follow(&self.rpc, &*self.web, UNIVERSAL_RESOLVER, called?, at).ok();
            let returned = followed.and_then(|followed| match followed.called {
                Called::Returned(returned) => reverseCall::abi_decode_returns(&returned).ok(),
                Called::Reverted(_) => None,
            });
            let name = returned.map(|it| it.primary);
            // One that is written in another way than it is looked up can be
            // made to look like somebody else's.
            names.push(name.filter(|name| normalized(name).as_ref() == Ok(name)));
        }
        Ok(names)
    }
}

/// A name as it is hashed: [ENSIP-15](https://docs.ens.domains/ensip/15) for
/// names in ASCII. The rules for other scripts and for emoji are tables of a
/// few hundred KB. Such a name is refused, since a wrong hash is another name.
fn normalized(name: &str) -> Result<String, &'static str> {
    if !name.is_ascii() {
        return Err("only names in ASCII can be looked up here");
    }
    let name = name.to_ascii_lowercase();
    let is_label = |label: &str| {
        let rest = label.trim_start_matches('_');
        let is_ours = |it: u8| it.is_ascii_alphanumeric() || it == b'-' || it == b'$';
        !label.is_empty()
            && label.len() <= 255
            && rest.bytes().all(is_ours)
            && label.get(2..4) != Some("--")
    };
    if name.split('.').all(is_label) {
        Ok(name)
    } else {
        Err("it is not a valid name")
    }
}

/// The hash of a name by [ENSIP-1](https://docs.ens.domains/ensip/1).
fn namehash(name: &str) -> B256 {
    name.rsplit('.').fold(B256::ZERO, |node, label| {
        keccak256([node, keccak256(label)].concat())
    })
}

/// A name as DNS sends it: each label after its length, and a zero.
fn dns_encoded(name: &str) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(name.len() + 2);
    for label in name.split('.') {
        encoded.push(label.len() as u8);
        encoded.extend(label.as_bytes());
    }
    encoded.push(0);
    encoded
}

#[cfg(test)]
mod tests {
    use alloy_primitives::b256;

    use super::*;

    /// The examples of ENSIP-1.
    #[test]
    fn a_name_hashes_as_the_standard_has_it() {
        assert_eq!(
            namehash("eth"),
            b256!("93cdeb708b7545dc668eb9280176169d1c33cfd8ed6f04690a0bcc88a93fc4ae")
        );
        assert_eq!(
            namehash("foo.eth"),
            b256!("de9b09fd7c5f901e23a3f19fecc54828e9c848539801e86591bd9801b019f84f")
        );
        assert_eq!(dns_encoded("foo.eth"), b"\x03foo\x03eth\x00");
    }

    #[test]
    fn a_name_that_could_be_taken_for_another_is_refused() {
        assert_eq!(normalized("Vitalik.ETH").unwrap(), "vitalik.eth");
        assert_eq!(normalized("_dnslink.a-b.eth").unwrap(), "_dnslink.a-b.eth");
        for name in [
            "",
            "eth.",
            ".eth",
            "a..eth",
            "a b.eth",
            "a_b.eth",
            // Punycode of a name in another script.
            "xn--vitalik-8mj.eth",
            // A Cyrillic letter that looks like an `a`.
            "vit\u{430}lik.eth",
        ] {
            assert!(normalized(name).is_err(), "{name}");
        }
    }
}
