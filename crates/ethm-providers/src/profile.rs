//! A chain as data: whom to ask about it, and what holds there.

use std::{borrow::Cow, fmt, path::Path, str::FromStr, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{
    cache::ToldCache,
    chain_rpc::{ChainRpc, LiveRpc},
    endpoint::public_name,
    failure::RpcFailure,
    replay::{RecordingError, ReplayRpc},
    rpc::Rpc,
};

/// How the URL of a recording starts.
const FIXTURE: &str = "fixture:";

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
    /// Nodes that keep all state and that anyone may ask, the first one first.
    /// They are for what the node above does not have any more, and nobody asks
    /// them when a node was named (ADR 0020).
    pub archive_rpc_urls: &'static [&'static str],
    /// A beacon node, on chains that have a beacon chain.
    pub beacon_url: Option<&'static str>,
    /// The time from which its headers commit to a Change List.
    pub fork_time: Option<u64>,
    /// How its transactions run.
    pub rules: EvmRules,
    /// What its own coin is called. None when nobody said.
    pub coin: Option<&'static str>,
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
    archive_rpc_urls: &[
        "https://eth.drpc.org",
        "https://rpc.mevblocker.io",
        // It counts what a call costs, and refuses most of them.
        "https://eth-mainnet.public.blastapi.io",
    ],
    beacon_url: Some("https://ethereum-beacon-api.publicnode.com"),
    // Gloas at epoch 505,600: 26 January 2027, 14:40:23 UTC.
    fork_time: Some(1_800_974_423),
    rules: EvmRules::Ethereum,
    coin: Some("ETH"),
};

/// The Sepolia testnet.
pub static SEPOLIA: ChainProfile = ChainProfile {
    chain_id: 11_155_111,
    name: Cow::Borrowed("sepolia"),
    rpc_url: Some("https://ethereum-sepolia-rpc.publicnode.com"),
    archive_rpc_urls: &[],
    beacon_url: Some("https://ethereum-sepolia-beacon-api.publicnode.com"),
    // The first header with a commitment is block 11,856,337.
    fork_time: Some(1_791_294_816),
    rules: EvmRules::Ethereum,
    coin: Some("ETH"),
};

/// The Hoodi testnet.
pub static HOODI: ChainProfile = ChainProfile {
    chain_id: 560_048,
    name: Cow::Borrowed("hoodi"),
    rpc_url: Some("https://ethereum-hoodi-rpc.publicnode.com"),
    archive_rpc_urls: &[],
    beacon_url: Some("https://ethereum-hoodi-beacon-api.publicnode.com"),
    // The first header with a commitment is block 4,219,717.
    fork_time: Some(1_797_361_944),
    rules: EvmRules::Ethereum,
    coin: Some("ETH"),
};

/// A chain that another one settles. It has no beacon chain of its own.
const fn settled(
    chain_id: u64,
    name: &'static str,
    rpc_url: &'static str,
    archive_rpc_urls: &'static [&'static str],
    rules: EvmRules,
) -> ChainProfile {
    ChainProfile {
        chain_id,
        name: Cow::Borrowed(name),
        rpc_url: Some(rpc_url),
        archive_rpc_urls,
        beacon_url: None,
        fork_time: None,
        rules,
        coin: Some("ETH"),
    }
}

static BASE: ChainProfile = settled(
    8453,
    "base",
    "https://base-rpc.publicnode.com",
    &[
        "https://mainnet.base.org",
        "https://base.drpc.org",
        "https://base-mainnet.public.blastapi.io",
    ],
    EvmRules::OpStack,
);
static ARBITRUM: ChainProfile = settled(
    42161,
    "arbitrum",
    "https://arbitrum-one-rpc.publicnode.com",
    &[],
    EvmRules::Arbitrum,
);
static OPTIMISM: ChainProfile = settled(
    10,
    "optimism",
    "https://optimism-rpc.publicnode.com",
    &["https://optimism.drpc.org", "https://mainnet.optimism.io"],
    EvmRules::OpStack,
);
/// Anvil and Hardhat, with the id both have when they fork nothing.
static LOCAL: ChainProfile = ChainProfile {
    chain_id: 31337,
    name: Cow::Borrowed("local"),
    rpc_url: Some("http://127.0.0.1:8545"),
    archive_rpc_urls: &[],
    beacon_url: None,
    fork_time: None,
    rules: EvmRules::Ethereum,
    coin: Some("ETH"),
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
            archive_rpc_urls: &[],
            beacon_url: None,
            fork_time: None,
            rules: EvmRules::Unknown,
            coin: None,
        })
    }
}

/// A chain by its id. It is written and read by its name, so a file that has
/// the name of a chain has it still.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct ChainId(pub u64);

impl ChainId {
    /// Its profile.
    pub fn profile(self) -> ChainProfile {
        ChainProfile::of(self.0)
    }

    /// Whether it is the chain of Anvil and Hardhat. Each of those is another
    /// chain, so nobody elsewhere can know a contract on it, and nobody is
    /// asked.
    pub fn is_of_a_developer(self) -> bool {
        self.0 == LOCAL.chain_id
    }
}

impl fmt::Display for ChainId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.profile().name)
    }
}

impl From<ChainId> for String {
    fn from(chain: ChainId) -> Self {
        chain.to_string()
    }
}

impl TryFrom<String> for ChainId {
    type Error = ChainError;

    fn try_from(name: String) -> Result<Self, ChainError> {
        name.parse()
    }
}

/// Reads the name of a profile, a chain id, or the name of a chain that has
/// only an id.
impl FromStr for ChainId {
    type Err = ChainError;

    fn from_str(name: &str) -> Result<Self, ChainError> {
        if let Ok(chain_id) = name.strip_prefix("chain-").unwrap_or(name).parse() {
            return Ok(Self(chain_id));
        }
        let known = ChainProfile::built_in();
        let known = known.into_iter().find(|it| it.name == name);
        known
            .map(|it| Self(it.chain_id))
            .ok_or_else(|| ChainError::Unknown(name.into()))
    }
}

/// Which node to ask, and which chain it has to be on.
///
/// `--rpc` goes before `ETHM_RPC_<CHAIN>`, that one before `ETH_RPC_URL`, and
/// a profile's own node comes last. In place of a URL there can be
/// `fixture:<file>`, a [`Recording`](crate::Recording) that answers for a node.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Expected {
    /// The node is this chain's own, so it is not asked.
    Known(ChainId),
    /// Somebody named the node and the chain.
    Named(ChainId),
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
    /// A recording that cannot be read.
    #[error(transparent)]
    Recording(#[from] Arc<RecordingError>),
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
        chain: Option<ChainId>,
        rpc: Option<&str>,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ChainError> {
        let local = ChainId(LOCAL.chain_id);
        let profile = chain.map_or_else(|| MAINNET.clone(), ChainId::profile);
        let own = format!(
            "ETHM_RPC_{}",
            profile.name.to_ascii_uppercase().replace('-', "_")
        );
        let given = |name: &str| variable(name).filter(|url| !url.is_empty());
        let url = rpc
            .map(str::to_owned)
            .or_else(|| given(&own))
            .or_else(|| given("ETH_RPC_URL"));
        let is_url = |url: &str| {
            let starts = ["http://", "https://", FIXTURE];
            starts.iter().any(|start| url.starts_with(start))
        };
        let (url, chain) = match (url, chain) {
            (Some(url), _) if !is_url(&url) => return Err(ChainError::Url),
            // Any chain can be forked to this machine.
            (Some(url), Some(chain)) if chain != local => (url, Expected::Named(chain)),
            (Some(url), _) => (url, Expected::Any),
            (None, _) => {
                let url = profile
                    .rpc_url
                    .ok_or(ChainError::NoNode(profile.chain_id))?;
                let known = ChainId(profile.chain_id);
                let chain = match known == local {
                    true => Expected::Any,
                    false => Expected::Known(known),
                };
                (url.into(), chain)
            }
        };
        Ok(Self { url, chain })
    }

    /// The node's URL, which can have a key in it.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Opens the node, and asks it for its chain when nothing else says.
    ///
    /// The archives of the chain stand behind its own node, and behind no other:
    /// who named a node said who may learn of the question.
    pub fn open(&self, cache: Option<ToldCache>) -> Result<(ChainProfile, Rpc), ChainError> {
        if let Some(recording) = self.recording()? {
            return self.open_over(recording, None);
        }
        let (profile, rpc) = self.open_over(Arc::new(LiveRpc::new(&self.url)), cache)?;
        let archives = self.archives().iter();
        let archives = archives.map(|url| Arc::new(LiveRpc::archive(url)) as Arc<dyn ChainRpc>);
        let rpc = rpc.with_archives(archives.collect());
        Ok((profile, rpc))
    }

    /// The nodes that may be asked for what this one does not have any more.
    /// There are none for a node that somebody named.
    pub fn archives(&self) -> &'static [&'static str] {
        match self.chain {
            Expected::Known(chain) => {
                let mut known = ChainProfile::built_in().into_iter();
                let profile = known.find(|it| it.chain_id == chain.0);
                profile.map_or(&[], |it| it.archive_rpc_urls)
            }
            Expected::Named(_) | Expected::Any => &[],
        }
    }

    /// The recording it names, when it names one.
    pub fn recording(&self) -> Result<Option<Arc<ReplayRpc>>, ChainError> {
        let Some(file) = self.url.strip_prefix(FIXTURE) else {
            return Ok(None);
        };
        let replay = ReplayRpc::open(Path::new(file)).map_err(Arc::new)?;
        Ok(Some(Arc::new(replay)))
    }

    /// The same with another way to reach the node.
    pub fn open_over(
        &self,
        node: Arc<dyn ChainRpc>,
        cache: Option<ToldCache>,
    ) -> Result<(ChainProfile, Rpc), ChainError> {
        let rpc = Rpc::new(node, cache);
        let chain = match self.chain {
            Expected::Known(chain) => chain,
            Expected::Any => ChainId(rpc.chain_id()?),
            Expected::Named(expected) => {
                let found = rpc.chain_id()?;
                if found != expected.0 {
                    return Err(ChainError::Other {
                        node: rpc.node(),
                        found,
                        expected: expected.to_string(),
                        expected_id: expected.0,
                    });
                }
                expected
            }
        };
        Ok((chain.profile(), rpc.on_chain(chain.0)))
    }
}
