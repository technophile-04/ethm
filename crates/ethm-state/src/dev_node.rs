//! Which nodes are simulators on a developer's machine.
//!
//! This owns the list of them. What their word is taken for, and when, is
//! [`State`](crate::State)'s rule, see ADR 0014.

/// Whether a client that calls itself this is a local simulator of a chain.
/// Only the first word counts, up to a slash or a space: the rest of the name
/// of a real client can say anything.
pub(crate) fn is_dev_node(client: &str) -> bool {
    let product = client.split(['/', ' ']).next().unwrap_or_default();
    // Hardhat is `HardhatNetwork/2.22.2/...`.
    ["anvil", "hardhat", "hardhatnetwork", "ganache"]
        .iter()
        .any(|name| product.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_product_of_a_client_makes_it_a_dev_node() {
        for client in [
            "anvil/v1.11.0",
            "Anvil/v1.5.1",
            "HardhatNetwork/2.22.2/@nomicfoundation/edr/0.3.5",
            "hardhat",
            "Ganache/v7.9.1/EthereumJS TestRPC/v7.9.1/ethereum-js",
        ] {
            assert!(is_dev_node(client), "{client}");
        }
        for client in [
            "",
            "Geth/v1.17.0-stable/linux-amd64/go1.25",
            "reth/v2.0.0/x86_64-unknown-linux-gnu",
            "Geth/anvil/v1.17.0",
            "Geth/v1.17.0 anvil/v1.11.0",
            "anvilized/v1.0.0",
            "not-anvil/v1.0.0",
            " anvil/v1.11.0",
            "Nethermind/v1.36.0/hardhat",
        ] {
            assert!(!is_dev_node(client), "{client}");
        }
    }
}
