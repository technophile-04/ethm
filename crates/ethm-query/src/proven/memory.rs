//! What a session remembers of its earlier looks, as far as an answer needs it.

use std::collections::BTreeMap;

use alloy_primitives::{B256, Bytes};
use ethm_core::ValueGrade;
use ethm_state::StatePoint;
use ethm_views::{Outcome, ReadSet, ViewEval};
use serde::{Deserialize, Serialize};

use super::Cursor;

/// The most things of one kind that are remembered. The one whose block is
/// oldest goes first, and then counts as never seen.
const MOST: usize = 1_000;

/// Where one session has been. Nothing is written to it before the answer is
/// on its way: what that is comes back as [`Note`]s.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    /// How far each `tail` has read.
    cursors: BTreeMap<String, Cursor>,
    /// By verb and target.
    marks: BTreeMap<String, Mark>,
    /// The code each account ran when it was last shown, with the block.
    ran: BTreeMap<String, (u64, B256)>,
    /// Each View by chain and id. One from before there were Views has none.
    #[serde(default)]
    views: BTreeMap<String, Watched>,
}

impl Memory {
    /// Remembers what an answer showed.
    pub fn keep(&mut self, notes: Vec<Note>) {
        for note in notes {
            match note {
                Note::Cursor(tail, cursor) => {
                    self.cursors.insert(tail, cursor);
                }
                Note::Mark(of, mark) => {
                    self.marks.insert(of, mark);
                }
                // A look at an older block says nothing new.
                Note::Ran(account, block, code_hash) => {
                    let seen = self.ran.get(&account);
                    if seen.is_none_or(|(seen, _)| *seen <= block) {
                        self.ran.insert(account, (block, code_hash));
                    }
                }
                Note::Watched(view, seen) => {
                    self.views.insert(view, *seen);
                }
            }
        }
        trim(&mut self.cursors, |cursor| cursor.number);
        trim(&mut self.marks, |mark| mark.at.number);
        trim(&mut self.ran, |(block, _)| *block);
        trim(&mut self.views, |seen| seen.at.number);
    }

    /// How far a `tail` of these accounts has read.
    pub fn cursor(&self, tail: &str) -> Option<Cursor> {
        self.cursors.get(tail).copied()
    }

    /// The baseline of a verb and its target.
    pub(super) fn mark(&self, of: &str) -> Option<&Mark> {
        self.marks.get(of)
    }

    /// A View as it was last seen.
    pub(super) fn watched(&self, view: &str) -> Option<&Watched> {
        self.views.get(view)
    }

    /// What the last look at an account saw it run, when that was other code
    /// and no later block.
    pub(super) fn ran(&self, account: &str, block: u64, code_hash: B256) -> Option<(u64, B256)> {
        let before = self.ran.get(account).copied();
        before.filter(|(seen, ran)| *seen <= block && *ran != code_hash)
    }
}

/// Keeps a kind of thing under its limit.
fn trim<T>(things: &mut BTreeMap<String, T>, block: impl Fn(&T) -> u64) {
    while things.len() > MOST
        && let Some(oldest) = things
            .iter()
            .min_by_key(|(_, thing)| block(thing))
            .map(|(of, _)| of.clone())
    {
        things.remove(&oldest);
    }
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

#[cfg(test)]
mod tests {
    use alloy_primitives::U256;

    use super::*;

    #[test]
    fn the_oldest_places_are_forgotten_first() {
        let cursor = |number: u64| Cursor {
            number,
            hash: B256::from(U256::from(number)),
        };
        let mut memory = Memory::default();
        let all = MOST as u64 + 5;
        let notes = (0..all).map(|of| Note::Cursor(format!("tail {of}"), cursor(of)));
        memory.keep(notes.collect());
        assert_eq!(memory.cursors.len(), MOST);
        assert_eq!(memory.cursor("tail 4"), None);
        assert_eq!(memory.cursor("tail 5"), Some(cursor(5)));
    }

    #[test]
    fn a_look_at_an_older_block_is_no_later_look() {
        let [old, new] = [1, 2].map(B256::repeat_byte);
        let mut memory = Memory::default();
        let ran = |block, code| vec![Note::Ran("a".into(), block, code)];
        memory.keep(ran(9, new));
        memory.keep(ran(5, old));
        assert_eq!(memory.ran("a", 10, old), Some((9, new)));
        assert_eq!(memory.ran("a", 10, new), None, "the same code");
        assert_eq!(memory.ran("a", 8, old), None, "it was seen later");
    }
}
