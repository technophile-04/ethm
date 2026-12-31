//! What is asked in the recordings of whole commands under `fixtures/rpc`.
//! `cargo xtask record-rpc` asks it of a live node, and the tests ask it of the
//! recording.

#![allow(dead_code, reason = "each user of this file needs a part of it")]

use std::sync::Arc;

use alloy_primitives::B256;
use ethm_providers::{
    AbiLookup, BlockRef, ChainId, EnsUniversal, Labels, NameProvider, Rpc, Sourcify, Web,
};
use ethm_query::{
    Answer, Asked, CallText, Calls, Engine, Function, Handles, NoHandles, QueryError, Sources,
    Target,
};

/// Uniswap v4, whose source matches all but its metadata.
pub(crate) const POOL_MANAGER: &str = "0x000000000004444c5dc75cB358380D2e3dE08A90";
/// The pool of USDC and WETH at 0.05% of Uniswap v3.
pub(crate) const V3_POOL: &str = "0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640";
/// The pair of the same two on Uniswap v2.
pub(crate) const V2_PAIR: &str = "0xB4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc";
/// The pool of ETH and USDC at 0.05% of Uniswap v4.
pub(crate) const V4_POOL: &str =
    "0x21c67e77068de97969ba93d4aab21826d33ca12bb9f565d8496e8fda8a82ca27";

/// One quote for each of three pools.
pub(crate) const QUOTES: &str = "\
    UniswapV3QuoterV2 quoteExactInputSingle (WETH,USDC,10ether,500,0)\n\
    UniswapV3QuoterV2 quoteExactInputSingle (WETH,USDC,10ether,3000,0)\n\
    UniswapV3QuoterV2 quoteExactInputSingle (WETH,USDC,10ether,100,0)\n";

/// Calls that end in every other way: a reason, an error of the ABI, an error
/// that only a database knows, a line that is no call, and a value after all.
pub(crate) const ENDINGS: &str = "\
    USDC transfer(address,uint256)(bool) 0x00000000000000000000000000000000deadbeef 1\n\
    PoolManager unlock 0x\n\
    PoolManager settle()(uint256)\n\
    PoolManager nosuch 1\n\
    USDC decimals()(uint8)\n";

/// An engine over one node, with everything else asked over `web`.
pub(crate) fn engine(rpc: Rpc, web: Arc<dyn Web>, chain_id: u64) -> Engine {
    let rpc = Arc::new(rpc);
    let ens: Option<Arc<dyn NameProvider>> = match chain_id {
        1 => Some(Arc::new(EnsUniversal::over(rpc.clone(), web.clone()))),
        _ => None,
    };
    Engine::new(Sources {
        chain: ChainId(chain_id).profile(),
        rpc,
        abis: Arc::new(AbiLookup::new(
            None,
            None,
            vec![Box::new(Sourcify::over(web))],
            None,
        )),
        labels: Labels::open(chain_id, None, None).expect("a test reads the built-in labels"),
        ens,
    })
}

/// Asks at the newest block, which a recording has only one of.
pub(crate) fn newest<'a>(handles: &'a dyn Handles) -> Asked<'a> {
    Asked {
        at: BlockRef::Latest,
        handles,
        until: None,
    }
}

pub(crate) fn show(engine: &Engine, target: &str) -> Result<Answer, QueryError> {
    let target = Target::read(target).map_err(QueryError::Usage)?;
    engine.show(&target, &newest(&NoHandles))
}

pub(crate) fn call(target: &str, signature: &str, args: &[&str]) -> Calls {
    Calls {
        calls: vec![CallText {
            target: target.into(),
            function: Some(Function {
                signature: signature.into(),
                args: args.iter().map(|it| (*it).to_owned()).collect(),
            }),
        }],
        ..Calls::default()
    }
}

pub(crate) fn quotes() -> Calls {
    Calls {
        calls: CallText::read_all(QUOTES).unwrap(),
        from: None,
        units: vec![("amountOut".into(), "USDC".into())],
    }
}

pub(crate) fn ask(engine: &Engine, calls: &Calls) -> Result<Answer, QueryError> {
    engine.call(calls, &newest(&NoHandles))
}

/// Contracts of each kind: a singleton with a partial match, a token behind a
/// proxy, a wallet found by its name, one found by its address that runs other
/// code, and a contract that asks a beacon whose code it runs.
pub(crate) const SHOWN: [&str; 5] = [
    POOL_MANAGER,
    "USDC",
    "shivbhonde.eth",
    "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045",
    "0x1acce0fAAAa064bCe5E460B7d4E844FdF9f5417f",
];

pub(crate) fn endings() -> Calls {
    Calls {
        calls: CallText::read_all(ENDINGS).unwrap(),
        ..Calls::default()
    }
}

/// A transfer that only its holder can make.
pub(crate) fn by_somebody() -> Calls {
    Calls {
        from: Some("PoolManager".into()),
        ..call(
            "USDC",
            "transfer(address,uint256)(bool)",
            &["0x00000000000000000000000000000000deadbeef", "1"],
        )
    }
}

/// The calls of the tests.
pub(crate) fn calls() -> Vec<Calls> {
    vec![
        quotes(),
        endings(),
        call(V3_POOL, "slot0", &[]),
        call(V2_PAIR, "getReserves()(uint112,uint112,uint32)", &[]),
        call("UniswapV4StateView", "getSlot0", &[V4_POOL]),
        call("USDC", "balanceOf(address)(uint256)", &["PoolManager"]),
        call("USDC", "decimals()(uint8)", &[]),
        call("WETH", "allowance", &["shivbhonde.eth", "Permit2"]),
        by_somebody(),
    ]
}

/// The first four bytes of the topic of `Swap` in Uniswap v3.
pub(crate) const V3_SWAP: B256 =
    alloy_primitives::b256!("c42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67");
