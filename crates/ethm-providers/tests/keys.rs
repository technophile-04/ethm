//! What is built in needs no key, and asks nobody that was not chosen.

mod common;
mod questions;

use std::sync::{Arc, Mutex};

use common::replay;
use ethm_providers::{
    AbiProvider, BlockRef, Code, EndpointError, EnsUniversal, Fetch, NameProvider, ReplayRpc, Rpc,
    Sourcify, Web,
};

/// The web of a recording, and every URL that was asked of it.
struct Seen(Arc<ReplayRpc>, Mutex<Vec<String>>);

impl Web for Seen {
    fn fetch(&self, fetch: &Fetch) -> Result<(u16, Vec<u8>), EndpointError> {
        self.1.lock().unwrap().push(fetch.url.clone());
        self.0.fetch(fetch)
    }
}

/// Runs what is built in with no variable set for it, and holds every URL to
/// a list. A key would have to be in one, or be asked of the environment.
#[test]
fn every_built_in_provider_answers_without_a_key() {
    let (node, at) = replay("mainnet-abis");
    let address = questions::POOL_MANAGER;
    let code = Rpc::new(node.clone(), None).code(address, at).unwrap();
    let web = Arc::new(Seen(node, Mutex::default()));
    let sourcify = Sourcify::over(web.clone());
    let found = sourcify.contract(1, address, &Code::new(code)).unwrap();
    assert!(found.is_some());
    let found = sourcify.signatures(&questions::SELECTORS).unwrap();
    assert_eq!(found.len(), 3);
    let urls = web.1.lock().unwrap().clone();
    assert_eq!(
        urls,
        [
            format!(
                "https://sourcify.dev/server/v2/contract/1/{address}?fields=abi,proxyResolution,compilation,sources,runtimeBytecode.onchainBytecode"
            ),
            "https://api.4byte.sourcify.dev/signature-database/v1/lookup?function=0x34fcd5be,0x5212cba1&event=0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef".into(),
        ]
    );

    let (node, at) = replay("mainnet-names");
    let web = Arc::new(Seen(node.clone(), Mutex::default()));
    let ens = EnsUniversal::over(Arc::new(Rpc::new(node, None)), web.clone());
    for (name, _) in questions::NAMES {
        ens.resolve(name, BlockRef::At(at)).unwrap();
    }
    // The gateway is the one that the resolver names.
    let urls = web.1.lock().unwrap().clone();
    assert_eq!(urls, ["https://ccip-v3.ens.xyz"; 2]);
}
