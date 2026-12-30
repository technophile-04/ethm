//! The recorder: state for one run, and everything the run read of it.
//!
//! It watches from two sides. The database sees each account and slot that
//! is loaded, so nothing read can be missing from the Read Set. The inspector
//! sees each instruction, so it knows what of an account was asked for, what
//! was asked of the block, and what was hashed.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::{Address, B256, Bytes, KECCAK256_EMPTY, U256, keccak256};
use ethm_state::{StateError, StateReader};
use revm::{
    Database, Inspector,
    bytecode::{Bytecode, opcode},
    database_interface::DBErrorMarker,
    interpreter::{
        CallInputs, CallOutcome, CreateInputs, CreateOutcome, Interpreter,
        interpreter::EthInterpreter, interpreter_types::Jumps,
    },
    state::AccountInfo,
};

use crate::{
    env::BlockEnv,
    reads::{EnvReads, ReadSet},
};

/// The longest input of a hash that is kept. A mapping key and its slot are
/// 64 bytes, and a key can be a string.
const PREIMAGE: usize = 1_024;
/// The most hashes kept of one run.
const PREIMAGES: usize = 10_000;

/// What a run takes for true that the state does not say.
#[derive(Default)]
pub(crate) struct Assumed<'a> {
    /// Slots read as another value than the one they have.
    pub(crate) slots: BTreeMap<(Address, U256), U256>,
    /// What the run has to do with. A made-up value can lead it anywhere,
    /// and nothing is fetched for that.
    pub(crate) within: Option<&'a Within<'a>>,
}

/// What an earlier run read.
pub(crate) struct Within<'a> {
    /// A run that loads another account ends there.
    pub(crate) accounts: BTreeSet<Address>,
    /// Another slot of these accounts holds a made-up value too, so an answer
    /// that is taken from it is seen to be another one.
    pub(crate) slots: &'a BTreeSet<(Address, U256)>,
}

/// A failed read, on its way through the EVM.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unread {
    #[error(transparent)]
    State(#[from] StateError),
    /// Code that cannot be run.
    #[error("the code {code_hash} cannot be run: {problem}")]
    Code { code_hash: B256, problem: String },
    /// The run went to an account it may not go to.
    #[error("the run left the accounts it may read")]
    Outside,
}

impl DBErrorMarker for Unread {}

/// State for one run.
pub(crate) struct Recorded<'a> {
    state: StateReader<'a>,
    env: &'a BlockEnv,
    assumed: &'a Assumed<'a>,
    slots: BTreeSet<(Address, U256)>,
    /// Each account that was loaded, with its code hash, or `None` when it
    /// was not there.
    accounts: BTreeMap<Address, Option<B256>>,
    /// Whom code of an EIP-7702 account points to.
    delegates: BTreeMap<B256, Address>,
}

impl<'a> Recorded<'a> {
    pub(crate) fn new(state: StateReader<'a>, env: &'a BlockEnv, assumed: &'a Assumed<'a>) -> Self {
        Self {
            state,
            env,
            assumed,
            slots: BTreeSet::new(),
            accounts: BTreeMap::new(),
            delegates: BTreeMap::new(),
        }
    }

    /// Joins what both sides saw.
    pub(crate) fn reads(self, watch: &Watch) -> ReadSet {
        let mut reads = ReadSet {
            slots: self.slots,
            balances: watch.balances.clone(),
            codes: watch.codes.clone(),
            absent: BTreeSet::new(),
            env: watch.env,
        };
        for (account, code_hash) in &self.accounts {
            let Some(code_hash) = code_hash else {
                reads.balances.remove(account);
                reads.codes.remove(account);
                reads.absent.insert(*account);
                continue;
            };
            // Loaded and not explained by an instruction, such as what an
            // EIP-7702 account runs.
            if !reads.balances.contains(account) {
                reads.codes.insert(*account);
            }
            if reads.codes.contains(account)
                && let Some(delegate) = self.delegates.get(code_hash)
                && self.accounts.get(delegate).is_some_and(Option::is_some)
            {
                reads.codes.insert(*delegate);
            }
        }
        reads
    }
}

impl Database for Recorded<'_> {
    type Error = Unread;

    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Unread> {
        if self
            .assumed
            .within
            .is_some_and(|known| !known.accounts.contains(&address))
        {
            return Err(Unread::Outside);
        }
        let info = AccountInfo {
            balance: self.state.balance(address)?,
            nonce: self.state.nonce(address)?,
            code_hash: self.state.code_hash(address)?,
            code: None,
            account_id: None,
        };
        // Since EIP-161 an account with nothing in it is not there.
        let exists = !info.is_empty();
        self.accounts
            .insert(address, exists.then_some(info.code_hash));
        Ok(exists.then_some(info))
    }

    fn code_by_hash(&mut self, code_hash: B256) -> Result<Bytecode, Unread> {
        if code_hash == KECCAK256_EMPTY {
            return Ok(Bytecode::default());
        }
        let unusable = |problem: String| Unread::Code { code_hash, problem };
        // Only code of an account that was loaded is asked for.
        let mut loaded = self.accounts.iter();
        let (holder, _) = loaded
            .find(|(_, hash)| **hash == Some(code_hash))
            .ok_or_else(|| unusable("no account that was read has it".into()))?;
        let code = Bytecode::new_raw_checked(self.state.code(*holder)?)
            .map_err(|error| unusable(error.to_string()))?;
        if let Some(delegate) = code.eip7702_address() {
            self.delegates.insert(code_hash, delegate);
        }
        Ok(code)
    }

    fn storage(&mut self, address: Address, slot: U256) -> Result<U256, Unread> {
        self.slots.insert((address, slot));
        if let Some(value) = self.assumed.slots.get(&(address, slot)) {
            return Ok(*value);
        }
        if let Some(known) = self.assumed.within
            && !known.slots.contains(&(address, slot))
        {
            let place = [address.into_word(), slot.into()].concat();
            return Ok(keccak256(place).into());
        }
        Ok(self.state.slot(address, slot)?)
    }

    fn block_hash(&mut self, number: u64) -> Result<B256, Unread> {
        let state = self.state.state();
        Ok(state.ancestor(&self.env.header, number)?)
    }
}

/// What the instructions of one run asked for.
#[derive(Default)]
pub(crate) struct Watch {
    balances: BTreeSet<Address>,
    codes: BTreeSet<Address>,
    env: EnvReads,
    /// What was hashed, by its hash.
    pub(crate) preimages: BTreeMap<B256, Bytes>,
}

impl<CTX> Inspector<CTX, EthInterpreter> for Watch {
    fn step(&mut self, interp: &mut Interpreter<EthInterpreter>, _: &mut CTX) {
        let instruction = interp.bytecode.opcode();
        self.env = self.env.with(EnvReads::of(instruction));
        let own = interp.input.target_address;
        let word = |at: usize| interp.stack.peek(at).ok();
        let address = |at: usize| word(at).map(|word| Address::from_word(word.into()));
        match instruction {
            opcode::BALANCE => self.balances.extend(address(0)),
            opcode::SELFBALANCE => {
                self.balances.insert(own);
            }
            opcode::EXTCODESIZE | opcode::EXTCODECOPY => self.codes.extend(address(0)),
            opcode::EXTCODEHASH => {
                // The hash of an account with no code says whether it is
                // there, and its balance decides that.
                self.balances.extend(address(0));
                self.codes.extend(address(0));
            }
            opcode::SELFDESTRUCT => {
                self.balances.insert(own);
                self.balances.extend(address(0));
            }
            opcode::KECCAK256 => {
                let range = word(0).zip(word(1)).and_then(|(from, len)| {
                    let from = usize::try_from(from).ok()?;
                    let len = usize::try_from(len).ok()?;
                    (len <= PREIMAGE).then_some(())?;
                    Some(from..from.checked_add(len)?)
                });
                let Some(range) = range.filter(|_| self.preimages.len() < PREIMAGES) else {
                    return;
                };
                // Memory past its end reads as zeros.
                let held = interp.memory.len();
                let mut bytes = vec![0; range.len()];
                let known = range.start.min(held)..range.end.min(held);
                bytes[..known.len()].copy_from_slice(&interp.memory.slice_range(known));
                self.preimages.insert(keccak256(&bytes), bytes.into());
            }
            _ => {}
        }
    }

    fn call(&mut self, _: &mut CTX, inputs: &mut CallInputs) -> Option<CallOutcome> {
        self.codes.insert(inputs.bytecode_address);
        if inputs
            .transfer_value()
            .is_some_and(|value| !value.is_zero())
        {
            self.balances.extend([inputs.caller, inputs.target_address]);
        }
        None
    }

    fn create(&mut self, _: &mut CTX, inputs: &mut CreateInputs) -> Option<CreateOutcome> {
        self.codes.insert(inputs.caller());
        if !inputs.value().is_zero() {
            self.balances.insert(inputs.caller());
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc};

    use ethm_state::{BlockId, FixtureBackend, Network, RecordedHead, State, StatePoint, Store};

    use super::*;

    #[test]
    fn code_of_no_account_that_was_read_is_an_error() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/chains/hoodi-views");
        let chain = Arc::new(FixtureBackend::open(dir, Network::Hoodi).unwrap());
        let trust = Arc::new(RecordedHead(chain.clone()));
        let nowhere = Store::new("/nowhere");
        let state = State::new(Network::Hoodi, chain.clone(), trust, chain, nowhere);
        let header = state.find(BlockId::Latest).unwrap();
        let env = BlockEnv::of(&state, &header).unwrap();
        let assumed = Assumed::default();
        let at = state.at(StatePoint::end(header.hash())).unwrap();
        let mut recorded = Recorded::new(at, &env, &assumed);
        let hash = keccak256([1]);
        let found = recorded.code_by_hash(hash);
        assert!(
            matches!(&found, Err(Unread::Code { code_hash, .. }) if *code_hash == hash),
            "{found:?}"
        );
        // An account with no code has some all the same: none.
        assert!(recorded.code_by_hash(KECCAK256_EMPTY).unwrap().is_empty());
    }
}
