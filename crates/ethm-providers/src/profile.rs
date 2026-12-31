//! A chain as data: whom to ask about it, and what holds there.

use std::{borrow::Cow, fmt, sync::Arc};

use crate::{
    cache::ToldCache,
    chain_rpc::{ChainRpc, LiveRpc},
    endpoint::public_name,
    failure::RpcFailure,
    rpc::Rpc,
};

/// A chain. Its id is what it is known by, and the rest may be unknown.
///
/// Nothing in it decides a grade or a check, see ADR 0016.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainProfile {
    /// The chain id.
    pub chain_id: u64,
    /// The name it is asked for by.
    pub name: Cow<'static, str>,
    /// A node that anyone may ask. None when nobody is known.
    pub rpc_url: Option<&'static str>,
    /// A beacon node, on chains that have a beacon chain.
    pub beacon_url: Option<&'static str>,
    /// The time from which its headers commit to a Change List.
    pub fork_time: Option<u64>,
    /// How its transactions run.
    pub rules: EvmRules,
}

/// Whose rules the transactions of a chain run by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvmRules {
    /// Those of Ethereum.
    Ethereum,
    /// Those of the OP Stack, which charges for data and has deposits.
    OpStack,
    /// Those of Arbitrum, which counts gas in its own way.
    Arbitrum,
    /// Nobody said.
    Unknown,
}

/// Ethereum mainnet.
pub static MAINNET: ChainProfile = ChainProfile {
    chain_id: 1,
    name: Cow::Borrowed("mainnet"),
    rpc_url: Some("https://ethereum-rpc.publicnode.com"),
    beacon_url: Some("https://ethereum-beacon-api.publicnode.com"),
    // Gloas at epoch 505,600: 26 January 2027, 14:40:23 UTC.
    fork_time: Some(1_800_974_423),
    rules: EvmRules::Ethereum,
};

/// The Sepolia testnet.
pub static SEPOLIA: ChainProfile = ChainProfile {
    chain_id: 11_155_111,
    name: Cow::Borrowed("sepolia"),
    rpc_url: Some("https://ethereum-sepolia-rpc.publicnode.com"),
    beacon_url: Some("https://ethereum-sepolia-beacon-api.publicnode.com"),
    // The first header with a commitment is block 11,856,337.
    fork_time: Some(1_791_294_816),
    rules: EvmRules::Ethereum,
};

/// The Hoodi testnet.
pub static HOODI: ChainProfile = ChainProfile {
    chain_id: 560_048,
    name: Cow::Borrowed("hoodi"),
    rpc_url: Some("https://ethereum-hoodi-rpc.publicnode.com"),
    beacon_url: Some("https://ethereum-hoodi-beacon-api.publicnode.com"),
    // The first header with a commitment is block 4,219,717.
    fork_time: Some(1_797_361_944),
    rules: EvmRules::Ethereum,
};

/// A chain that another one settles. It has no beacon chain of its own.
const fn settled(
    chain_id: u64,
    name: &'static str,
    rpc_url: &'static str,
    rules: EvmRules,
) -> ChainProfile {
    ChainProfile {
        chain_id,
        name: Cow::Borrowed(name),
        rpc_url: Some(rpc_url),
        beacon_url: None,
        fork_time: None,
        rules,
    }
}

static BASE: ChainProfile = settled(
    8453,
    "base",
    "https://base-rpc.publicnode.com",
    EvmRules::OpStack,
);
static ARBITRUM: ChainProfile = settled(
    42161,
    "arbitrum",
    "https://arbitrum-one-rpc.publicnode.com",
    EvmRules::Arbitrum,
);
static OPTIMISM: ChainProfile = settled(
    10,
    "optimism",
    "https://optimism-rpc.publicnode.com",
    EvmRules::OpStack,
);
/// Anvil and Hardhat, with the id both have when they fork nothing.
static LOCAL: ChainProfile = ChainProfile {
    chain_id: 31337,
    name: Cow::Borrowed("local"),
    rpc_url: Some("http://127.0.0.1:8545"),
    beacon_url: None,
    fork_time: None,
    rules: EvmRules::Ethereum,
};

impl ChainProfile {
    /// The profiles that are built in, mainnet first.
    pub fn built_in() -> [&'static Self; 7] {
        [
            &MAINNET, &BASE, &ARBITRUM, &OPTIMISM, &SEPOLIA, &HOODI, &LOCAL,
        ]
    }

    /// The profile of a chain id, or one that has the id and nothing else.
    pub fn of(chain_id: u64) -> Self {
        let known = Self::built_in()
            .into_iter()
            .find(|it| it.chain_id == chain_id);
        known.cloned().unwrap_or_else(|| Self {
            chain_id,
            name: Cow::Owned(format!("chain-{chain_id}")),
            rpc_url: None,
            beacon_url: None,
            fork_time: None,
            rules: EvmRules::Unknown,
        })
    }
}

/// Which node to ask, and which chain it has to be on.
///
/// `--rpc` goes before `ETHM_RPC_<CHAIN>`, that one before `ETH_RPC_URL`, and
/// a profile's own node comes last.
#[derive(Clone, PartialEq, Eq)]
pub struct NodeChoice {
    url: String,
    chain: Expected,
}

/// Without what may be a key in the URL.
impl fmt::Debug for NodeChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeChoice")
            .field("url", &public_name(&self.url))
            .field("chain", &self.chain)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Expected {
    /// The node is this chain's own, so it is not asked.
    Known(ChainProfile),
    /// Somebody named the node and the chain.
    Named(ChainProfile),
    /// Whichever it says.
    Any,
}

/// Why no node was chosen or none could be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChainError {
    /// A name that no profile has.
    #[error(
        "no chain is called {0:?}: name one of mainnet, base, arbitrum, optimism, sepolia, hoodi, local, or a chain id with --rpc <url>"
    )]
    Unknown(String),
    /// A chain id with no node.
    #[error("no node is known for chain {0}: name one with --rpc <url>")]
    NoNode(u64),
    /// A URL that is none. It is not printed: the rest of it may be a key.
    #[error("a node is an http:// or https:// URL")]
    Url,
    /// A node on another chain than was asked for.
    #[error("{node} is on chain {found}, and {expected} is chain {expected_id}")]
    Other {
        /// The node's scheme and host.
        node: String,
        /// The chain it is on.
        found: u64,
        /// The name of the one that was asked for.
        expected: String,
        /// Its id.
        expected_id: u64,
    },
    /// The node did not say which chain it is on.
    #[error(transparent)]
    Node(#[from] RpcFailure),
}

impl NodeChoice {
    /// Chooses by the chain that was named, the node that was named, and what
    /// `variable` gives for the name of an environment variable. No other
    /// variable is ever asked for: a built-in provider has no key.
    pub fn new(
        chain: Option<&str>,
        rpc: Option<&str>,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ChainError> {
        let named = chain.map(named).transpose()?;
        let profile = named.clone().unwrap_or_else(|| MAINNET.clone());
        let own = format!(
            "ETHM_RPC_{}",
            profile.name.to_ascii_uppercase().replace('-', "_")
        );
        let given = |name: &str| variable(name).filter(|url| !url.is_empty());
        let url = rpc
            .map(str::to_owned)
            .or_else(|| given(&own))
            .or_else(|| given("ETH_RPC_URL"));
        let is_url = |url: &str| url.starts_with("http://") || url.starts_with("https://");
        match (url, named) {
            (Some(url), _) if !is_url(&url) => Err(ChainError::Url),
            // Any chain can be forked to this machine.
            (Some(url), Some(named)) if named == LOCAL => Ok(Self {
                url,
                chain: Expected::Any,
            }),
            (Some(url), Some(named)) => Ok(Self {
                url,
                chain: Expected::Named(named),
            }),
            (Some(url), None) => Ok(Self {
                url,
                chain: Expected::Any,
            }),
            (None, _) => {
                let url = profile
                    .rpc_url
                    .ok_or(ChainError::NoNode(profile.chain_id))?;
                Ok(Self {
                    url: url.into(),
                    chain: match profile == LOCAL {
                        true => Expected::Any,
                        false => Expected::Known(profile),
                    },
                })
            }
        }
    }

    /// The node's URL, which can have a key in it.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Opens the node, and asks it for its chain when nothing else says.
    pub fn open(&self, cache: Option<ToldCache>) -> Result<(ChainProfile, Rpc), ChainError> {
        self.open_over(Arc::new(LiveRpc::new(&self.url)), cache)
    }

    /// The same with another way to reach the node.
    pub fn open_over(
        &self,
        node: Arc<dyn ChainRpc>,
        cache: Option<ToldCache>,
    ) -> Result<(ChainProfile, Rpc), ChainError> {
        let rpc = Rpc::new(node, cache);
        let profile = match &self.chain {
            Expected::Known(profile) => profile.clone(),
            Expected::Any => ChainProfile::of(rpc.chain_id()?),
            Expected::Named(expected) => {
                let found = rpc.chain_id()?;
                if found != expected.chain_id {
                    return Err(ChainError::Other {
                        node: rpc.node(),
                        found,
                        expected: expected.name.clone().into(),
                        expected_id: expected.chain_id,
                    });
                }
                expected.clone()
            }
        };
        Ok((profile, rpc))
    }
}

/// The chain of a name or an id.
fn named(chain: &str) -> Result<ChainProfile, ChainError> {
    if let Ok(chain_id) = chain.parse() {
        return Ok(ChainProfile::of(chain_id));
    }
    let known = ChainProfile::built_in();
    let known = known.into_iter().find(|it| it.name == chain);
    known
        .cloned()
        .ok_or_else(|| ChainError::Unknown(chain.into()))
}
