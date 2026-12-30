//! What is different between networks: names, ids, times and endpoints.
//!
//! No constant here decides a grade. The fork time turns a missing Change
//! List commitment into an error, and the rest says whom to ask.

use std::{fmt, str::FromStr};

use alloy_primitives::{B256, FixedBytes, b256};
use ethm_core::Header;

/// A network this build knows.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    /// Ethereum mainnet.
    Mainnet,
    /// The Sepolia testnet.
    Sepolia,
    /// The Hoodi testnet.
    Hoodi,
}

/// The constants of one network.
#[derive(Clone, Copy, Debug)]
pub struct NetworkConfig {
    /// The chain id.
    pub chain_id: u64,
    /// The time from which every header commits to a Change List. A header
    /// at or after it without the commitment is refused.
    pub fork_time: u64,
    /// When the beacon chain started.
    pub genesis_time: u64,
    /// The root the sync committee's signatures are bound to.
    pub genesis_root: B256,
    /// The first epoch and the version of each consensus fork, from genesis
    /// to Gloas.
    pub forks: [(u64, FixedBytes<4>); 8],
    /// A public node that serves Change Lists.
    pub rpc_url: &'static str,
    /// A public beacon node that serves light client data.
    pub beacon_url: &'static str,
    /// A checkpoint service run by someone else than the beacon node.
    pub checkpoint_url: &'static str,
}

/// A name that is not one of [`Network::ALL`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not one of mainnet, sepolia, hoodi")]
pub struct UnknownNetwork;

impl Network {
    /// Every network, mainnet first.
    pub const ALL: [Self; 3] = [Self::Mainnet, Self::Sepolia, Self::Hoodi];

    /// The network's name, in lower case.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Sepolia => "sepolia",
            Self::Hoodi => "hoodi",
        }
    }

    /// The chain id.
    pub fn chain_id(self) -> u64 {
        self.config().chain_id
    }

    /// Whether a header of this time must commit to a Change List.
    pub fn requires_commitment(self, timestamp: u64) -> bool {
        timestamp >= self.config().fork_time
    }

    /// Whether a header is after the fork and still commits to no Change
    /// List. No block of the network's own chain is like that.
    pub fn misses_commitment(self, header: &Header) -> bool {
        header.change_list_hash().is_none() && self.requires_commitment(header.timestamp())
    }

    /// The network's constants.
    pub fn config(self) -> &'static NetworkConfig {
        match self {
            Self::Mainnet => &MAINNET,
            Self::Sepolia => &SEPOLIA,
            Self::Hoodi => &HOODI,
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Network {
    type Err = UnknownNetwork;

    fn from_str(name: &str) -> Result<Self, UnknownNetwork> {
        Self::ALL
            .into_iter()
            .find(|network| network.name() == name)
            .ok_or(UnknownNetwork)
    }
}

const fn version(bytes: [u8; 4]) -> FixedBytes<4> {
    FixedBytes(bytes)
}

// Fork epochs and versions are from `metadata/config.yaml` of
// eth-clients/{mainnet,sepolia,hoodi}. Each `fork_time` is the genesis time
// plus the Gloas epoch times 384 seconds.

/// Gloas at epoch 505,600: 26 January 2027, 14:40:23 UTC.
const MAINNET: NetworkConfig = NetworkConfig {
    chain_id: 1,
    fork_time: 1_800_974_423,
    genesis_time: 1_606_824_023,
    genesis_root: b256!("4b363db94e286120d76eb905340fdd4e54bfe9f06bf33ff6cf5ad27f511bfe95"),
    forks: [
        (0, version([0, 0, 0, 0])),
        (74_240, version([1, 0, 0, 0])),
        (144_896, version([2, 0, 0, 0])),
        (194_048, version([3, 0, 0, 0])),
        (269_568, version([4, 0, 0, 0])),
        (364_032, version([5, 0, 0, 0])),
        (411_392, version([6, 0, 0, 0])),
        (505_600, version([7, 0, 0, 0])),
    ],
    rpc_url: "https://ethereum-rpc.publicnode.com",
    beacon_url: "https://ethereum-beacon-api.publicnode.com",
    checkpoint_url: "https://mainnet.checkpoint.sigp.io",
};

/// The first header with a commitment is block 11,856,337.
const SEPOLIA: NetworkConfig = NetworkConfig {
    chain_id: 11_155_111,
    fork_time: 1_791_294_816,
    genesis_time: 1_655_733_600,
    genesis_root: b256!("d8ea171f3c94aea21ebc42a1ed61052acf3f9209c00e4efbaaddac09ed9b8078"),
    forks: [
        (0, version([0x90, 0, 0, 0x69])),
        (50, version([0x90, 0, 0, 0x70])),
        (100, version([0x90, 0, 0, 0x71])),
        (56_832, version([0x90, 0, 0, 0x72])),
        (132_608, version([0x90, 0, 0, 0x73])),
        (222_464, version([0x90, 0, 0, 0x74])),
        (272_640, version([0x90, 0, 0, 0x75])),
        (353_024, version([0x90, 0, 0, 0x76])),
    ],
    rpc_url: "https://ethereum-sepolia-rpc.publicnode.com",
    beacon_url: "https://ethereum-sepolia-beacon-api.publicnode.com",
    checkpoint_url: "https://checkpoint-sync.sepolia.ethpandaops.io",
};

/// The first header with a commitment is block 4,219,717.
const HOODI: NetworkConfig = NetworkConfig {
    chain_id: 560_048,
    fork_time: 1_797_361_944,
    genesis_time: 1_742_213_400,
    genesis_root: b256!("212f13fc4df078b6cb7db228f1c8307566dcecf900867401a92023d7ba99cb5f"),
    forks: [
        (0, version([0x10, 0, 0x09, 0x10])),
        (0, version([0x20, 0, 0x09, 0x10])),
        (0, version([0x30, 0, 0x09, 0x10])),
        (0, version([0x40, 0, 0x09, 0x10])),
        (0, version([0x50, 0, 0x09, 0x10])),
        (2_048, version([0x60, 0, 0x09, 0x10])),
        (50_688, version([0x70, 0, 0x09, 0x10])),
        (143_616, version([0x80, 0, 0x09, 0x10])),
    ],
    rpc_url: "https://ethereum-hoodi-rpc.publicnode.com",
    beacon_url: "https://ethereum-hoodi-beacon-api.publicnode.com",
    checkpoint_url: "https://checkpoint-sync.hoodi.ethpandaops.io",
};

#[cfg(test)]
mod tests {
    use super::*;

    /// The dates the consensus specs and the client teams announced, and the
    /// times of the first headers seen with a commitment.
    #[test]
    fn the_fork_time_is_the_gloas_epoch() {
        for network in Network::ALL {
            let config = network.config();
            assert_eq!(
                config.fork_time,
                config.genesis_time + config.forks[7].0 * 384,
                "{network}"
            );
        }
        assert!(!Network::Hoodi.requires_commitment(1_797_361_932));
        assert!(Network::Hoodi.requires_commitment(1_797_361_944));
    }
}
