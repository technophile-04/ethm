//! An engine over a recording.

#![allow(dead_code, reason = "each test file needs a part of it")]

pub(crate) mod node;

use std::{fs, path::Path, sync::Arc};

use ethm_providers::{ReplayRpc, Rpc};
use ethm_query::Engine;

/// The recording, and an engine that knows nothing but what it asks of it.
pub(crate) fn engine(name: &str) -> (Engine, Arc<ReplayRpc>) {
    changed(name, str::to_owned)
}

/// The same, over a recording whose text was changed.
pub(crate) fn changed(name: &str, change: impl FnOnce(&str) -> String) -> (Engine, Arc<ReplayRpc>) {
    let file = format!("../../fixtures/rpc/{name}.json");
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
    let text = change(&fs::read_to_string(file).unwrap());
    let replay = Arc::new(ReplayRpc::new(serde_json::from_str(&text).unwrap()));
    let chain_id = replay.recording().chain_id;
    let rpc = Rpc::new(replay.clone(), None);
    let engine = crate::questions::engine(rpc, replay.clone(), chain_id);
    (engine, replay)
}

/// The round trips that `ask` takes.
pub(crate) fn round_trips<T>(replay: &ReplayRpc, ask: impl FnOnce() -> T) -> (T, usize) {
    let before = replay.asked().len();
    let answer = ask();
    (answer, replay.asked().len() - before)
}
