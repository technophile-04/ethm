//! A chain that the daemon holds open for what is proven.

use std::sync::{Arc, OnceLock};

use ethm_query::Proofs;
use ethm_registry::Getters;
use ethm_state::State;

/// One chain as the daemon has it open, and what its contracts said of
/// themselves.
pub(crate) struct OpenChain {
    pub(crate) state: State,
    pub(crate) getters: Getters,
    at_hand: OnceLock<Arc<OpenChain>>,
}

impl OpenChain {
    /// What an answer of the other path can be proven with.
    pub(crate) fn proofs(&self) -> Proofs<'_> {
        Proofs {
            state: &self.state,
            getters: &self.getters,
        }
    }

    pub(crate) fn new(state: State) -> Self {
        Self {
            state,
            getters: Getters::default(),
            at_hand: OnceLock::new(),
        }
    }

    /// The same chain for a question that does not wait for a trusted head.
    pub(crate) fn at_hand(&self) -> Arc<Self> {
        let open = || Arc::new(Self::new(self.state.at_hand()));
        self.at_hand.get_or_init(open).clone()
    }
}
