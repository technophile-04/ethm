//! Asks live providers what the tests of `ethm-providers` ask, and records the
//! exchange for `ReplayRpc`.
//!
//! It goes through the code that a command goes through, so a recording has
//! the requests that are really sent. Each answer is held against what is known
//! of it before anything is written. With `--check` nothing is, and it is a
//! test of the providers as they are today.

#[path = "../../crates/ethm-query/tests/questions/mod.rs"]
mod commands;
#[path = "../../crates/ethm-providers/tests/questions/mod.rs"]
mod questions;

use std::{
    fs,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use ethm_providers::{
    AbiProvider, BlockRange, BlockRef, Called, ChainRpc, Code, ContractCall, EndpointError,
    EnsUniversal, Exchange, Fetch, Fetched, Labels, LiveRpc, LiveWeb, NameOrigin, NameProvider,
    NodeChoice, Pinned, Receipt, Recording, Resolution, ResolvedBy, Rpc, RpcCall, RpcError,
    Sourcify, StateOverrides, Transaction, UNIVERSAL_RESOLVER, Web,
};
use ethm_query::{Answer, QueryError};
use serde_json::{
    json,
    value::{RawValue, to_raw_value},
};

use crate::{Result, root};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The recordings to make: by default every one that needs no Anvil of our
    /// own. `local-calls` is of one that was just started. `local-deployed` and
    /// `local-upgraded` are of one on which the two scripts of
    /// `fixtures/artifacts/upgrade` ran, as its `foundry.toml` says.
    recordings: Vec<String>,
    /// Ask and compare, and write nothing.
    #[arg(long)]
    check: bool,
    /// Ask this node in place of the chain's own.
    #[arg(long, value_name = "URL")]
    rpc: Option<String>,
    /// Ask at this block, as if it was the newest. The node has to keep its
    /// state. So a recording can be made again when only the questions are
    /// others, and every number in it stays.
    #[arg(long, value_name = "NUMBER")]
    block: Option<u64>,
}

/// What is asked for one recording.
type Questions = fn(&Asked) -> Result;

/// Each recording: its name, its chain and its questions.
const RECORDINGS: [(&str, &str, Questions); 22] = [
    ("mainnet-calls", "mainnet", calls),
    ("mainnet-state", "mainnet", state),
    ("mainnet-names", "mainnet", names),
    ("mainnet-abis", "mainnet", abis),
    ("base-calls", "base", base),
    ("hoodi-block", "hoodi", block),
    ("local-calls", "local", local),
    ("mainnet-commands", "mainnet", commands_of_all_kinds),
    ("hoodi-show", "hoodi", newest_block),
    ("base-show", "base", newest_block),
    ("mainnet-pruned", "mainnet", busy_wallet),
    ("mainnet-delegated", "mainnet", delegated),
    ("mainnet-logs", "mainnet", |it| {
        happened(it, &commands::logs_on_mainnet())
    }),
    ("mainnet-changes", "mainnet", |it| {
        happened(it, &commands::changes_on_mainnet())
    }),
    ("base-changes", "base", |it| {
        happened(it, &commands::on_base())
    }),
    ("hoodi-changes", "hoodi", |it| {
        happened(it, &commands::on_hoodi())
    }),
    ("mainnet-sim", "mainnet", |it| {
        tried(it, &commands::simulations())?;
        reverted(it)
    }),
    ("base-sim", "base", |it| {
        tried(it, &commands::simulations_on_base())
    }),
    ("mainnet-verify", "mainnet", proven),
    // The node of mainnet refuses logs that name no contract. This one gives
    // them: --rpc https://rpc.mevblocker.io
    ("mainnet-topic", "mainnet", |it| {
        happened(it, &commands::logs_of_anybody())
    }),
    ("local-deployed", "local", |it| {
        of_a_project(it, &commands::ADDED)
    }),
    ("local-upgraded", "local", |it| {
        let sims = [commands::ADDED, commands::ADDED_SINCE].concat();
        of_a_project(it, &sims)
    }),
];

pub(crate) fn run(args: &Args) -> Result {
    for name in &args.recordings {
        if !RECORDINGS.iter().any(|(known, ..)| known == name) {
            return Err(format!("no recording is called {name}").into());
        }
    }
    for (name, chain, questions) in RECORDINGS {
        let wanted = match args.recordings.is_empty() {
            true => chain != "local",
            false => args.recordings.iter().any(|it| it == name),
        };
        if wanted {
            record(args, name, chain, questions).map_err(|error| format!("{name}: {error}"))?;
        }
    }
    Ok(())
}

fn record(args: &Args, name: &str, chain: &str, questions: Questions) -> Result {
    println!("{name}");
    let rpc_url = args.rpc.as_deref();
    let choice = NodeChoice::new(Some(chain.parse()?), rpc_url, |_| None)?;
    let recorder = Arc::new(Recorder::new(LiveRpc::new(choice.url())));
    let (profile, rpc) = choice.open_over(recorder.clone(), None)?;
    let chain_id = rpc.chain_id()?;
    let client = recorder.send(&[RpcCall {
        method: "web3_clientVersion",
        params: json!([]),
    }]);
    let client = client.into_iter().next().ok_or("no answer")??;
    let at = rpc.pin(args.block.map_or(BlockRef::Latest, BlockRef::Number))?;
    // The questions of a test start from the block, and not from the newest.
    recorder.forget();
    recorder.hold(at.number);
    let asked = Asked {
        rpc: Arc::new(rpc),
        recorder: recorder.clone(),
        at,
    };
    questions(&asked)?;

    let kept = recorder.kept.lock().map_err(|_| "a question panicked")?;
    let recording = Recording {
        node: recorder.name(),
        client: serde_json::from_str(client.get())?,
        chain_id,
        block: at.number,
        block_hash: at.hash.to_string(),
        exchanges: kept.exchanges.clone(),
        fetched: kept.fetched.clone(),
    };
    let bytes = recording.packed()?;
    println!(
        "  {} at block {}: {} questions, {:.1} KB from {}",
        profile.name,
        at.number,
        recording.exchanges.len() + recording.fetched.len(),
        bytes.len() as f64 / 1024.0,
        recording.client,
    );
    if !args.check {
        let directory = root().join("fixtures/rpc");
        fs::create_dir_all(&directory)?;
        fs::write(directory.join(format!("{name}.json.gz")), bytes)?;
    }
    Ok(())
}

/// What the questions are asked of.
struct Asked {
    rpc: Arc<Rpc>,
    recorder: Arc<Recorder>,
    at: Pinned,
}

impl Asked {
    /// An engine that was just started, with every answer recorded.
    fn engine(&self, chain_id: u64) -> ethm_query::Engine {
        let rpc = Rpc::new(self.recorder.clone(), None);
        commands::engine(rpc, self.recorder.clone(), chain_id)
    }

    /// Asks one question and prints how long it took, and how often the node
    /// was asked for it.
    fn timed<T>(&self, what: &str, ask: impl FnOnce() -> T) -> T {
        let before = self.recorder.round_trips();
        let start = Instant::now();
        let answer = ask();
        println!(
            "  {what}: {} ms, {} round trips",
            start.elapsed().as_millis(),
            self.recorder.round_trips() - before
        );
        answer
    }
}

/// Folds, and the same calls one by one.
fn calls(asked: &Asked) -> Result {
    let Asked { rpc, at, .. } = asked;
    let tokens = questions::tokens();
    let what = format!("{} calls in one fold", tokens.len());
    let folded = asked.timed(&what, || rpc.call_batch(&tokens, *at));
    same_alone(asked, &tokens, folded)?;

    let endings = questions::endings();
    let folded = asked.timed("calls that end in five ways", || {
        rpc.call_batch(&endings, *at)
    });
    same_alone(asked, &endings, folded)?;

    let somebody = questions::as_somebody();
    for called in asked.timed("calls with a caller", || rpc.call_batch(&somebody, *at)) {
        called?;
    }
    labels(asked, 1)
}

/// Holds the answers of a fold to those of each call by itself.
fn same_alone(
    asked: &Asked,
    calls: &[ContractCall],
    folded: Vec<std::result::Result<Called, ethm_providers::RpcFailure>>,
) -> Result {
    for (call, folded) in calls.iter().zip(folded) {
        if folded? != asked.rpc.call(call, asked.at)? {
            return Err(format!("{} says another thing in a fold", call.to).into());
        }
    }
    Ok(())
}

/// Every token of the built-in labels answers for its symbol, and every other
/// label has code. Nothing of it is recorded.
fn labels(asked: &Asked, chain_id: u64) -> Result {
    let before = asked.recorder.copy();
    let labels = Labels::open(chain_id, None, None)?;
    let tokens: Vec<_> = labels.tokens().collect();
    let symbol = |address| ContractCall::new(address, questions::SYMBOL);
    let calls: Vec<ContractCall> = tokens.iter().map(|it| symbol(it.address)).collect();
    let said = asked.timed(&format!("the symbols of {} labels", tokens.len()), || {
        asked.rpc.call_batch(&calls, asked.at)
    });
    for (label, said) in tokens.iter().zip(said) {
        let said = match said? {
            Called::Returned(said) => String::from_utf8_lossy(&said).into_owned(),
            Called::Reverted(_) => String::new(),
        };
        // Arbitrum's USDT renamed itself to `USD₮0`.
        if !said.contains(&label.name) && !said.contains("USD\u{20ae}0") {
            return Err(format!("{} does not call itself {}", label.address, label.name).into());
        }
    }
    asked.recorder.restore(before);
    Ok(())
}

/// What an account holds, what a call reads, what a transaction does, and logs
/// of a range that the node refuses at once.
fn state(asked: &Asked) -> Result {
    let Asked { rpc, at, .. } = asked;
    let (at, resolver) = (*at, UNIVERSAL_RESOLVER);
    rpc.pin(BlockRef::Hash(at.hash))?;
    rpc.balance(questions::VITALIK, at)?;
    rpc.nonce(questions::VITALIK, at)?;
    rpc.storage(resolver, questions::IMPLEMENTATION, at)?;
    rpc.code(questions::EMPTY, at)?;
    let read = [questions::decimals()];
    asked.timed("an access list", || rpc.access_lists(&read, at).remove(0))?;
    let simulated = asked.timed("a simulation", || {
        let as_it_is = StateOverrides::default();
        rpc.simulate(&questions::transactions(), &as_it_is, None, at)
    })?;
    if simulated.len() != 2 || simulated[0].logs.len() != 2 {
        return Err("the simulation has no ETH transfer beside the deposit".into());
    }

    let range = BlockRange {
        from: at.number + 1 - questions::WINDOW,
        to: at.number,
    };
    let mut filter = questions::new_owners();
    let halved = asked.timed("logs of any contract over 8 blocks", || {
        rpc.logs(&filter, range)
    })?;
    // The node takes the range in one when it is told whose logs they are.
    filter.addresses = halved.iter().map(|log| log.address).collect();
    filter.addresses.sort();
    filter.addresses.dedup();
    if filter.addresses.is_empty() {
        return Err("nothing got a new owner in these blocks, record again".into());
    }
    if rpc.logs(&filter, range)? != halved {
        return Err("the logs of the range are others when it is halved".into());
    }
    Ok(())
}

fn names(asked: &Asked) -> Result {
    let ens = EnsUniversal::over(asked.rpc.clone(), asked.recorder.clone());
    let at = BlockRef::At(asked.at);
    for (name, known) in questions::NAMES {
        let resolution = asked.timed(name, || ens.resolve(name, at))?;
        match resolution {
            Resolution::Found(found) => {
                let ResolvedBy::Ens { resolver, gateways } = &found.by else {
                    return Err("ENS gave a label".into());
                };
                println!("    {} by {resolver}, gateways {gateways:?}", found.address);
                if known.is_some_and(|known| known != found.address) {
                    return Err(format!("{name} is {}", found.address).into());
                }
            }
            Resolution::Nothing(why) if known.is_none() => println!("    nothing: {why}"),
            Resolution::Nothing(why) => return Err(format!("{name}: {why}").into()),
        }
    }
    let addresses = [questions::VITALIK, questions::EMPTY];
    let names = asked.timed("the names of two addresses", || ens.reverse(&addresses, at))?;
    if names != [Some("vitalik.eth".into()), None] {
        return Err(format!("the names are {names:?}").into());
    }
    Ok(())
}

fn abis(asked: &Asked) -> Result {
    let sourcify = Sourcify::over(asked.recorder.clone());
    for (address, expected, name) in [
        (
            questions::POOL_MANAGER,
            NameOrigin::PartialAbi,
            "PoolManager",
        ),
        (
            UNIVERSAL_RESOLVER,
            NameOrigin::Exact,
            "UpgradableUniversalResolverProxy",
        ),
    ] {
        let code = Code::new(asked.rpc.code(address, asked.at)?);
        let found = asked.timed(name, || sourcify.contract(1, address, &code))?;
        let found = found.ok_or_else(|| format!("Sourcify has no {name}"))?;
        println!(
            "    {:?}: {} functions, {} events, {} errors, {} files, {}",
            found.origin,
            found.abi.functions().count(),
            found.abi.events().count(),
            found.abi.errors().count(),
            found.files.len(),
            found.compiler,
        );
        if (found.origin, found.name.as_str()) != (expected, name) {
            return Err(format!("{address} is {} by {:?}", found.name, found.origin).into());
        }
    }
    let found = asked.timed("three selectors", || {
        sourcify.signatures(&questions::SELECTORS)
    })?;
    for signatures in found.values() {
        println!("    {}", signatures.join(" or "));
    }
    if found.len() != questions::SELECTORS.len() {
        return Err("a selector has no signature".into());
    }
    Ok(())
}

fn base(asked: &Asked) -> Result {
    let tokens = questions::tokens_on_base();
    let what = format!("{} calls in one fold", tokens.len());
    for called in asked.timed(&what, || asked.rpc.call_batch(&tokens, asked.at)) {
        called?;
    }
    labels(asked, 8453)
}

fn block(asked: &Asked) -> Result {
    let Asked { rpc, at, .. } = asked;
    let block = asked.timed("a block", || rpc.block(BlockRef::Hash(at.hash)))?;
    let receipts = asked.timed("its receipts", || rpc.block_receipts(*at))?;
    if block.transactions.len() != receipts.len() || receipts.is_empty() {
        return Err("the block has no receipt for each transaction, record again".into());
    }
    labels(asked, 560_048)
}

/// Each kind of question but the one for a block, asked twice: the second time
/// what was learned is there.
fn commands_of_all_kinds(asked: &Asked) -> Result {
    let engine = asked.engine(1);
    for target in commands::SHOWN {
        // By itself first, when nothing is known.
        let alone = asked.engine(1);
        for (time, engine) in [("cold", &alone), ("warm", &alone), ("after all", &engine)] {
            let what = format!("show {target}, {time}");
            asked.timed(&what, || patiently(|| commands::show(engine, target)))?;
        }
    }
    for calls in commands::calls() {
        let function = calls.calls[0]
            .as_ref()
            .map_err(String::clone)?
            .function
            .as_ref();
        let function = function.map_or("", |it| it.signature.as_str());
        let alone = asked.engine(1);
        for (time, engine) in [("cold", &alone), ("warm", &alone), ("after all", &engine)] {
            let what = format!("call {function}, {time}");
            asked.timed(&what, || patiently(|| commands::ask(engine, &calls)))?;
        }
    }
    let before = asked.recorder.copy();
    let hashes = [
        sent(asked, |sent, it| {
            let deposit = alloy_primitives::keccak256("Deposit(address,uint256)");
            let has = |topic| it.logs.iter().any(|log| log.topics.first() == Some(&topic));
            let is_small = sent.to.is_some() && it.logs.len() < 20;
            is_small && !sent.value.is_zero() && has(commands::V3_SWAP) && has(deposit)
        })?,
        sent(asked, |_, it| it.status.is_some_and(|it| it.is_zero()))?,
    ];
    asked.recorder.restore(before);
    for hash in hashes {
        for (time, engine) in [("cold", &asked.engine(1)), ("after all", &engine)] {
            asked.timed(&format!("show {hash}, {time}"), || {
                patiently(|| commands::show(engine, &hash))
            })?;
        }
    }
    Ok(())
}

/// Asks again when an answer went without names that somebody was too slow to
/// give. A test would miss them in the recording.
fn patiently(
    ask: impl Fn() -> std::result::Result<Answer, QueryError>,
) -> std::result::Result<Answer, QueryError> {
    let is_whole = |answer: &std::result::Result<Answer, QueryError>| {
        let missing = |note: &String| note.contains("in time") || note.contains("missing");
        matches!(answer, Ok(it) if !it.trust.notes.iter().any(missing))
    };
    let mut answer = ask();
    for _ in 0..5 {
        if is_whole(&answer) {
            break;
        }
        thread::sleep(Duration::from_secs(2));
        answer = ask();
    }
    answer
}

/// The newest transaction of the last blocks that is like this.
fn sent(asked: &Asked, is_it: impl Fn(&Transaction, &Receipt) -> bool) -> Result<String> {
    for number in (asked.at.number - 20..=asked.at.number).rev() {
        let block = asked.rpc.whole_block(BlockRef::Number(number))?;
        let mut all = block.block.transactions.iter().zip(block.receipts?);
        if let Some((sent, _)) = all.find(|(sent, receipt)| is_it(sent, receipt)) {
            return Ok(sent.hash.to_string());
        }
    }
    Err("no such transaction in the last blocks, record again".into())
}

fn newest_block(asked: &Asked) -> Result {
    let chain_id = asked.rpc.chain_id()?;
    asked.recorder.forget();
    let engine = asked.engine(chain_id);
    asked.timed("show latest", || commands::show(&engine, "latest"))?;
    asked.timed("show finalized", || commands::show(&engine, "finalized"))?;
    Ok(())
}

/// A wallet whose older transactions this node cannot find.
fn busy_wallet(asked: &Asked) -> Result {
    let target = commands::SHOWN[3];
    let answer = asked.timed(&format!("show {target}"), || {
        patiently(|| commands::show(&asked.engine(1), target))
    })?;
    let ethm_query::Data::Wallet(card) = answer.data else {
        return Err("it is a wallet".into());
    };
    let older = card.activity.and_then(|it| it.older);
    match older == Some(ethm_query::Older::NotKept) {
        true => Ok(()),
        false => Err("ask a node that keeps the state of the last blocks only".into()),
    }
}

/// Wallets that run the code of a contract, and a transaction whose receipt the
/// node dropped.
fn delegated(asked: &Asked) -> Result {
    let engine = asked.engine(1);
    for target in commands::SHOWN_OF_WALLETS {
        for (time, engine) in [("cold", &asked.engine(1)), ("after all", &engine)] {
            let answer = asked.timed(&format!("show {target}, {time}"), || {
                // Its note of what is missing stays, however often it is asked.
                match target {
                    commands::WITHOUT_RECEIPT => commands::show(engine, target),
                    _ => patiently(|| commands::show(engine, target)),
                }
            })?;
            let is_it = match (target, &answer.data) {
                (commands::WITHOUT_RECEIPT, ethm_query::Data::Transaction(it)) => it.lacks_receipt,
                (commands::SIGNED, ethm_query::Data::Transaction(it)) => {
                    it.succeeded.is_some() && !it.authorizations.is_empty()
                }
                (_, ethm_query::Data::Transaction(it)) => {
                    it.succeeded.is_some() && it.delegate.is_some()
                }
                (_, ethm_query::Data::Wallet(it)) => it.storage.is_some_and(|it| it.is_empty()),
                (_, ethm_query::Data::Contract(it)) => it.storage.is_some_and(|it| !it.is_empty()),
                _ => false,
            };
            if !is_it {
                return Err(format!("{target} is not what it is asked for").into());
            }
        }
    }
    asked.timed("a record of more than a word", || {
        commands::ask(&engine, &commands::contenthash())
    })?;
    Ok(())
}

/// What happened in the last blocks, asked twice as the other commands are.
fn happened(asked: &Asked, questions: &[commands::About]) -> Result {
    let chain_id = asked.rpc.chain_id()?;
    asked.recorder.forget();
    let engine = asked.engine(chain_id);
    for about in questions {
        let alone = asked.engine(chain_id);
        for (time, engine) in [("cold", &alone), ("warm", &alone), ("after all", &engine)] {
            asked.timed(&format!("{about:?}, {time}"), || {
                patiently(|| commands::happened(engine, about))
            })?;
        }
    }
    Ok(())
}

/// What transactions would do.
fn tried(asked: &Asked, questions: &[ethm_query::SimAsked]) -> Result {
    let chain_id = asked.rpc.chain_id()?;
    asked.recorder.forget();
    let engine = asked.engine(chain_id);
    for sim in questions {
        let alone = asked.engine(chain_id);
        for (time, engine) in [("cold", &alone), ("warm", &alone), ("after all", &engine)] {
            let answer = asked.timed(&format!("sim, {time}"), || {
                patiently(|| commands::simulate(engine, sim, None))
            })?;
            let ethm_query::Data::Simulation(card) = answer.data else {
                return Err("it is a simulation".into());
            };
            if let ethm_query::Compared::Differ(all) = &card.compared {
                return Err(format!("two runs of {sim:?} differ: {all:?}").into());
            }
        }
    }
    Ok(())
}

/// A transaction that reverted, why it did, and which blocks moved a price.
fn reverted(asked: &Asked) -> Result {
    let is_named = |answer: &Answer| {
        let ethm_query::Data::Transaction(card) = &answer.data else {
            return false;
        };
        let replay = card.replay.as_ref();
        let error = replay.and_then(|it| match &it.ended {
            ethm_query::Ended::Reverted { error, .. } => error.as_ref(),
            _ => None,
        });
        // One with a name of its own, a call below the first.
        error.is_some_and(|it| it.name != "Error" && it.name != "Panic")
            && replay.is_some_and(|it| it.path.len() > 1)
    };
    let engine = asked.engine(1);
    let answer = commands::show(&engine, commands::FAILED);
    if !answer.as_ref().is_ok_and(&is_named) {
        let before = asked.recorder.copy();
        let other = sent(asked, |sent, it| {
            it.status.is_some_and(|it| it.is_zero())
                && commands::show(&engine, &sent.hash.to_string()).is_ok_and(|it| is_named(&it))
        });
        asked.recorder.restore(before);
        return Err(format!(
            "the node cannot replay FAILED in crates/ethm-query/tests/questions any more: write {} there",
            other?
        )
        .into());
    }
    let ways = [
        commands::WhyAsked::Transaction(commands::FAILED.into()),
        commands::why_the_price(),
    ];
    for engine in [&asked.engine(1), &engine] {
        asked.timed("show a transaction that reverted", || {
            patiently(|| commands::show(engine, commands::FAILED))
        })?;
        for way in &ways {
            asked.timed(&format!("why {way:?}"), || {
                patiently(|| commands::why(engine, way))
            })?;
        }
    }
    Ok(())
}

/// Calls and a simulation on state that is held against the header of the
/// block: each by itself, and then one after the other.
fn proven(asked: &Asked) -> Result {
    asked.recorder.forget();
    let state = |trusted| commands::proven_state(asked.recorder.clone(), trusted);
    let ask = |what: &str, engine: &ethm_query::Engine, state: &ethm_state::State, at: usize| {
        let getters = ethm_registry::Getters::default();
        let proofs = ethm_query::Proofs {
            state,
            getters: &getters,
        };
        let calls = commands::proven_calls();
        let newest = commands::newest(&ethm_query::NoHandles);
        asked.timed(&format!("question {at} with proofs, {what}"), || {
            patiently(|| match calls.get(at) {
                Some(calls) => engine.call(calls, Some(state), &newest),
                None => {
                    let swap = commands::sim(commands::SWAP, commands::VITALIK, &[]);
                    commands::simulate(engine, &swap, Some(proofs))
                }
            })
        })
    };
    for trusted in [Some(asked.at.hash), None] {
        let (engine, kept) = (asked.engine(1), state(trusted));
        for at in 0..=commands::proven_calls().len() {
            ask("cold", &asked.engine(1), &state(trusted), at)?;
            ask("after all", &engine, &kept, at)?;
        }
    }
    Ok(())
}

/// What somebody asks of a proxy of their own project.
fn of_a_project(asked: &Asked, sims: &[(&str, &str)]) -> Result {
    let chain_id = asked.rpc.chain_id()?;
    asked.recorder.forget();
    let project = root().join(commands::UPGRADE);
    let mut failed = None;
    commands::of_a_proxy(sims, &mut |what, ask| {
        let rpc = Rpc::new(asked.recorder.clone(), None);
        let web = asked.recorder.clone();
        let engine = commands::engine_in(Some(&project), rpc, web, chain_id);
        let answer = asked.timed(what, || ask(&engine));
        // Nobody can ask for the step before there is one.
        let is_known = |error: &QueryError| matches!(error, QueryError::Usage(_));
        if let Err(error) = answer
            && !is_known(&error)
        {
            failed = Some(format!("{what}: {error}"));
        }
    });
    match failed {
        Some(failed) => Err(failed.into()),
        None => Ok(()),
    }
}

/// Anvil has no `Multicall3` unless it forks a chain that has it.
fn local(asked: &Asked) -> Result {
    let calls = questions::tokens();
    for called in asked.timed("calls with nothing to fold them", || {
        asked.rpc.call_batch(&calls, asked.at)
    }) {
        called?;
    }
    asked.rpc.block(BlockRef::Hash(asked.at.hash))?;
    asked.rpc.block_receipts(asked.at)?;
    Ok(())
}

/// A live node and the live web, and everything they said.
struct Recorder {
    node: LiveRpc,
    kept: Mutex<Kept>,
    /// The number of the block that stays the newest. Each question is kept
    /// once, so `latest` can only be one block in a recording.
    newest: Mutex<Option<u64>>,
}

#[derive(Clone, Default)]
struct Kept {
    exchanges: Vec<Exchange>,
    fetched: Vec<Fetched>,
    round_trips: usize,
}

impl Recorder {
    fn new(node: LiveRpc) -> Self {
        Self {
            node,
            kept: Mutex::default(),
            newest: Mutex::default(),
        }
    }

    /// Answers for the newest block with this one from here on.
    fn hold(&self, number: u64) {
        *self.newest.lock().expect("nothing panics with it") = Some(number);
    }

    fn copy(&self) -> Kept {
        self.kept.lock().expect("nothing panics with it").clone()
    }

    fn restore(&self, kept: Kept) {
        *self.kept.lock().expect("nothing panics with it") = kept;
    }

    fn forget(&self) {
        self.restore(Kept::default());
    }

    fn round_trips(&self) -> usize {
        self.copy().round_trips
    }
}

impl ChainRpc for Recorder {
    fn name(&self) -> String {
        self.node.name()
    }

    fn is_public(&self) -> bool {
        self.node.is_public()
    }

    /// What was asked once is given again, as the recording will.
    fn send(&self, calls: &[RpcCall]) -> Vec<std::result::Result<Box<RawValue>, RpcError>> {
        let newest = *self.newest.lock().expect("nothing panics with it");
        let mut sent = calls.to_vec();
        let params = sent.iter_mut().filter_map(|it| it.params.as_array_mut());
        for param in params.flatten().filter(|it| *it == "latest") {
            if let Some(number) = newest {
                *param = json!(format!("{number:#x}"));
            }
        }
        let is_it =
            |it: &Exchange, call: &RpcCall| it.method == call.method && it.params == call.params;
        let known = self.copy().exchanges;
        let known = calls
            .iter()
            .map(|call| known.iter().find(|it| is_it(it, call)));
        let known: Vec<Option<Exchange>> = known.map(Option::<&_>::cloned).collect();
        let is_open = |(_, known): &(RpcCall, &Option<Exchange>)| known.is_none();
        let open: Vec<RpcCall> = sent
            .into_iter()
            .zip(&known)
            .filter(is_open)
            .map(|(call, _)| call)
            .collect();
        let mut heard = match open.is_empty() {
            true => Vec::new(),
            false => self.node.send(&open),
        }
        .into_iter();
        let mut answers = Vec::new();
        for known in known {
            answers.push(match known {
                None => heard.next().expect("each call has an answer"),
                Some(Exchange {
                    error: Some(error), ..
                }) => Err(error),
                Some(it) => Ok(it
                    .result
                    .unwrap_or_else(|| to_raw_value(&()).expect("null is JSON"))),
            });
        }
        let mut kept = self.kept.lock().expect("nothing panics with it");
        kept.round_trips += 1;
        for (call, answer) in calls.iter().zip(&answers) {
            // A node that was only away for a moment is asked again.
            let is_away = matches!(answer, Err(RpcError::Silent(_) | RpcError::Status(_)));
            if is_away || kept.exchanges.iter().any(|it| is_it(it, call)) {
                continue;
            }
            kept.exchanges.push(Exchange {
                method: call.method.into(),
                params: call.params.clone(),
                result: answer.as_ref().ok().cloned(),
                error: answer.as_ref().err().cloned(),
            });
        }
        answers
    }
}

impl Web for Recorder {
    /// What was fetched once is given again, as the recording will. So a
    /// repository that is slow today is waited for once.
    fn fetch(&self, fetch: &Fetch) -> std::result::Result<(u16, Vec<u8>), EndpointError> {
        let is_it = |it: &Fetched| it.url == fetch.url && it.body == fetch.body;
        if let Some(it) = self.copy().fetched.iter().find(|it| is_it(it)) {
            return Ok((it.status, it.answer.clone().into_bytes()));
        }
        let (status, answer) = LiveWeb.fetch(fetch)?;
        let mut kept = self.kept.lock().expect("nothing panics with it");
        if !kept.fetched.iter().any(is_it) {
            kept.fetched.push(Fetched {
                url: fetch.url.clone(),
                body: fetch.body.clone(),
                status,
                answer: String::from_utf8_lossy(&answer).into_owned(),
            });
        }
        Ok((status, answer))
    }
}
