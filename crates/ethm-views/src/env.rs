//! The block a run believes it is in, and the rules of its fork.

use std::sync::LazyLock;

use alloy_consensus::Header as Fields;
use alloy_eips::{eip7840::BlobParams, eip7892::BlobScheduleBlobParams};
use alloy_evm::EvmEnv;
use alloy_hardforks::{EthereumChainHardforks, EthereumHardforks};
use ethm_core::{Header, ValueGrade};
use ethm_providers::{ChainProfile, EvmRules, Head, NextBlock, Pinned};
use ethm_state::{Chain, State};
use revm::primitives::hardfork::SpecId;

use crate::{run::ViewError, source::Past};

/// The environment of one block: from its checked header, from what a node
/// says of it, or for a block that is not there yet.
#[derive(Clone, Debug)]
pub struct BlockEnv {
    pub(crate) past: Past,
    pub(crate) evm: EvmEnv<SpecId>,
    grade: ValueGrade,
}

impl BlockEnv {
    /// The environment of the block with this header.
    pub fn of(state: &State, header: &Header) -> Result<Self, ViewError> {
        let trusted = state.is_trusted(header)?;
        Ok(Self::new(state.chain(), header, trusted))
    }

    /// The same for a header of which it is known whether it is trusted.
    pub(crate) fn new(chain: Chain, header: &Header, trusted: bool) -> Self {
        let past = Past::In(header.clone());
        Self::made(chain.chain_id(), header.fields(), past, trusted)
    }

    /// The environment of the block that is tried after the one with this
    /// header.
    pub fn after(state: &State, parent: &Header) -> Result<Self, ViewError> {
        let trusted = state.is_trusted(parent)?;
        let next = Self::next_of(parent);
        let past = Past::After(parent.clone());
        Ok(Self::made(
            state.chain().chain_id(),
            &tried(next),
            past,
            trusted,
        ))
    }

    /// The block that is tried after the one with this header.
    pub fn next_of(parent: &Header) -> NextBlock {
        let fields = parent.fields();
        let (number, time) = (fields.number, fields.timestamp);
        NextBlock::after(number, time, fields.gas_limit, fields.beneficiary)
    }

    /// The environment of a block by what a node says of it. There is none on
    /// a chain whose transactions do not run by Ethereum's rules: a run there
    /// would be of another machine.
    pub fn told(chain: &ChainProfile, block: &Head) -> Option<Self> {
        let fields = Fields {
            number: block.number,
            timestamp: block.timestamp,
            gas_limit: block.gas_limit,
            beneficiary: block.beneficiary,
            mix_hash: block.mix_hash,
            base_fee_per_gas: Some(block.base_fee.unwrap_or_default()),
            excess_blob_gas: block.excess_blob_gas,
            ..Fields::default()
        };
        let past = Past::Told(Pinned {
            number: block.number.saturating_sub(1),
            hash: block.parent_hash,
        });
        (chain.rules == EvmRules::Ethereum)
            .then(|| Self::made(chain.chain_id, &fields, past, false))
    }

    /// The same for the block that is tried after `parent`.
    pub fn told_after(chain: &ChainProfile, parent: Pinned, next: NextBlock) -> Option<Self> {
        (chain.rules == EvmRules::Ethereum)
            .then(|| Self::made(chain.chain_id, &tried(next), Past::Told(parent), false))
    }

    fn made(chain_id: u64, fields: &Fields, past: Past, trusted: bool) -> Self {
        let forks = forks(chain_id);
        let blobs = blobs(forks, fields.timestamp);
        let mut evm = EvmEnv::for_eth_block(fields, forks, chain_id, Some(blobs));
        // By mainnet's table a block with a low number is from before the
        // merge. One of a developer's own chain is not.
        if evm.cfg_env.spec >= SpecId::MERGE {
            evm.block_env.prevrandao = Some(fields.mix_hash);
        }
        // The cap is for transactions. A run here has its own.
        evm.cfg_env.tx_gas_limit_cap = Some(u64::MAX);
        Self {
            past,
            evm,
            grade: if trusted {
                ValueGrade::Chain
            } else {
                ValueGrade::Unverified
            },
        }
    }

    /// The number of the block.
    pub fn number(&self) -> u64 {
        self.evm.block_env.number.saturating_to()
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

/// The header of a block that transactions are tried in. Like the one that
/// `eth_simulateV1` makes, gas is free in it and its random number is zero.
fn tried(next: NextBlock) -> Fields {
    Fields {
        number: next.number,
        timestamp: next.timestamp,
        gas_limit: next.gas_limit,
        beneficiary: next.beneficiary,
        base_fee_per_gas: Some(0),
        excess_blob_gas: Some(0),
        ..Fields::default()
    }
}

/// When each fork of a chain was. A chain that is not known has the forks of
/// mainnet: it is one of a developer's own. It is a long table, and it is asked for
/// every block that a View is followed over.
fn forks(chain_id: u64) -> &'static EthereumChainHardforks {
    static MAINNET: LazyLock<EthereumChainHardforks> =
        LazyLock::new(EthereumChainHardforks::mainnet);
    static SEPOLIA: LazyLock<EthereumChainHardforks> =
        LazyLock::new(EthereumChainHardforks::sepolia);
    static HOODI: LazyLock<EthereumChainHardforks> = LazyLock::new(EthereumChainHardforks::hoodi);
    if chain_id == Chain::Sepolia.chain_id() {
        &SEPOLIA
    } else if chain_id == Chain::Hoodi.chain_id() {
        &HOODI
    } else {
        &MAINNET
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
