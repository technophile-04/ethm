//! The recorder: state for one run, and everything the run read of it.
//!
//! It watches from two sides. The database sees each account and slot that
//! is loaded, so nothing read can be missing from the Read Set. The inspector
//! sees each instruction, so it knows what of an account was asked for, what
//! was asked of the block, and what was hashed.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use ethm_state::Places;
use revm::{
    Database, Inspector,
    bytecode::{Bytecode, opcode},
    interpreter::{
        CallInputs, CallOutcome, CreateInputs, CreateOutcome, Interpreter,
        interpreter::EthInterpreter, interpreter_types::Jumps,
    },
    state::AccountInfo,
};

use crate::{
    reads::{EnvReads, ReadSet},
    source::{Past, Source, Unread, code},
};

/// The longest input of a hash that is kept. A mapping key and its slot are
/// 64 bytes, and a key can be a string.
const PREIMAGE: usize = 1_024;
/// The most hashes kept of one run.
const PREIMAGES: usize = 10_000;
/// State for one run.
pub(crate) struct Recorded<'a, S> {
    state: S,
    past: &'a Past,
    /// What the run took to be nothing because it is not here yet. `None` for
    /// a run that counts, which asks for it.
    missed: Option<Places>,
    /// Each slot that was read, with its value.
    pub(crate) slots: BTreeMap<(Address, U256), U256>,
    /// Each account that was loaded, with its code hash, or `None` when it
    /// was not there.
    accounts: BTreeMap<Address, Option<B256>>,
    /// Whom code of an EIP-7702 account points to.
    delegates: BTreeMap<B256, Address>,
}

impl<'a, S: Source> Recorded<'a, S> {
    pub(crate) fn new(state: S, past: &'a Past) -> Self {
        Self {
            state,
            past,
            missed: None,
            slots: BTreeMap::new(),
            accounts: BTreeMap::new(),
            delegates: BTreeMap::new(),
        }
    }

    /// The same for a run that only shows what to ask for.
    pub(crate) fn attempt(state: S, past: &'a Past) -> Self {
        Self {
            missed: Some(Places::new()),
            ..Self::new(state, past)
        }
    }

    /// What was not here in such a run.
    pub(crate) fn missed(self) -> Places {
        self.missed.unwrap_or_default()
    }

    /// Whether a run that does not ask goes without this. It is noted then.
    fn misses(&mut self, address: Address, slot: Option<U256>) -> bool {
        let Some(missed) = &mut self.missed else {
            return false;
        };
        if self.state.has(address, slot) {
            return false;
        }
        missed.entry(address).or_default().extend(slot);
        true
    }

    /// Joins what both sides saw.
    pub(crate) fn reads(self, watch: &Watch) -> ReadSet {
        let mut reads = ReadSet {
            slots: self.slots.into_keys().collect(),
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

impl<S: Source> Database for Recorded<'_, S> {
    type Error = Unread;

    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Unread> {
        if self.misses(address, None) {
            return Ok(None);
        }
        let info = self.state.account(address)?;
        let code_hash = info.as_ref().map(|info| info.code_hash);
        self.accounts.insert(address, code_hash);
        Ok(info)
    }

    fn code_by_hash(&mut self, code_hash: B256) -> Result<Bytecode, Unread> {
        let mut loaded = self.accounts.iter();
        let holder = loaded.find(|(_, hash)| **hash == Some(code_hash));
        let code = code(&self.state, code_hash, holder.map(|(account, _)| *account))?;
        if let Some(delegate) = code.eip7702_address() {
            self.delegates.insert(code_hash, delegate);
        }
        Ok(code)
    }

    fn storage(&mut self, address: Address, slot: U256) -> Result<U256, Unread> {
        if self.misses(address, Some(slot)) {
            return Ok(U256::ZERO);
        }
        let value = self.state.slot(address, slot)?;
        self.slots.insert((address, slot), value);
        Ok(value)
    }

    fn block_hash(&mut self, number: u64) -> Result<B256, Unread> {
        if self.missed.is_some() {
            return Ok(B256::ZERO);
        }
        self.state.ancestor(self.past, number)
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

    use alloy_primitives::KECCAK256_EMPTY;
    use ethm_state::{BlockId, Chain, FixtureBackend, RecordedHead, State, StatePoint, Store};

    use super::*;

    #[test]
    fn code_of_no_account_that_was_read_is_an_error() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/chains/hoodi-views");
        let chain = Arc::new(FixtureBackend::open(dir, Chain::Hoodi).unwrap());
        let trust = Arc::new(RecordedHead(chain.clone()));
        let nowhere = Store::new("/nowhere");
        let state = State::new(Chain::Hoodi, chain.clone(), trust, chain, nowhere);
        let header = state.find(BlockId::Latest).unwrap();
        let at = state.at(StatePoint::end(header.hash())).unwrap();
        let past = Past::In(header);
        let mut recorded = Recorded::new(at, &past);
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
