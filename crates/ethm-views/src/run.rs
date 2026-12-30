//! One run of a contract's own function on checked state.

use std::collections::BTreeMap;

use alloy_dyn_abi::DynSolType;
use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_core::{Header, ValueGrade};
use ethm_state::{State, StateError, StatePoint, StateReader};
use revm::{
    Context, MainBuilder, MainContext,
    context::{TxEnv, result::EVMError, result::ExecutionResult},
    handler::MainnetHandler,
    inspector::InspectorHandler,
    primitives::TxKind,
};
use serde::{Deserialize, Serialize};

use crate::{
    env::BlockEnv,
    reads::ReadSet,
    record::{Assumed, Recorded, Unread, Watch, Within},
};

/// Who every View is called by. Code can read it, so it is part of what a
/// View is.
const FROM: Address = Address::ZERO;
/// The most gas a run may take: what the largest clients allow `eth_call`.
const GAS: u64 = 50_000_000;

/// A question for a contract: which one, and with what calldata. The caller
/// is the zero address and no value is sent.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ViewSpec {
    /// The contract.
    pub target: Address,
    /// The calldata.
    pub call: Bytes,
}

impl ViewSpec {
    /// The View's id: the hash of everything that decides its answer besides
    /// the state.
    pub fn id(&self, chain_id: u64) -> B256 {
        let mut fields = Vec::new();
        alloy_rlp::Encodable::encode(&chain_id, &mut fields);
        alloy_rlp::Encodable::encode(&self.target, &mut fields);
        alloy_rlp::Encodable::encode(&FROM, &mut fields);
        alloy_rlp::Encodable::encode(&U256::ZERO, &mut fields);
        alloy_rlp::Encodable::encode(&GAS, &mut fields);
        alloy_rlp::Encodable::encode(&self.call, &mut fields);
        let mut list = Vec::new();
        alloy_rlp::Header {
            list: true,
            payload_length: fields.len(),
        }
        .encode(&mut list);
        list.extend(fields);
        keccak256(list)
    }
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It returned these bytes.
    Returned(Bytes),
    /// The contract refused, with these bytes as its reason.
    Reverted(Bytes),
    /// It broke a rule of the EVM or ran out of gas.
    Halted(String),
}

impl Outcome {
    /// The words a contract refused with, when it used `require` or
    /// `revert` with a text. They are the contract's own.
    pub fn reason(&self) -> Option<String> {
        let Self::Reverted(bytes) = self else {
            return None;
        };
        // `Error(string)`.
        let text = bytes.strip_prefix(&[0x08, 0xc3, 0x79, 0xa0])?;
        let text = DynSolType::String.abi_decode_params(text).ok()?;
        text.as_str().map(str::to_owned)
    }
}

/// A View at one point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewEval {
    /// The point.
    pub at: StatePoint,
    /// How it ended.
    pub outcome: Outcome,
    /// Everything it read.
    pub reads: ReadSet,
    /// What stands behind all of that: the weakest grade of any of it.
    pub inputs: ValueGrade,
    /// What the run hashed, by the hash. A slot of a mapping is one.
    pub preimages: BTreeMap<B256, Bytes>,
}

/// Why a View has no answer.
#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    /// Something it reads could not be read.
    #[error(transparent)]
    State(#[from] StateError),
    /// An account's code cannot be run. A chain does not have such code, so
    /// this is about what was served or about this program.
    #[error("the code {code_hash} cannot be run: {problem}")]
    Code {
        /// `keccak256` of it.
        code_hash: B256,
        /// Why not.
        problem: String,
    },
    /// The EVM itself failed, which says nothing about the contract.
    #[error("the local EVM failed: {0}")]
    Evm(String),
}

/// Runs a View on the state at one point, as a call in the block of `env`.
///
/// For the answer `eth_call` gives at a block, the point is the block's end
/// and the environment is its own. Nothing the run writes is kept.
pub fn eval(
    state: StateReader<'_>,
    env: &BlockEnv,
    spec: &ViewSpec,
) -> Result<ViewEval, ViewError> {
    Ok(run(state, env, spec, &Assumed::default())?)
}

/// How a run ends with some slots read as other values than they have, or
/// `None` when that sends it to an account that is not `within`.
pub(crate) fn trial(
    state: StateReader<'_>,
    env: &BlockEnv,
    spec: &ViewSpec,
    slots: BTreeMap<(Address, U256), U256>,
    within: &Within<'_>,
) -> Result<Option<Outcome>, ViewError> {
    let assumed = Assumed {
        slots,
        within: Some(within),
    };
    match run(state, env, spec, &assumed) {
        Ok(eval) => Ok(Some(eval.outcome)),
        Err(EVMError::Database(Unread::Outside)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl From<EVMError<Unread>> for ViewError {
    fn from(error: EVMError<Unread>) -> Self {
        match error {
            EVMError::Database(Unread::State(error)) => error.into(),
            EVMError::Database(Unread::Code { code_hash, problem }) => {
                Self::Code { code_hash, problem }
            }
            other => Self::Evm(other.to_string()),
        }
    }
}

fn run(
    state: StateReader<'_>,
    env: &BlockEnv,
    spec: &ViewSpec,
    assumed: &Assumed<'_>,
) -> Result<ViewEval, EVMError<Unread>> {
    let tx = TxEnv {
        caller: FROM,
        kind: TxKind::Call(spec.target),
        data: spec.call.clone(),
        gas_limit: GAS,
        chain_id: None,
        ..TxEnv::default()
    };
    let mut evm = Context::mainnet()
        .with_db(Recorded::new(state, env, assumed))
        .with_block(env.evm.block_env.clone())
        .with_cfg(env.evm.cfg_env.clone())
        .with_tx(tx)
        .build_mainnet_with_inspector(Watch::default());
    // A transaction also pays for itself: it loads its sender and the
    // block's beneficiary. A View is only the call, so it takes the way of a
    // system call and reads nothing that its code does not ask for.
    let ran = MainnetHandler::<_, EVMError<Unread>, _>::default().inspect_run_system_call(&mut evm);
    let outcome = match ran? {
        ExecutionResult::Success { output, .. } => Outcome::Returned(output.into_data()),
        ExecutionResult::Revert { output, .. } => Outcome::Reverted(output),
        ExecutionResult::Halt { reason, .. } => Outcome::Halted(format!("{reason:?}")),
    };
    let watch = evm.inspector;
    let reads = evm.ctx.journaled_state.database.reads(&watch);
    // The block's own facts only count when the run asked for one.
    let block = if reads.env.is_empty() {
        ValueGrade::Chain
    } else {
        env.grade()
    };
    let checked = state.grade() == ValueGrade::Chain && block == ValueGrade::Chain;
    Ok(ViewEval {
        at: state.point(),
        outcome,
        reads,
        inputs: if checked {
            ValueGrade::Chain
        } else {
            ValueGrade::Unverified
        },
        preimages: watch.preimages,
    })
}

/// Runs a View at the end of a block, which is what `eth_call` answers
/// there.
pub fn eval_at(state: &State, header: &Header, spec: &ViewSpec) -> Result<ViewEval, ViewError> {
    let env = BlockEnv::of(state, header)?;
    eval(state.at(StatePoint::end(header.hash()))?, &env, spec)
}
