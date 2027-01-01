//! What a session remembers of its earlier looks, as far as an answer needs it.

use std::collections::BTreeMap;

use alloy_primitives::{B256, Bytes};
use ethm_core::ValueGrade;
use ethm_providers::ChainId;
use ethm_state::StatePoint;
use ethm_views::{Outcome, ReadSet, ViewEval};
use serde::{Deserialize, Serialize};

use super::{Cursor, Thing};
use crate::Failed;

/// The memory of one session, read while an answer is made. Nothing is written
/// to it before the answer is on its way: what that is comes back as [`Note`]s.
pub trait Memory: Sync {
    /// What a handle names. Whether its block still stands is the caller's
    /// question.
    fn resolve(&self, handle: &str, chain: ChainId) -> Result<Thing, Failed>;

    /// How far a `tail` of these accounts has read.
    fn cursor(&self, tail: &str) -> Option<Cursor>;

    /// The baseline of a verb and its target.
    fn mark(&self, of: &str) -> Option<Mark>;

    /// A View as it was last seen.
    fn watched(&self, view: &str) -> Option<Watched>;

    /// What the last look at an account saw it run, when that was other code
    /// and no later block.
    fn ran(&self, account: &str, block: u64, code_hash: B256) -> Option<(u64, B256)>;
}

/// Where a session last looked at something with `--delta`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    /// Where that was.
    pub at: Cursor,
    /// The values seen there, by a name of the verb's own.
    pub values: BTreeMap<String, Bytes>,
}

/// A View as a session last saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watched {
    /// Where that was.
    pub at: Cursor,
    outcome: Outcome,
    reads: ReadSet,
    checked: bool,
}

impl Watched {
    /// `eval` is the View at the end of the block `at`.
    pub fn new(at: Cursor, eval: &ViewEval) -> Self {
        Self {
            at,
            outcome: eval.outcome.clone(),
            reads: eval.reads.clone(),
            checked: eval.inputs == ValueGrade::Chain,
        }
    }

    /// The run it was seen in, without what that hashed.
    pub fn eval(&self) -> ViewEval {
        ViewEval {
            at: StatePoint::end(self.at.hash),
            outcome: self.outcome.clone(),
            reads: self.reads.clone(),
            inputs: if self.checked {
                ValueGrade::Chain
            } else {
                ValueGrade::Unverified
            },
            preimages: BTreeMap::new(),
        }
    }
}

/// Something an answer shows, for the session to remember once the reader
/// has that answer. Until then a second try must find everything as it was.
#[derive(Clone, Debug)]
pub enum Note {
    /// A `tail` read up to here.
    Cursor(String, Cursor),
    /// A verb with `--delta` looked at a target here.
    Mark(String, Mark),
    /// An account ran this code at the end of a block.
    Ran(String, u64, B256),
    /// A View was shown at the end of a block.
    Watched(String, Box<Watched>),
}
