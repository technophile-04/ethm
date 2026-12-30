//! Recorded chains, for each test here.

use std::{path::PathBuf, sync::Arc};

use ethm_state::{FixtureBackend, Network, RecordedHead, State, StateBackend, Store, TrustedHead};
use ethm_views::{ViewCall, function};

fn dir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/chains")
        .join(name)
}

fn network(name: &str) -> Network {
    name.split('-').next().unwrap().parse().unwrap()
}

/// A recording, which a test only reads.
pub(crate) fn recording(name: &str) -> Arc<FixtureBackend> {
    Arc::new(FixtureBackend::open(dir(name), network(name)).unwrap())
}

/// The state of a recording, from any backend, trusting any source.
pub(crate) fn state(
    chain: &Arc<FixtureBackend>,
    network: Network,
    backend: Arc<dyn StateBackend>,
    trust: Arc<dyn TrustedHead>,
) -> State {
    // A recording is not live, so nothing is written here.
    State::new(
        network,
        backend,
        trust,
        chain.clone(),
        Store::new("/nowhere"),
    )
}

/// The state of a recording that is trusted.
pub(crate) fn trusted(chain: &Arc<FixtureBackend>, network: Network) -> State {
    let head = Arc::new(RecordedHead(chain.clone()));
    state(chain, network, chain.clone(), head)
}

/// A call, written as `cast` takes it.
pub(crate) fn call(target: &str, signature: &str, args: &[&str]) -> ViewCall {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let function = function(signature, args.len(), None).unwrap();
    ViewCall::new(target.parse().unwrap(), function, &args).unwrap()
}
