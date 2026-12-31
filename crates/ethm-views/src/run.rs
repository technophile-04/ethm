//! One run of a contract's own function on checked state.

use std::collections::BTreeMap;

use alloy_dyn_abi::DynSolType;
use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_core::{Header, ValueGrade};
use ethm_providers::RpcFailure;
use ethm_state::{Expected, Places, State, StateError, StatePoint, StateReader};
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
    record::{Recorded, Watch},
    source::{Source, ToldState, Unread, fetch_for},
};

/// Who every View is called by. Code can read it, so it is part of what a
/// View is.
pub(crate) const FROM: Address = Address::ZERO;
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

/// Why a run that can be on told state has no answer.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// What a run on proven state can fail with.
    #[error(transparent)]
    View(#[from] ViewError),
    /// The node did not say something it reads.
    #[error(transparent)]
    Node(RpcFailure),
}

impl RunError {
    /// The error of a run on proven state. No node is asked for its word
    /// there.
    pub(crate) fn proven(self) -> ViewError {
        match self {
            Self::View(error) => error,
            Self::Node(error) => ViewError::Evm(error.to_string()),
        }
    }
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
    run(&state, env, spec, FROM).map_err(RunError::proven)
}

/// The same on what a node says, in as few round trips as there can be.
pub fn eval_told(state: &ToldState, env: &BlockEnv, spec: &ViewSpec) -> Result<ViewEval, RunError> {
    run_ahead(state, env, spec)
}

impl From<Unread> for RunError {
    fn from(error: Unread) -> Self {
        Self::View(match error {
            Unread::Told(error) => return Self::Node(error),
            Unread::State(error) => error.into(),
            Unread::Code { code_hash, problem } => ViewError::Code { code_hash, problem },
            Unread::Outside => ViewError::Evm(error.to_string()),
        })
    }
}

impl From<EVMError<Unread>> for RunError {
    fn from(error: EVMError<Unread>) -> Self {
        match error {
            EVMError::Database(error) => error.into(),
            other => ViewError::Evm(other.to_string()).into(),
        }
    }
}

impl From<ExecutionResult> for Outcome {
    fn from(result: ExecutionResult) -> Self {
        match result {
            ExecutionResult::Success { output, .. } => Self::Returned(output.into_data()),
            ExecutionResult::Revert { output, .. } => Self::Reverted(output),
            ExecutionResult::Halt { reason, .. } => Self::Halted(format!("{reason:?}")),
        }
    }
}

/// A View as the EVM takes it, when `from` calls it.
pub(crate) fn transaction(spec: &ViewSpec, from: Address) -> TxEnv {
    TxEnv {
        caller: from,
        kind: TxKind::Call(spec.target),
        data: spec.call.clone(),
        gas_limit: GAS,
        chain_id: None,
        ..TxEnv::default()
    }
}

/// A run after everything it is expected to read was asked for at once.
pub(crate) fn run_ahead(
    state: &impl Source,
    env: &BlockEnv,
    spec: &ViewSpec,
) -> Result<ViewEval, RunError> {
    let ran = run_all(state, env, &[(FROM, spec)])?;
    Ok(ran.into_iter().next().expect("one run has one result"))
}

/// The same for several runs, each on the same state.
fn run_all(
    state: &impl Source,
    env: &BlockEnv,
    calls: &[(Address, &ViewSpec)],
) -> Result<Vec<ViewEval>, RunError> {
    read_ahead(state, env, calls)?;
    let runs = calls
        .iter()
        .map(|(from, spec)| run(state, env, spec, *from));
    runs.collect()
}

/// Asks at once for all that these runs are expected to read.
pub(crate) fn read_ahead(
    state: &impl Source,
    env: &BlockEnv,
    calls: &[(Address, &ViewSpec)],
) -> Result<(), RunError> {
    let expected = calls.iter().map(|(from, spec)| Expected {
        from: *from,
        to: Some(spec.target),
        value: U256::ZERO,
        data: spec.call.clone(),
    });
    fetch_for(state, &expected.collect::<Vec<_>>(), &[], || {
        let mut missed = Places::new();
        for (from, spec) in calls {
            let attempt = Recorded::attempt(state, &env.past);
            for (account, slots) in run_on(attempt, env, spec, *from).1.missed() {
                missed.entry(account).or_default().extend(slots);
            }
        }
        missed
    })?;
    Ok(())
}

/// A result is worth no more than the weakest of what it was made from.
pub(crate) fn weakest(one: ValueGrade, other: ValueGrade) -> ValueGrade {
    match (one, other) {
        (ValueGrade::Chain, ValueGrade::Chain) => ValueGrade::Chain,
        _ => ValueGrade::Unverified,
    }
}

type Ran<S> = (Result<Outcome, EVMError<Unread>>, S, Watch);

fn run_on<'a, S: Source>(
    recorded: Recorded<'a, S>,
    env: &BlockEnv,
    spec: &ViewSpec,
    from: Address,
) -> Ran<Recorded<'a, S>> {
    let mut evm = Context::mainnet()
        .with_db(recorded)
        .with_block(env.evm.block_env.clone())
        .with_cfg(env.evm.cfg_env.clone())
        .with_tx(transaction(spec, from))
        .build_mainnet_with_inspector(Watch::default());
    // A transaction also pays for itself: it loads its sender and the
    // block's beneficiary. A View is only the call, so it takes the way of a
    // system call and reads nothing that its code does not ask for.
    let ran = MainnetHandler::<_, EVMError<Unread>, _>::default().inspect_run_system_call(&mut evm);
    (
        ran.map(Outcome::from),
        evm.ctx.journaled_state.database,
        evm.inspector,
    )
}

fn run(
    state: &impl Source,
    env: &BlockEnv,
    spec: &ViewSpec,
    from: Address,
) -> Result<ViewEval, RunError> {
    let (outcome, recorded, watch) = run_on(Recorded::new(state, &env.past), env, spec, from);
    let outcome = outcome?;
    let reads = recorded.reads(&watch);
    // The block's own facts only count when the run asked for one.
    let block = if reads.env.is_empty() {
        ValueGrade::Chain
    } else {
        env.grade()
    };
    Ok(ViewEval {
        at: state.point(),
        outcome,
        reads,
        inputs: weakest(state.grade(), block),
        preimages: watch.preimages,
    })
}

/// Runs a View at the end of a block, which is what `eth_call` answers
/// there. A node far away is asked for what the run is expected to read at
/// once, see ADR 0018.
pub fn eval_at(state: &State, header: &Header, spec: &ViewSpec) -> Result<ViewEval, ViewError> {
    let env = BlockEnv::of(state, header)?;
    let at = state.at(StatePoint::end(header.hash()))?;
    run_ahead(&at, &env, spec).map_err(RunError::proven)
}

/// Runs calls at the end of a block, each by itself, with who makes it. All
/// that they are expected to read is proven in one round trip (ADR 0018).
pub fn eval_calls_at(
    state: &State,
    header: &Header,
    calls: &[(Option<Address>, ViewSpec)],
) -> Result<Vec<ViewEval>, ViewError> {
    let env = BlockEnv::of(state, header)?;
    let at = state.at(StatePoint::end(header.hash()))?;
    let calls = calls
        .iter()
        .map(|(from, spec)| (from.unwrap_or(FROM), spec));
    run_all(&at, &env, &calls.collect::<Vec<_>>()).map_err(RunError::proven)
}
