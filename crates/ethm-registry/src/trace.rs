//! Key Hints from running a block's transactions again.
//!
//! Some keys are in no log and in no calldata: a contract read them from
//! storage or computed them. Only a run shows them, as the bytes that went
//! into `KECCAK256`. A node runs the transaction, and what it says is hashed
//! again here. So a node can leave a preimage out and can not make one up.

use std::{collections::BTreeMap, fs, path::PathBuf, time::Duration};

use alloy_primitives::{B256, Bytes, U256};
use ethm_core::{BlockInput, HintSet, KeyHint, LayoutSet, prepare};
use ethm_providers::{Endpoint, in_parallel};
use ethm_state::BackendError;
use serde_json::{Value, json};

use crate::{
    archive::keep_by_slot,
    registry::Pinned,
    tree::{LocalTree, RegistryError, path},
};

/// How long a node may take for one transaction.
const RUN: Duration = Duration::from_secs(60);

/// Gives every `KECCAK256` input of a run once. In JavaScript because every
/// client that traces runs it, and none names a tracer of its own for this
/// that the others have. It leaves out what [`inputs_of`] would drop.
const TRACER: &str = "{seen:{},step:function(log){if(log.op.toString()=='KECCAK256'){\
var from=log.stack.peek(0).valueOf(),size=log.stack.peek(1).valueOf();\
if(size>=32&&size<=1024){this.seen[toHex(log.memory.slice(from,from+size))]=1}}},\
fault:function(){},result:function(){return Object.keys(this.seen)}}";

/// Who runs a transaction again.
pub trait TraceSource: Send + Sync {
    /// The scheme and host of a node, or the name of a recording.
    fn name(&self) -> String;

    /// What the transaction hashed, in any order. Nothing about it is
    /// trusted.
    fn hash_inputs(&self, transaction: B256) -> Result<Vec<Bytes>, BackendError>;
}

/// A node that answers `debug_traceTransaction`.
pub struct TraceNode(Endpoint);

impl TraceNode {
    /// The node at `url`.
    pub fn new(url: &str) -> Self {
        Self(Endpoint::new(url).within(RUN))
    }
}

/// The longest input that is taken. A longer one is no key with its slot.
const LONGEST: usize = 1024;

/// The byte strings in the answer of the tracer, without those over
/// [`LONGEST`]: a node need not run the tracer it was given.
fn inputs_of(answer: Value) -> Option<Vec<Bytes>> {
    let mut inputs: Vec<Bytes> = serde_json::from_value(answer).ok()?;
    inputs.retain(|input| input.len() <= LONGEST);
    Some(inputs)
}

impl TraceSource for TraceNode {
    fn name(&self) -> String {
        self.0.name().into()
    }

    fn hash_inputs(&self, transaction: B256) -> Result<Vec<Bytes>, BackendError> {
        let how = json!({ "tracer": TRACER, "timeout": format!("{}s", RUN.as_secs()) });
        let what = format!("a trace of transaction {transaction}");
        let params = json!([transaction, how]);
        let answer = self.0.call("debug_traceTransaction", params, &what)?;
        inputs_of(answer).ok_or_else(|| {
            BackendError::NotFound(format!(
                "{} runs no tracer that lists hash inputs",
                self.name()
            ))
        })
    }
}

/// Answers of a node on disk: `traces/<transaction>.json`.
pub struct RecordedTraces(PathBuf);

impl RecordedTraces {
    /// The recording in `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self(dir.into())
    }
}

impl TraceSource for RecordedTraces {
    fn name(&self) -> String {
        let name = self.0.file_name().unwrap_or(self.0.as_os_str());
        format!("recording {}", name.to_string_lossy())
    }

    fn hash_inputs(&self, transaction: B256) -> Result<Vec<Bytes>, BackendError> {
        let file = self.0.join("traces").join(format!("{transaction}.json"));
        let answer = fs::read(file).ok();
        answer
            .and_then(|bytes| inputs_of(serde_json::from_slice(&bytes).ok()?))
            .ok_or_else(|| {
                BackendError::NotFound(format!(
                    "the recording does not hold a trace of transaction {transaction}"
                ))
            })
    }
}

/// What the runs of one block gave.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Traced {
    /// The written slots that had no place before.
    pub open: usize,
    /// The transactions that were run again.
    pub runs: usize,
    /// The slots that have a Key Hint now.
    pub found: usize,
    /// The runs no source gave, each with the reason.
    pub missing: Vec<String>,
}

/// Runs those of a block's `transactions` again that wrote a slot nothing
/// else places, and keeps the Key Hints they give: beside the block, and by slot
/// for every block after it.
///
/// `registry` is what the tree published last. Its recipes and Key Hints are
/// tried first, so a slot they place costs no run.
pub fn collect_hints(
    tree: &LocalTree,
    registry: Option<&Pinned>,
    source: &dyn TraceSource,
    block: &BlockInput,
    transactions: &[B256],
) -> Result<Traced, RegistryError> {
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let mut prepared = prepare(block, &layouts, &none);
    if let Some(registry) = registry {
        let supplied = registry.supplied(&prepared.unplaced())?;
        prepared = prepared.hinted(supplied);
    }
    let open = prepared.unplaced();
    let open = open.slots();
    let mut wrote: BTreeMap<u64, Vec<U256>> = BTreeMap::new();
    for account in block.change_list().accounts() {
        for slot in &account.storage_changes {
            if !open.contains(&(account.address, slot.slot)) {
                continue;
            }
            for change in &slot.changes {
                let of = wrote.entry(change.block_access_index.0).or_default();
                of.push(slot.slot);
            }
        }
    }
    // By block access index, 0 is before the transactions, and the one after
    // the last is after them. No transaction shows what the system hashed.
    let runs: Vec<(B256, Vec<U256>)> = wrote
        .into_iter()
        .filter_map(|(index, slots)| {
            let position = usize::try_from(index.checked_sub(1)?).ok()?;
            Some((*transactions.get(position)?, slots))
        })
        .collect();
    let mut traced = Traced {
        open: open.len(),
        runs: runs.len(),
        ..Traced::default()
    };
    let mut found: BTreeMap<U256, KeyHint> = BTreeMap::new();
    let answers = in_parallel(&runs, |(transaction, slots)| {
        let all = HintSet::from_preimages(block, &source.hash_inputs(*transaction)?);
        let hints = all.hints().iter();
        let of_run = hints.filter(|hint| slots.contains(&hint.slot())).cloned();
        Ok::<_, BackendError>(of_run.collect::<Vec<_>>())
    });
    for ((transaction, _), answer) in runs.iter().zip(answers) {
        match answer {
            Ok(hints) => {
                for hint in hints {
                    found.entry(hint.slot()).or_insert(hint);
                }
            }
            Err(error) => traced.missing.push(format!("{transaction}: {error}")),
        }
    }
    traced.found = found.len();
    if found.is_empty() {
        return Ok(traced);
    }

    let new: Vec<KeyHint> = found.into_values().collect();
    let file = path::traced(block.chain_id(), block.hash());
    let before = match tree.read(&file)? {
        Some(bytes) => {
            HintSet::decode(&bytes).map_err(|error| RegistryError::invalid(&file, error))?
        }
        None => HintSet::default(),
    };
    let all = before.with(HintSet::new(new.clone()));
    if all != before {
        tree.write(&file, &all.encode())?;
    }
    keep_by_slot(tree, new)?;
    Ok(traced)
}
