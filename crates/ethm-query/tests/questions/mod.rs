//! What is asked in the recordings of whole commands under `fixtures/rpc`.
//! `cargo xtask record-rpc` asks it of a live node, and the tests ask it of the
//! recording.

#![allow(dead_code, reason = "each user of this file needs a part of it")]

use std::{path::Path, sync::Arc};

use alloy_primitives::B256;
use ethm_providers::{
    AbiLookup, BlockRef, ChainId, ChainRpc, EnsUniversal, Labels, LocalArtifacts, NameProvider,
    Rpc, Sourcify, Web,
};
pub(crate) use ethm_query::WhyAsked;
use ethm_query::{
    Answer, Asked, BlockAt, BlocksAsked, CallText, Calls, DiffAsked, Engine, Function, Handles,
    Last, LogsAsked, LogsForm, NoHandles, OutputSelector, Proofs, QueryError, SimAsked, SourceWant,
    Sources, TailAsked, Target, TxText,
};
use ethm_state::{
    Chain, ChosenBlock, RpcUntrusted, SourcifyOver, State, Store, TrustedHead, VerifiedRpc,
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
pub(crate) const QUOTES: &str = include_str!("../../../../fixtures/calls/quotes.txt");

/// Calls that end in every other way: a reason, an error of the ABI, an error
/// that only a database knows, a line that is no call, and a value after all.
pub(crate) const ENDINGS: &str = include_str!("../../../../fixtures/calls/endings.txt");

/// An engine over one node, with everything else asked over `web`.
pub(crate) fn engine(rpc: Rpc, web: Arc<dyn Web>, chain_id: u64) -> Engine {
    engine_in(None, rpc, web, chain_id)
}

/// The same for somebody who is in the directory of a project.
pub(crate) fn engine_in(
    project: Option<&Path>,
    rpc: Rpc,
    web: Arc<dyn Web>,
    chain_id: u64,
) -> Engine {
    let rpc = Arc::new(rpc);
    let ens: Option<Arc<dyn NameProvider>> = match chain_id {
        1 => Some(Arc::new(EnsUniversal::over(rpc.clone(), web.clone()))),
        _ => None,
    };
    Engine::new(Sources {
        chain: ChainId(chain_id).profile(),
        rpc,
        abis: Arc::new(AbiLookup::new(
            Vec::new(),
            project.map(LocalArtifacts::new),
            vec![Box::new(Sourcify::over(web.clone()))],
            None,
        )),
        labels: Labels::open(chain_id, None, project).expect("a test reads the built-in labels"),
        ens,
        web: Some(web),
    })
}

/// Asks at the newest block, which a recording has only one of.
pub(crate) fn newest<'a>(handles: &'a dyn Handles) -> Asked<'a> {
    Asked {
        at: BlockRef::Latest.into(),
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
        calls: vec![Ok(CallText {
            target: target.into(),
            function: Some(Function {
                signature: signature.into(),
                args: args.iter().map(|it| (*it).to_owned()).collect(),
            }),
        })],
        ..Calls::default()
    }
}

pub(crate) fn quotes() -> Calls {
    Calls {
        calls: CallText::read_all(QUOTES),
        from: None,
        units: vec![(OutputSelector::Name("amountOut".into()), "USDC".into())],
    }
}

pub(crate) fn ask(engine: &Engine, calls: &Calls) -> Result<Answer, QueryError> {
    engine.call(calls, None, &newest(&NoHandles))
}

/// Contracts of each kind: a singleton with a partial match, a token behind a
/// proxy, a wallet found by its name, one found by its address that runs other
/// code, and a contract that asks a beacon whose code it runs.
pub(crate) const SHOWN: [&str; 5] = [
    POOL_MANAGER,
    "USDC",
    "vitalik.eth",
    "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045",
    "0x1acce0fAAAa064bCe5E460B7d4E844FdF9f5417f",
];

pub(crate) fn endings() -> Calls {
    Calls {
        calls: CallText::read_all(ENDINGS),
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

/// A wallet that runs the code of an account contract calls itself, by a
/// function that only that code has.
pub(crate) const CALLS_ITSELF: &str =
    "0x7c9dd3eef249d1142521fae79ee5775b385567627f4607d790b7ec7e4ece6ee7";
/// A transaction that carries signed authorizations (type 4).
pub(crate) const SIGNED: &str =
    "0xcadf944b44a32b029054202c06e61908943b4d3279909bde0ce2c0e24cc92593";
/// So old that the node has the transaction and no receipt of it.
pub(crate) const WITHOUT_RECEIPT: &str =
    "0x48bb7387985739b02109e8604c93d1b8cd0938831588f9e03c29529670bf77fe";

pub(crate) const WETH: &str = "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2";

/// What is shown of wallets that run the code of a contract, and of a
/// transaction whose receipt the node dropped.
pub(crate) const SHOWN_OF_WALLETS: [&str; 5] =
    [CALLS_ITSELF, SIGNED, WITHOUT_RECEIPT, VITALIK, WETH];

/// The record of an ENS name that has more bytes than a word.
pub(crate) fn contenthash() -> Calls {
    call(
        "0x231b0Ee14048e9dCcD1d247744d114a4EB5E8E63",
        "contenthash(bytes32)(bytes)",
        &["0xee6c4522aab0003e8d14cd40a6af439055fd2577951148c14b6cea9a53475835"],
    )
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
        call("WETH", "allowance", &["vitalik.eth", "Permit2"]),
        by_somebody(),
    ]
}

/// The first four bytes of the topic of `Swap` in Uniswap v3.
pub(crate) const V3_SWAP: B256 =
    alloy_primitives::b256!("c42079f94a6350d7e6235f29174924f928cc2ac818eb64fed8004e115fbcca67");

/// A question about what happened in some blocks.
#[derive(Clone, Debug)]
pub(crate) enum About {
    Logs(LogsAsked),
    Tail(TailAsked),
    Diff(DiffAsked),
}

/// Asks what happened, up to the newest block.
pub(crate) fn happened(engine: &Engine, about: &About) -> Result<Answer, QueryError> {
    let asked = newest(&NoHandles);
    match about {
        About::Logs(it) => engine.logs(it, None, &asked),
        About::Tail(it) => engine.tail(it, &asked),
        About::Diff(it) => engine.diff(it, &asked),
    }
}

pub(crate) fn last(count: u64) -> BlocksAsked {
    BlocksAsked {
        last: Some(Last::Blocks(count)),
        ..BlocksAsked::default()
    }
}

/// The logs of the last blocks, of which so many are shown.
pub(crate) fn logs(what: &[&str], blocks: u64, form: LogsForm, most: usize) -> LogsAsked {
    LogsAsked {
        what: what.iter().map(|it| (*it).to_owned()).collect(),
        blocks: last(blocks),
        form,
        most: Some(most),
        ..LogsAsked::default()
    }
}

pub(crate) fn by(fields: &[&str]) -> LogsForm {
    LogsForm::Groups(fields.iter().map(|it| (*it).to_owned()).collect())
}

pub(crate) fn tail(targets: &[&str], blocks: u64) -> About {
    About::Tail(TailAsked {
        targets: targets.iter().map(|it| (*it).to_owned()).collect(),
        blocks: last(blocks),
        since: None,
    })
}

pub(crate) fn diff(target: &str, blocks: u64) -> About {
    About::Diff(DiffAsked {
        target: target.into(),
        last: Some(Last::Blocks(blocks)),
        ..DiffAsked::default()
    })
}

/// How many blocks the questions about USDC look at.
pub(crate) const FEW: u64 = 5;

/// What was emitted on mainnet: every form of `logs`, and what it can pick by.
pub(crate) fn logs_on_mainnet() -> Vec<About> {
    let transfers = ["USDC", "Transfer"];
    let of = |form, most| logs(&transfers, FEW, form, most);
    [
        of(LogsForm::Net, 5),
        of(LogsForm::Events, 10),
        of(LogsForm::Events, 3),
        of(by(&["tx"]), 3),
        LogsAsked {
            by: Some("value".into()),
            ..of(by(&["to"]), 3)
        },
        LogsAsked {
            by: Some("value".into()),
            ..of(LogsForm::Events, 3)
        },
        LogsAsked {
            fields: vec![("to".into(), "PoolManager".into())],
            ..of(LogsForm::Events, 3)
        },
        LogsAsked {
            involving: Some("PoolManager".into()),
            ..logs(&["USDC", "WETH"], FEW, LogsForm::Net, 5)
        },
        // The same blocks by where they start.
        LogsAsked {
            blocks: BlocksAsked {
                from: Some(BlockAt::Back(FEW - 1)),
                ..BlocksAsked::default()
            },
            ..of(LogsForm::Net, 5)
        },
        logs(&["USDC"], FEW, LogsForm::Events, 10),
        logs(&["PoolManager", "Swap"], 10, by(&["id"]), 5),
    ]
    .map(About::Logs)
    .into()
}

/// What happened around contracts of mainnet, and what they say since.
pub(crate) fn changes_on_mainnet() -> Vec<About> {
    vec![
        tail(&[V3_POOL], 4),
        tail(&["PoolManager"], 2),
        diff("USDC", 10),
        diff(V3_POOL, 10),
    ]
}

/// On a chain whose headers commit to no Change List.
pub(crate) fn on_base() -> Vec<About> {
    vec![
        About::Logs(logs(&["USDC", "Transfer"], 3, LogsForm::Net, 5)),
        tail(&["USDC"], 2),
        diff("USDC", 10),
    ]
}

/// On a chain that serves Change Lists.
pub(crate) fn on_hoodi() -> Vec<About> {
    vec![tail(&[], 5), tail(&["BeaconDeposit"], 5)]
}

// --- What would happen, and why something did ---

pub(crate) const VITALIK: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";
pub(crate) const NOBODY: &str = "0x00000000000000000000000000000000deadbeef";

/// 0.1 ETH for USDC, by the router of Uniswap v3.
pub(crate) const SWAP: &str = "0x68b3465833fb72A70ecDF485E0e4C7bD8665Fc45 exactInputSingle((address,address,uint24,address,uint256,uint256,uint160)) (0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2,0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48,500,0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045,100000000000000000,1,0) --value 0.1ether";
/// The same for more USDC than anybody gives.
pub(crate) const TOO_LITTLE: &str = "0x68b3465833fb72A70ecDF485E0e4C7bD8665Fc45 exactInputSingle((address,address,uint24,address,uint256,uint256,uint160)) (0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2,0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48,500,0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045,100000000000000000,99999999999999,0) --value 0.1ether";
/// Lets the market of OpenSea take every ape.
pub(crate) const EVERY_APE: &str = "0xBC4CA0EdA7647A8aB7C2061c2E118A18a936f13D setApprovalForAll 0x1E0049783F008A0085193E00003D00cd54003c71 true";
/// Two that need each other.
pub(crate) const BUNDLE: &str = include_str!("../../../../fixtures/calls/bundle.txt");

/// A transaction that reverted with an error of the contract's own. A node
/// that keeps no old state can replay it for some minutes only, so another one
/// comes here with a new recording: `cargo xtask record-rpc mainnet-sim` says
/// which.
pub(crate) const FAILED: &str =
    "0x0462b41819be42c0e865882fde4839ce27b682f7787aba673cf55af4f1dbff26";

pub(crate) fn sim(lines: &str, from: &str, overrides: &[&str]) -> SimAsked {
    SimAsked {
        transactions: TxText::read_all(lines).expect("a test writes them right"),
        from: Some(from.into()),
        overrides: overrides.iter().map(|it| (*it).to_owned()).collect(),
    }
}

/// What is tried on mainnet.
pub(crate) fn simulations() -> Vec<SimAsked> {
    vec![
        sim(SWAP, VITALIK, &[]),
        sim(TOO_LITTLE, VITALIK, &[]),
        sim(EVERY_APE, VITALIK, &[]),
        sim(BUNDLE, VITALIK, &[]),
        with_a_balance(),
        sim("--to USDC --value 5ether", NOBODY, &[]),
    ]
}

/// A transfer of what the sender has only by an override.
pub(crate) fn with_a_balance() -> SimAsked {
    let balance = format!("USDC.balanceOf({NOBODY})=1000e6");
    sim(
        &format!("USDC transfer {VITALIK} 1000e6"),
        NOBODY,
        &[&balance],
    )
}

/// What is tried on Base, whose rules only its node has.
pub(crate) fn simulations_on_base() -> Vec<SimAsked> {
    vec![sim("USDC approve Permit2 100e6", VITALIK, &[])]
}

// --- While somebody builds ---

/// The project that `cargo xtask record-rpc` deploys on Anvil, and who does.
pub(crate) const UPGRADE: &str = "fixtures/artifacts/upgrade";
pub(crate) const DEPLOYER: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";

/// What is tried on a proxy before it is used: by its owner and by nobody.
pub(crate) const ADDED: [(&str, &str); 2] = [
    ("CounterProxy add(uint256) 1", DEPLOYER),
    ("CounterProxy add(uint256) 1", NOBODY),
];
/// What only the code after the upgrade has, and the way back.
pub(crate) const ADDED_SINCE: [(&str, &str); 2] = [
    ("CounterProxy add(uint256,uint256) 2 3", DEPLOYER),
    ("CounterProxy upgradeTo Counter", DEPLOYER),
];

/// One question to an engine.
pub(crate) type Question<'a> = &'a dyn Fn(&Engine) -> Result<Answer, QueryError>;

/// Every question about the proxy of the project. Each one is asked by an
/// engine of its own, as nothing of a node on this machine is kept.
pub(crate) fn of_a_proxy(sims: &[(&str, &str)], ask: &mut dyn FnMut(&str, Question<'_>)) {
    const PROXY: &str = "CounterProxy";
    ask("show", &|engine| show(engine, PROXY));
    ask("source", &|engine| {
        engine.source(PROXY, &SourceWant::Files, &newest(&NoHandles))
    });
    for read in ["count", "step"] {
        ask(read, &|engine| ask_of(engine, PROXY, read));
    }
    // The blocks that there are, and those since the last one before an upgrade.
    for last in [None, Some(Last::Blocks(2))] {
        ask("diff", &|engine| {
            let asked = DiffAsked {
                target: PROXY.into(),
                last,
                ..DiffAsked::default()
            };
            happened(engine, &About::Diff(asked))
        });
    }
    ask("logs", &|engine| {
        let asked = LogsAsked {
            what: vec![PROXY.into()],
            ..LogsAsked::default()
        };
        happened(engine, &About::Logs(asked))
    });
    ask("tail", &|engine| {
        let asked = TailAsked {
            targets: vec![PROXY.into()],
            ..TailAsked::default()
        };
        happened(engine, &About::Tail(asked))
    });
    ask("why", &|engine| {
        let call = CallText {
            target: PROXY.into(),
            function: Some(Function {
                signature: "count".into(),
                args: Vec::new(),
            }),
        };
        let blocks = BlocksAsked::default();
        why(engine, &WhyAsked::View { call, blocks })
    });
    for (line, from) in sims {
        ask(line, &|engine| {
            simulate(engine, &sim(line, from, &[]), None)
        });
    }
}

fn ask_of(engine: &Engine, target: &str, function: &str) -> Result<Answer, QueryError> {
    ask(engine, &call(target, function, &[]))
}

/// Which blocks moved the price of a pool.
pub(crate) fn why_the_price() -> WhyAsked {
    WhyAsked::View {
        call: CallText {
            target: V3_POOL.into(),
            function: Some(Function {
                signature: "slot0".into(),
                args: Vec::new(),
            }),
        },
        blocks: last(5),
    }
}

/// What one account was sent and sent on, of any token.
pub(crate) fn logs_of_anybody() -> Vec<About> {
    vec![About::Logs(LogsAsked {
        involving: Some(V2_PAIR.into()),
        ..logs(&["Transfer"], 20, LogsForm::Events, 10)
    })]
}

/// A quote that reads hundreds of slots.
pub(crate) fn a_long_quote() -> Calls {
    call(
        "UniswapV3QuoterV2",
        "quoteExactInputSingle",
        &["(WETH,USDC,1000ether,500,0)"],
    )
}

/// An amount, which is scaled by what the token says of itself.
pub(crate) fn a_balance() -> Calls {
    call("USDC", "balanceOf(address)(uint256)", &["PoolManager"])
}

/// What is called on proven state.
pub(crate) fn proven_calls() -> Vec<Calls> {
    vec![a_long_quote(), call(V3_POOL, "slot0", &[]), a_balance()]
}

/// The state of mainnet by proofs of this node, held against the block with
/// this hash, or against no block that anybody vouches for.
pub(crate) fn proven_state<N>(node: Arc<N>, trusted: Option<B256>) -> State
where
    N: ChainRpc + Web + 'static,
{
    let backend = Arc::new(VerifiedRpc::over(node.clone()));
    let trust: Arc<dyn TrustedHead> = match trusted {
        Some(hash) => Arc::new(ChosenBlock(hash)),
        None => Arc::new(RpcUntrusted),
    };
    let sources = Arc::new(SourcifyOver(node));
    State::new(
        Chain::Mainnet,
        backend,
        trust,
        sources,
        Store::new("/nowhere"),
    )
}

/// The simulation, on what a node says or on proven state.
pub(crate) fn simulate(
    engine: &Engine,
    asked: &SimAsked,
    proofs: Option<Proofs<'_>>,
) -> Result<Answer, QueryError> {
    engine.sim(asked, proofs, &newest(&NoHandles))
}

pub(crate) fn why(engine: &Engine, asked: &WhyAsked) -> Result<Answer, QueryError> {
    engine.why(asked, &newest(&NoHandles))
}
