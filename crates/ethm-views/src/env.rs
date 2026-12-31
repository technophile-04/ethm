//! The block a run believes it is in, and the rules of its fork.

use std::sync::LazyLock;

use alloy_eips::{eip7840::BlobParams, eip7892::BlobScheduleBlobParams};
use alloy_evm::EvmEnv;
use alloy_hardforks::{EthereumChainHardforks, EthereumHardforks};
use ethm_core::{Header, ValueGrade};
use ethm_state::{Network, State};
use revm::primitives::hardfork::SpecId;

use crate::run::ViewError;

/// The environment of one block, from its checked header.
#[derive(Clone, Debug)]
pub struct BlockEnv {
    pub(crate) header: Header,
    pub(crate) evm: EvmEnv<SpecId>,
    grade: ValueGrade,
}

impl BlockEnv {
    /// The environment of the block with this header.
    pub fn of(state: &State, header: &Header) -> Result<Self, ViewError> {
        let trusted = state.is_trusted(header)?;
        Ok(Self::new(state.network(), header, trusted))
    }

    /// The same for a header of which it is known whether it is trusted.
    pub(crate) fn new(network: Network, header: &Header, trusted: bool) -> Self {
        let forks = forks(network);
        let blobs = blobs(forks, header.timestamp());
        let mut evm =
            EvmEnv::for_eth_block(header.fields(), forks, network.chain_id(), Some(blobs));
        // The cap is for transactions. A run here has its own.
        evm.cfg_env.tx_gas_limit_cap = Some(u64::MAX);
        Self {
            header: header.clone(),
            evm,
            grade: if trusted {
                ValueGrade::Chain
            } else {
                ValueGrade::Unverified
            },
        }
    }

    /// What stands behind the block's own facts.
    pub fn grade(&self) -> ValueGrade {
        self.grade
    }

    /// Whether both blocks run code by the same rules. A fork can change
    /// what code does that reads nothing of the block.
    pub fn same_rules(&self, other: &Self) -> bool {
        self.evm.cfg_env == other.evm.cfg_env
    }
}

/// When each fork of a network was. It is a long table, and it is asked for
/// every block that a View is followed over.
fn forks(network: Network) -> &'static EthereumChainHardforks {
    static MAINNET: LazyLock<EthereumChainHardforks> =
        LazyLock::new(EthereumChainHardforks::mainnet);
    static SEPOLIA: LazyLock<EthereumChainHardforks> =
        LazyLock::new(EthereumChainHardforks::sepolia);
    static HOODI: LazyLock<EthereumChainHardforks> = LazyLock::new(EthereumChainHardforks::hoodi);
    match network {
        Network::Mainnet => &MAINNET,
        Network::Sepolia => &SEPOLIA,
        Network::Hoodi => &HOODI,
    }
}

/// How blobs are priced at a time.
fn blobs(forks: &EthereumChainHardforks, time: u64) -> BlobParams {
    let schedule = BlobScheduleBlobParams::mainnet();
    if forks.is_bpo2_active_at_timestamp(time) {
        BlobParams::bpo2()
    } else if forks.is_bpo1_active_at_timestamp(time) {
        BlobParams::bpo1()
    } else if forks.is_osaka_active_at_timestamp(time) {
        schedule.osaka
    } else if forks.is_prague_active_at_timestamp(time) {
        schedule.prague
    } else {
        schedule.cancun
    }
}
