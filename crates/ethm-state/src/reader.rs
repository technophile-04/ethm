//! The state at one point.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::{Address, B256, Bytes, U256};
use ethm_core::ValueGrade;

use crate::{
    backend::{Expected, Places},
    state::{State, StateError, StatePoint},
};

/// Reads the state at one point of the chain.
///
/// One thing stands behind every value here, so the grade is the point's and
/// not a value's: what is read was proven under the header or taken from the
/// block's own list, and anything else is an error.
#[derive(Clone, Copy)]
pub struct StateReader<'a> {
    state: &'a State,
    at: StatePoint,
    /// Whether the header is.
    trusted: bool,
    /// Whether the header commits to a list of what the block wrote.
    listed: bool,
}

impl<'a> StateReader<'a> {
    pub(crate) fn new(state: &'a State, at: StatePoint, trusted: bool, listed: bool) -> Self {
        Self {
            state,
            at,
            trusted,
            listed,
        }
    }

    /// The state at another point of the same block.
    pub fn after(self, idx: u32) -> Self {
        Self {
            at: StatePoint {
                after: idx,
                ..self.at
            },
            ..self
        }
    }

    /// The chain it reads.
    pub fn state(&self) -> &'a State {
        self.state
    }

    /// The point.
    pub fn point(&self) -> StatePoint {
        self.at
    }

    /// What stands behind every value read here.
    ///
    /// The state at the end of a block is proven by its header. The state
    /// inside one is only as good as the list of what the block wrote.
    pub fn grade(&self) -> ValueGrade {
        if self.trusted && (self.at.after == u32::MAX || self.listed) {
            ValueGrade::Chain
        } else {
            ValueGrade::Unverified
        }
    }

    /// The value of a slot.
    pub fn slot(&self, account: Address, slot: U256) -> Result<U256, StateError> {
        Ok(self.state.slots(account, &[slot], self.at)?[0])
    }

    /// The balance.
    pub fn balance(&self, account: Address) -> Result<U256, StateError> {
        self.state.balance(account, self.at)
    }

    /// The nonce.
    pub fn nonce(&self, account: Address) -> Result<u64, StateError> {
        self.state.nonce(account, self.at)
    }

    /// `keccak256` of the code.
    pub fn code_hash(&self, account: Address) -> Result<B256, StateError> {
        self.state.code_hash(account, self.at)
    }

    /// The code.
    pub fn code(&self, account: Address) -> Result<Bytes, StateError> {
        self.state.code(account, self.at)
    }

    /// Whether what was not read yet takes a round trip, so that it is worth
    /// asking for many things at once. Only the state at the end of a block
    /// can be asked for.
    pub fn is_far(&self) -> bool {
        self.at.after == u32::MAX && self.state.is_far()
    }

    /// Whether an account with its code, or a slot of it, can be read without
    /// a round trip.
    pub fn has(&self, account: Address, slot: Option<U256>) -> bool {
        self.state.has(account, slot, self.at)
    }

    /// What the backend expects each of these runs to read here. It only says
    /// what to ask for first.
    pub fn access_hint(&self, runs: &[Expected]) -> Vec<Option<Places>> {
        self.state.access_hint(runs, self.at)
    }

    /// Fetches these places and the code of their accounts in one round trip.
    /// What is missing is found out when it is read. What was served and does
    /// not pass its check is an error.
    pub fn fetch_with_code(&self, places: &Places) -> Result<(), StateError> {
        self.state.fetch_with_code(places, self.at)
    }

    /// Fetches these places at the same time, so that reading them after
    /// this waits for nothing. Its errors are those of
    /// [`StateReader::fetch_with_code`].
    pub fn fetch_ahead(
        &self,
        slots: &BTreeSet<(Address, U256)>,
        accounts: &BTreeSet<Address>,
    ) -> Result<(), StateError> {
        let mut wanted: BTreeMap<Address, Vec<U256>> =
            accounts.iter().map(|account| (*account, vec![])).collect();
        for (account, slot) in slots {
            wanted.entry(*account).or_default().push(*slot);
        }
        self.state.fetch_ahead(wanted, self.at)
    }
}
