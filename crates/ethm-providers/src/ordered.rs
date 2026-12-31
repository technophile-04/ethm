//! Logs that came in several answers, as those of one chain.

use std::collections::{BTreeMap, btree_map::Entry};

use alloy_primitives::B256;

use crate::answers::Log;

/// Logs in the order of their places, each once.
///
/// A node can replace blocks while it answers, and between two answers. So
/// whatever puts logs together does it here, and none takes the place of
/// another: the parts of a range, the receipts of whole blocks, and what
/// several filters found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderedLogs {
    logs: BTreeMap<(u64, u64), Log>,
    /// The hash of each block that has one of them.
    hashes: BTreeMap<u64, B256>,
}

/// Why logs are not of one chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NotOneChain {
    /// A log is marked as one of a block that was replaced.
    #[error("one is of a block that was replaced, ask again")]
    Removed,
    /// Two are of two blocks with one number, or have one place and differ.
    #[error("two say another thing of one block, ask again")]
    Differ,
}

impl OrderedLogs {
    /// Adds logs in any order. One that is there already is there once.
    pub fn add(&mut self, logs: impl IntoIterator<Item = Log>) -> Result<(), NotOneChain> {
        for log in logs {
            if log.removed {
                return Err(NotOneChain::Removed);
            }
            let number: u64 = log.block_number.to();
            if *self.hashes.entry(number).or_insert(log.block_hash) != log.block_hash {
                return Err(NotOneChain::Differ);
            }
            match self.logs.entry((number, log.log_index.to())) {
                Entry::Occupied(known) if *known.get() != log => return Err(NotOneChain::Differ),
                Entry::Occupied(_) => {}
                Entry::Vacant(place) => {
                    place.insert(log);
                }
            }
        }
        Ok(())
    }

    /// The logs by the number of their block and their index in it.
    pub fn into_places(self) -> BTreeMap<(u64, u64), Log> {
        self.logs
    }

    /// The logs, the oldest first.
    pub fn into_logs(self) -> Vec<Log> {
        self.logs.into_values().collect()
    }
}
