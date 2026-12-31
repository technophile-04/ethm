//! Transactions that are tried and not sent.
//!
//! They run one after another on the state at the end of a block, each on what
//! those before it left. What comes out is what a node does not say of its own
//! run: every slot that changed, what was hashed on the way to it, and the
//! calls down to the one that reverted.

use std::{collections::BTreeMap, mem};

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_eips::eip2930::{AccessList, AccessListItem};
use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_core::{BlockInput, ChangeList, HintSet, Prestate, TxView, ValueGrade, verify::Log};
use ethm_providers::{ETH, GasPrice, SimulatedLog, StateOverrides, Unsent};
use ethm_state::{Expected, StateReader};
use revm::{
    Context, InspectEvm, Inspector, MainBuilder, MainContext,
    context::{
        ContextTr, TransactionType, TxEnv,
        result::{EVMError, InvalidTransaction},
    },
    interpreter::{
        CallInputs, CallOutcome, CallScheme, CreateInputs, CreateOutcome, InstructionResult,
        Interpreter, InterpreterResult, interpreter::EthInterpreter,
    },
    primitives::{TxKind, hardfork::SpecId},
};

use crate::{
    env::BlockEnv,
    record::{Recorded, Watch},
    run::{Outcome, RunError, weakest},
    source::{Overridden, Source, ToldState, fetch_for},
};

/// The state that transactions are tried on. Which one it is decides what can
/// be said of the result, so there is no way to have both.
#[derive(Clone, Copy)]
pub enum Basis<'a> {
    /// State that was proven.
    Proven(StateReader<'a>),
    /// State that a node says.
    Told(&'a ToldState),
}

/// What transactions did when they were tried.
#[derive(Clone, Debug)]
pub struct Simulation {
    /// Each that ran, in order.
    pub runs: Vec<Ran>,
    /// Why the one after those cannot be sent at all.
    pub stopped: Option<NotSent>,
    /// What stands behind the state they ran on.
    pub grade: ValueGrade,
}

/// What one transaction did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    /// How it ended.
    pub outcome: Outcome,
    /// The gas it used.
    pub gas_used: u64,
    /// What it emitted, in order. After that ETH that moved, each time as a
    /// `Transfer` from [`ETH`], as a node writes it.
    pub logs: Vec<SimulatedLog>,
    /// The slots that hold another value than before it.
    pub writes: Vec<SlotWrite>,
    /// What it hashed.
    pub preimages: Vec<Bytes>,
    /// The calls from the first one down to the one that failed. Empty when it
    /// did not fail.
    pub path: Vec<Frame>,
}

/// A slot that a transaction changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotWrite {
    /// The account.
    pub account: Address,
    /// The slot.
    pub slot: U256,
    /// What it held before the transaction.
    pub before: U256,
    /// What it holds after.
    pub after: U256,
}

/// Why a transaction cannot be sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotSent {
    /// Its sender does not have what it sends.
    NotEnough {
        /// What the sender has.
        has: U256,
        /// What it would need.
        needs: U256,
    },
    /// It breaks another rule for transactions.
    Invalid(String),
}

/// One call inside a transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// How it was made.
    pub kind: FrameKind,
    /// Who made it.
    pub from: Address,
    /// Whose state it ran on. For a contract that was being made it is not
    /// known.
    pub to: Option<Address>,
    /// Whose code it ran.
    pub code: Option<Address>,
    /// What it was called with, or the code that makes the contract.
    pub input: Bytes,
    /// The ETH it was sent, in wei.
    pub value: U256,
    /// How it ended.
    pub outcome: Outcome,
}

/// How a call is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// A plain call.
    Call,
    /// One that may change nothing.
    Static,
    /// One that runs the code of another on the caller's own state.
    Delegate,
    /// The making of a contract.
    Create,
}

/// Tries transactions on the state of `basis`, in the block of `env`.
///
/// Nothing is asked of a sender but that it has the ETH it sends, with that
/// for the gas where a transaction names a price: no signature, no nonce, and
/// no fee that the block would take.
pub fn simulate(
    basis: Basis<'_>,
    env: &BlockEnv,
    overrides: &StateOverrides,
    transactions: &[Unsent],
) -> Result<Simulation, RunError> {
    match basis {
        Basis::Proven(state) => on(&state, env, overrides, transactions),
        Basis::Told(state) => on(state, env, overrides, transactions),
    }
}

fn on(
    source: &impl Source,
    env: &BlockEnv,
    overrides: &StateOverrides,
    transactions: &[Unsent],
) -> Result<Simulation, RunError> {
    let state = Overridden {
        source,
        by: overrides,
    };
    let expected = |it: &Unsent| Expected {
        from: it.from,
        to: it.to,
        value: it.value,
        data: it.data.clone(),
    };
    let expected: Vec<Expected> = transactions.iter().map(expected).collect();
    // A node leaves out whom a transaction pays for, whom it calls and whom it
    // pays, as reading those costs it nothing more.
    let ends = transactions
        .iter()
        .flat_map(|it| it.to.into_iter().chain([it.from]));
    let surely: Vec<Address> = ends.chain([env.evm.block_env.beneficiary]).collect();
    fetch_for(&state, &expected, &surely, || {
        let attempt = Recorded::attempt(&state, &env.past);
        run(attempt, env, transactions).1.missed()
    })?;
    let (ran, _) = run(Recorded::new(&state, &env.past), env, transactions);
    let (runs, stopped) = ran?;
    Ok(Simulation {
        runs,
        stopped,
        grade: weakest(source.grade(), env.grade()),
    })
}

type AllRan = Result<(Vec<Ran>, Option<NotSent>), RunError>;

fn run<'a, S: Source>(
    recorded: Recorded<'a, S>,
    env: &BlockEnv,
    transactions: &[Unsent],
) -> (AllRan, Recorded<'a, S>) {
    let chain_id = env.evm.cfg_env.chain_id;
    let mut evm = Context::mainnet()
        .with_db(recorded)
        .with_block(env.evm.block_env.clone())
        .with_cfg(env.evm.cfg_env.clone())
        .modify_cfg_chained(|cfg| {
            cfg.disable_nonce_check = true;
            cfg.disable_eip3607 = true;
            cfg.disable_base_fee = true;
        })
        .build_mainnet_with_inspector(Calls::default());
    let mut runs = Vec::new();
    let mut stopped = None;
    // What each slot that changed holds by now.
    let mut held = BTreeMap::new();
    for transaction in transactions {
        let room = env.evm.block_env.gas_limit;
        let result = match evm.inspect_one_tx(sent(transaction, chain_id, room)) {
            Ok(result) => result,
            Err(EVMError::Transaction(error)) => {
                stopped = Some(error.into());
                break;
            }
            Err(error) => return (Err(error.into()), evm.ctx.journaled_state.database),
        };
        let calls = mem::take(&mut evm.inspector);
        let journal = &evm.ctx.journaled_state;
        let mut writes = Vec::new();
        for (account, state) in &journal.inner.state {
            for (slot, value) in &state.storage {
                let (at, after) = ((*account, *slot), value.present_value);
                let read = || journal.database.slots.get(&at).copied();
                // The slots of a contract that was just made are not read.
                let before = held.get(&at).copied().or_else(read).unwrap_or_default();
                if before != after {
                    held.insert(at, after);
                    writes.push(SlotWrite {
                        account: at.0,
                        slot: at.1,
                        before,
                        after,
                    });
                }
            }
        }
        writes.sort_by_key(|write| (write.account, write.slot));
        let emitted = result.logs().iter().map(|log| SimulatedLog {
            address: log.address,
            topics: log.topics().to_vec(),
            data: log.data.data.clone(),
        });
        // From this fork on the EVM itself logs ETH that moves.
        let is_logged = env.evm.cfg_env.spec >= SpecId::AMSTERDAM;
        let moved = calls.moved.into_iter().filter(|_| !is_logged);
        runs.push(Ran {
            gas_used: result.tx_gas_used(),
            logs: emitted.chain(moved).collect(),
            writes,
            preimages: calls.watch.preimages.into_values().collect(),
            path: calls.failed,
            outcome: result.into(),
        });
    }
    (Ok((runs, stopped)), evm.ctx.journaled_state.database)
}

/// A transaction as the EVM takes it, with all that its code can read of it.
/// `room` is the gas of one that names none.
fn sent(it: &Unsent, chain_id: u64, room: u64) -> TxEnv {
    let (gas_price, gas_priority_fee) = match it.gas_price {
        None => (0, None),
        Some(GasPrice::Flat(price)) => (price, None),
        Some(GasPrice::Capped { most, tip }) => (most, Some(tip)),
    };
    let listed = it.access_list.iter().map(|it| AccessListItem {
        address: it.address,
        storage_keys: it.storage_keys.clone(),
    });
    let access_list = AccessList(listed.collect());
    let kind = match (gas_priority_fee, access_list.is_empty()) {
        (Some(_), _) => TransactionType::Eip1559,
        (None, false) => TransactionType::Eip2930,
        (None, true) => TransactionType::Legacy,
    };
    TxEnv {
        tx_type: kind.into(),
        caller: it.from,
        kind: it.to.map_or(TxKind::Create, TxKind::Call),
        value: it.value,
        data: it.data.clone(),
        gas_limit: it.gas.unwrap_or(room),
        gas_price,
        gas_priority_fee,
        access_list,
        chain_id: Some(chain_id),
        ..TxEnv::default()
    }
}

impl From<InvalidTransaction> for NotSent {
    fn from(error: InvalidTransaction) -> Self {
        match error {
            InvalidTransaction::LackOfFundForMaxFee { fee, balance } => Self::NotEnough {
                has: *balance,
                needs: *fee,
            },
            other => Self::Invalid(other.to_string()),
        }
    }
}

impl Simulation {
    /// The slots that changed as a block that is in no chain, for the decoder
    /// to name, with what each held before. `transactions` are those that were
    /// tried.
    pub fn decodable(
        &self,
        chain_id: u64,
        transactions: &[Unsent],
    ) -> (BlockInput, HintSet, Prestate) {
        let mut accounts: BTreeMap<Address, BTreeMap<U256, Vec<StorageChange>>> = BTreeMap::new();
        let mut prestate = Prestate::empty();
        for (index, run) in (1..).zip(&self.runs) {
            for write in &run.writes {
                let slots = accounts.entry(write.account).or_default();
                let changes = slots.entry(write.slot).or_default();
                if changes.is_empty() {
                    prestate = prestate.with_slot(write.account, write.slot, write.before);
                }
                changes.push(StorageChange {
                    block_access_index: BlockAccessIndex::new(index),
                    new_value: write.after,
                });
            }
        }
        let accounts = accounts.into_iter().map(|(address, slots)| {
            let slots = slots
                .into_iter()
                .map(|(slot, changes)| SlotChanges { slot, changes });
            AccountChanges {
                storage_changes: slots.collect(),
                ..AccountChanges::new(address)
            }
        });
        let accounts: Vec<AccountChanges> = accounts.collect();
        let mut rlp = Vec::new();
        alloy_rlp::encode_list(&accounts, &mut rlp);
        let list = ChangeList::unverified(&rlp).expect("it was just encoded");
        let log = |log: &SimulatedLog| Log {
            address: log.address,
            topics: log.topics.clone(),
            data: log.data.clone(),
        };
        let views = self.runs.iter().zip(transactions).map(|(run, sent)| {
            let real = run.logs.iter().filter(|log| log.address != ETH);
            TxView {
                to: sent.to,
                input: sent.data.clone(),
                logs: real.map(log).collect(),
            }
        });
        let input = BlockInput::simulated(chain_id, list, views.collect());
        let hashed = self.runs.iter().flat_map(|run| run.preimages.clone());
        let hints = HintSet::from_preimages(&input, &hashed.collect::<Vec<_>>());
        (input, hints, prestate)
    }
}

/// Follows the calls of one transaction.
#[derive(Default)]
struct Calls {
    watch: Watch,
    open: Vec<Open>,
    /// The ETH that moved and was not taken back.
    moved: Vec<SimulatedLog>,
    /// The calls down to the one that failed.
    failed: Vec<Frame>,
}

/// A call that has not ended.
struct Open {
    /// How it ends is not known yet, so it holds something else.
    frame: Frame,
    /// How much had moved before it.
    moved: usize,
    /// Its newest call with those inside it, if that one failed. When this one
    /// fails as well, that is most likely why.
    failed: Vec<Frame>,
}

impl Calls {
    fn begin(&mut self, frame: Frame, sends: bool) {
        let moved = self.moved.len();
        if sends && let Some(to) = frame.to {
            self.move_eth(frame.from, to, frame.value);
        }
        self.open.push(Open {
            frame,
            moved,
            failed: Vec::new(),
        });
    }

    fn end(&mut self, result: &InterpreterResult) {
        let Some(mut ended) = self.open.pop() else {
            return;
        };
        let mut failed = Vec::new();
        if result.result != InstructionResult::Stop && !result.result.is_ok() {
            self.moved.truncate(ended.moved);
            ended.frame.outcome = if result.result == InstructionResult::Revert {
                Outcome::Reverted(result.output.clone())
            } else {
                Outcome::Halted(format!("{:?}", result.result))
            };
            failed.push(ended.frame);
            failed.append(&mut ended.failed);
        }
        match self.open.last_mut() {
            Some(caller) => caller.failed = failed,
            None => self.failed = failed,
        }
    }

    fn move_eth(&mut self, from: Address, to: Address, value: U256) {
        if value.is_zero() {
            return;
        }
        let topics = vec![
            keccak256("Transfer(address,address,uint256)"),
            from.into_word(),
            to.into_word(),
        ];
        self.moved.push(SimulatedLog {
            address: ETH,
            topics,
            data: B256::from(value).into(),
        });
    }
}

impl<CTX: ContextTr> Inspector<CTX, EthInterpreter> for Calls {
    fn step(&mut self, interp: &mut Interpreter<EthInterpreter>, context: &mut CTX) {
        self.watch.step(interp, context);
    }

    fn call(&mut self, context: &mut CTX, inputs: &mut CallInputs) -> Option<CallOutcome> {
        let _ = self.watch.call(context, inputs);
        let frame = Frame {
            kind: match inputs.scheme {
                CallScheme::StaticCall => FrameKind::Static,
                CallScheme::DelegateCall | CallScheme::CallCode => FrameKind::Delegate,
                CallScheme::Call => FrameKind::Call,
            },
            from: inputs.caller,
            to: Some(inputs.target_address),
            code: Some(inputs.bytecode_address),
            input: inputs.input.bytes(context),
            value: inputs.transfer_value().unwrap_or_default(),
            outcome: Outcome::Returned(Bytes::new()),
        };
        self.begin(frame, true);
        None
    }

    fn call_end(&mut self, _: &mut CTX, _: &CallInputs, outcome: &mut CallOutcome) {
        self.end(&outcome.result);
    }

    fn create(&mut self, context: &mut CTX, inputs: &mut CreateInputs) -> Option<CreateOutcome> {
        let _ = self.watch.create(context, inputs);
        let frame = Frame {
            kind: FrameKind::Create,
            from: inputs.caller(),
            to: None,
            code: None,
            input: inputs.init_code().clone(),
            value: inputs.value(),
            outcome: Outcome::Returned(Bytes::new()),
        };
        self.begin(frame, false);
        None
    }

    fn create_end(&mut self, _: &mut CTX, _: &CreateInputs, outcome: &mut CreateOutcome) {
        // Where a contract is, is known when it is there, so what it was sent
        // is counted now. One that failed was sent nothing.
        let sent = self.open.last().map(|it| (it.frame.from, it.frame.value));
        self.end(&outcome.result);
        if let (Some(to), Some((from, value))) = (outcome.address, sent)
            && outcome.result.result.is_ok()
        {
            self.move_eth(from, to, value);
        }
    }

    fn selfdestruct(&mut self, contract: Address, target: Address, value: U256) {
        self.move_eth(contract, target, value);
    }
}
