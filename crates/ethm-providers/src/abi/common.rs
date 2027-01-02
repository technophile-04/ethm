//! The signatures that are seen most, so that nobody has to wait for a database
//! to name a transfer.
//!
//! They are names like those of a signature database and earn no more: another
//! function can hash to the same four bytes.

use std::{collections::BTreeMap, sync::OnceLock};

use alloy_primitives::{FixedBytes, keccak256};

use super::Selector;

/// The signature that a selector most often is of.
pub(super) fn signature(selector: Selector) -> Option<&'static str> {
    static ALL: OnceLock<BTreeMap<Selector, &'static str>> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        let lines = include_str!("common.txt").lines();
        let signatures = lines.filter(|it| !it.is_empty() && !it.starts_with('#'));
        let both = signatures.flat_map(|it| {
            let hash = keccak256(it);
            let function = Selector::Function(FixedBytes::from_slice(&hash[..4]));
            [(function, it), (Selector::Event(hash), it)]
        });
        both.collect()
    });
    all.get(&selector).copied()
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{B256, b256, fixed_bytes};

    use super::*;

    /// By the selectors of the standards, and not by how this hashes.
    #[test]
    fn the_functions_and_events_of_the_standards_are_known() {
        for (selector, expected) in [
            (fixed_bytes!("a9059cbb"), "transfer(address,uint256)"),
            (fixed_bytes!("095ea7b3"), "approve(address,uint256)"),
            (fixed_bytes!("ac9650d8"), "multicall(bytes[])"),
            (fixed_bytes!("3593564c"), "execute(bytes,bytes[],uint256)"),
            (fixed_bytes!("08c379a0"), "Error(string)"),
        ] {
            let found = signature(Selector::Function(selector));
            assert_eq!(found, Some(expected));
        }
        let transfer = b256!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");
        assert_eq!(
            signature(Selector::Event(transfer)),
            Some("Transfer(address,address,uint256)")
        );
        assert_eq!(signature(Selector::Event(B256::ZERO)), None);
    }
}
