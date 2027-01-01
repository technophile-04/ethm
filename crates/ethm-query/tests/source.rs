//! Whose source `source` shows, on a small chain that the test writes down.

mod common;
mod questions;

use std::sync::Arc;

use alloy_primitives::{Address, U256, address, keccak256};
use common::node::{Chain, Contract, Sources as Names};
use ethm_providers::{AbiLookup, ChainId, ChainRpc, Labels, NameOrigin, Rpc};
use ethm_query::{Data, Engine, NoHandles, SourcePart, SourceWant, Sources};
use questions::newest;

const PROXY: Address = address!("00000000000000000000000000000000000000bb");
const HOLDER: Address = address!("0000000000000000000000000000000000000001");

/// A proxy for the code `one`.
fn chain() -> Arc<Chain> {
    let slot = U256::from_be_bytes(keccak256("eip1967.proxy.implementation").0) - U256::ONE;
    Chain::new([
        (PROXY, Contract::new(b"proxy").slot(slot.into(), HOLDER)),
        (HOLDER, Contract::new(b"one")),
    ])
}

fn engine(chain: &Arc<Chain>) -> Engine {
    let names = Names(vec![
        (
            b"one"[..].into(),
            "One",
            "function one()",
            NameOrigin::Exact,
        ),
        (
            b"two"[..].into(),
            "Two",
            "function two()",
            NameOrigin::Exact,
        ),
    ]);
    let rpc: Arc<dyn ChainRpc> = chain.clone();
    let abis = AbiLookup::new(Vec::new(), None, vec![Box::new(names)], None);
    Engine::new(Sources {
        chain: ChainId(1).profile(),
        rpc: Arc::new(Rpc::new(rpc, None)),
        abis: Arc::new(abis),
        labels: Labels::open(1, None, None).unwrap(),
        ens: None,
        web: None,
    })
}

/// The code is asked for once to say what runs and once to look up its source.
/// A node that gives other code the second time, in the same block, would have
/// one contract named and the functions of another one shown.
#[test]
fn a_source_is_of_the_code_that_was_settled() {
    let ask =
        |engine: &Engine| engine.source(&PROXY.to_string(), &SourceWant::Abi, &newest(&NoHandles));
    let chain = chain();
    let engine = engine(&chain);
    let found = match ask(&engine).unwrap().data {
        Data::Source(found) => *found,
        other => panic!("{other:?}"),
    };
    assert_eq!(found.source.name, "One");
    let SourcePart::Abi(abi) = &found.part else {
        panic!("{:?}", found.part);
    };
    assert!(abi.to_string().contains("\"one\""), "{abi}");

    for second in [&b"two"[..], b""] {
        let codes = [&b"one"[..], second].map(|it| it.to_vec().into());
        chain.codes.lock().unwrap().insert(HOLDER, codes.into());
        let error = ask(&engine).unwrap_err().to_string();
        assert!(
            error.contains("says another thing of whose code"),
            "{error}"
        );
        assert!(
            chain.codes.lock().unwrap()[&HOLDER].is_empty(),
            "both were asked"
        );
    }
    assert!(ask(&engine).is_ok());
}
