//! What transactions would do, and why some did not, by what live nodes said
//! once. Each recording has the node's run, and the state that a run here
//! reads.

mod common;
mod questions;

use std::{slice, sync::Arc};

use alloy_primitives::{Address, B256, U256, address};
use common::{changed, engine, node, round_trips};
use ethm_core::Class;
use ethm_providers::{
    BlockRef, ChainRpc, Labels, NameProvider, ProviderError, ReplayRpc, Resolution, Resolved,
    ResolvedBy, Rpc, RpcCall, RpcError, Web,
};
use ethm_query::{
    Allowed, Answer, CallText, Compared, Data, Differs, Ended, Engine, HandleError, Handles, Meant,
    Money, NamedView, Proofs, QueryError, Reading, Returned, SimAsked, SimulationCard, Sources,
    Stopped, TransactionCard, TxText, ValueWord, WhyAsked, WhyCard,
};
use ethm_registry::Getters;
use ethm_state::State;
use ethm_views::Value;
use questions::{BUNDLE, EVERY_APE, FAILED, NOBODY, SWAP, TOO_LITTLE, VITALIK};
use serde_json::value::RawValue;

const SIM: &str = "mainnet-sim";
const VERIFY: &str = "mainnet-verify";
const USDC: Address = address!("a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48");
const WETH: Address = address!("c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2");
const ROUTER: Address = address!("68b3465833fb72a70ecdf485e0e4c7bd8665fc45");
const SENDER: Address = address!("d8da6bf26964af9d7eed9e03e53415d37aa96045");

fn card(answer: Answer) -> SimulationCard {
    match answer.data {
        Data::Simulation(card) => *card,
        other => panic!("{other:?}"),
    }
}

fn tried(engine: &Engine, sim: &SimAsked) -> SimulationCard {
    card(questions::simulate(engine, sim, None).unwrap())
}

/// A recording in which `with` changed each exchange of a method.
fn altered(
    name: &str,
    method: &str,
    with: impl Fn(&mut serde_json::Value),
) -> (Engine, Arc<ReplayRpc>) {
    changed(name, |text| {
        let mut all: serde_json::Value = serde_json::from_str(text).unwrap();
        let exchanges = all["exchanges"].as_array_mut().unwrap();
        exchanges
            .iter_mut()
            .filter(|it| it["method"] == method)
            .for_each(with);
        all.to_string()
    })
}

/// A recording whose node says another thing of its own run. What the run
/// here reads stays as it was.
fn said_otherwise(name: &str, with: impl Fn(&mut serde_json::Value)) -> (Engine, Arc<ReplayRpc>) {
    altered(name, "eth_simulateV1", |it| {
        if it["error"].is_null() {
            with(it);
        }
    })
}

/// Makes the node have no answer to this.
fn refuse(exchange: &mut serde_json::Value) {
    exchange["result"] = serde_json::Value::Null;
    exchange["error"] = serde_json::json!({ "refused": {
        "code": -32000, "message": "missing trie node", "data": null, "status": null } });
}

/// The first transaction of the node's run.
fn first(exchange: &mut serde_json::Value) -> &mut serde_json::Value {
    exchange
        .pointer_mut("/result/0/calls/0")
        .expect("it was run")
}

/// What an account gained of a token, in its smallest unit.
fn net(card: &SimulationCard, account: Address, token: Address) -> Option<String> {
    let of = card.moved.iter().find(|it| it.account.address == account)?;
    let mut sums = of.net.iter().filter_map(|it| match it {
        Money::Amount(it) => Some(it),
        _ => None,
    });
    let own = sums.find(|it| it.token.address == token)?;
    let sign = if own.negative { "-" } else { "" };
    Some(format!("{sign}{}", own.raw))
}

// --- What it says ---

#[test]
fn a_swap_says_what_moves_what_it_writes_and_that_two_runs_agree() {
    let (engine, replay) = engine(SIM);
    let sim = questions::sim(SWAP, VITALIK, &[]);
    let answer = questions::simulate(&engine, &sim, None).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Simulated);
    assert_eq!(answer.trust.basis, Some(ValueWord::Rpc));
    assert!(!answer.trust.is_strict(), "a node said all of it");
    let card = card(answer);

    assert_eq!(card.compared, Compared::Agree);
    let [swap] = &card.transactions[..] else {
        panic!("one was tried")
    };
    let Ended::Succeeded(Returned::Values(returned)) = &swap.ended else {
        panic!("{:?}", swap.ended)
    };
    let Value::Uint(bought) = returned[0].value else {
        panic!("{returned:?}")
    };
    assert_eq!(returned[0].name, "amountOut");
    assert_eq!(net(&card, SENDER, USDC), Some(bought.to_string()));
    let paid = net(&card, SENDER, Address::ZERO);
    assert_eq!(paid.as_deref(), Some("-100000000000000000"));
    assert_eq!(net(&card, ROUTER, WETH), None, "it keeps nothing");
    assert!(card.approvals.is_empty());

    let writes = card.writes.unwrap();
    let of = |token| writes.iter().filter(|it| it.account == token).count();
    assert_eq!((writes.len(), of(USDC), of(WETH)), (6, 2, 1));
    let weth = writes.iter().find(|it| it.account == WETH).unwrap();
    assert_eq!(
        weth.class(),
        Some(Class::Named),
        "its source is an exact match"
    );
    // The sender's balance is found by the keys that the run hashed.
    let of_sender = writes.iter().any(|it| {
        let path = it.storage().and_then(|it| it.path.as_ref());
        path.is_some_and(|it| {
            format!("{it:?}").contains("d8da6bf26964af9d7eed9e03e53415d37aa96045")
        })
    });
    assert!(of_sender, "{writes:?}");

    // What was learned is there for the next one. Three of these are under
    // way at the same time.
    let (_, trips) = round_trips(&replay, || tried(&engine, &sim));
    println!(
        "TRIPS {trips} {:?}",
        replay
            .asked()
            .iter()
            .rev()
            .take(trips)
            .map(|t| t
                .iter()
                .map(|c| c.method)
                .collect::<std::collections::BTreeSet<_>>())
            .collect::<Vec<_>>()
    );
    assert!(trips <= 6, "{trips} round trips");
}

/// An allowance is a thing that somebody signs away without seeing it move.
#[test]
fn what_is_allowed_is_said_in_words() {
    let (engine, _) = engine(SIM);
    let apes = tried(&engine, &questions::sim(EVERY_APE, VITALIK, &[]));
    let [approval] = &apes.approvals[..] else {
        panic!("{:?}", apes.approvals)
    };
    assert_eq!(approval.allowed, Allowed::EveryItem);
    assert_eq!(approval.owner.address, SENDER);
    assert!(apes.moved.is_empty());

    let both = tried(&engine, &questions::sim(BUNDLE, VITALIK, &[]));
    assert!(both.transactions.iter().all(|it| it.ended.is_success()));
    let [approval] = &both.approvals[..] else {
        panic!("{:?}", both.approvals)
    };
    assert_eq!(approval.spender.address, ROUTER);
    let Allowed::Some(Money::Amount(sum)) = &approval.allowed else {
        panic!("{:?}", approval.allowed)
    };
    assert_eq!(sum.scaled(), "50");
    // The second only goes through on what the first one left.
    assert_eq!(net(&both, SENDER, USDC).as_deref(), Some("-50000000"));
}

#[test]
fn a_revert_is_an_answer_with_its_reason() {
    let (engine, _) = engine(SIM);
    let card = tried(&engine, &questions::sim(TOO_LITTLE, VITALIK, &[]));
    let Ended::Reverted { error, .. } = &card.transactions[0].ended else {
        panic!("{:?}", card.transactions[0].ended)
    };
    let error = error.as_ref().unwrap();
    assert_eq!(error.name, "Error");
    assert_eq!(card.compared, Compared::Agree);
    assert!(card.moved.is_empty() && card.approvals.is_empty());
    assert_eq!(card.writes, Some(Vec::new()), "a revert leaves nothing");
}

/// The sender has no USDC. The getter says which slot the override is for.
#[test]
fn a_getter_can_be_taken_to_return_another_value() {
    let (engine, _) = engine(SIM);
    let card = tried(&engine, &questions::with_a_balance());
    assert!(card.transactions[0].ended.is_success());
    assert_eq!(card.spec.overrides(), 1);
    assert_eq!(net(&card, SENDER, USDC).as_deref(), Some("1000000000"));
    assert_eq!(card.compared, Compared::Agree);
}

#[test]
fn a_sender_without_the_money_is_told_how_much_is_missing() {
    let (engine, _) = engine(SIM);
    let card = tried(
        &engine,
        &questions::sim("--to USDC --value 5ether", NOBODY, &[]),
    );
    let Some(Stopped::NotEnough { has, value, .. }) = card.stopped else {
        panic!("{:?}", card.stopped)
    };
    assert!(has < value);
    assert!(card.transactions.is_empty());
}

// --- Two runs ---

/// Both are shown: a program that shows only one of the two hides that one of
/// them is wrong.
#[test]
fn a_difference_between_the_two_runs_is_in_the_answer() {
    let sim = questions::sim(SWAP, VITALIK, &[]);
    let differs = |with: fn(&mut serde_json::Value)| {
        let (engine, _) = said_otherwise(SIM, with);
        match tried(&engine, &sim).compared {
            Compared::Differ(all) => all.into_iter().map(|it| it.about).collect(),
            other => panic!("{other:?}"),
        }
    };
    let status: Vec<Differs> = differs(|it| {
        first(it)["status"] = "0x0".into();
        first(it)["returnData"] = "0x".into();
        first(it)["logs"] = serde_json::json!([]);
    });
    // That it ends in another way hides nothing else.
    assert_eq!(
        status,
        [
            Differs::Status,
            Differs::Returned,
            Differs::Events,
            Differs::Movements
        ]
    );
    let returned = differs(|it| {
        first(it)["returnData"] = format!("0x{:064x}", 7).into();
    });
    assert_eq!(returned, [Differs::Returned]);
    let events = differs(|it| {
        let logs = first(it)["logs"].as_array_mut().unwrap();
        // One that reverts has none.
        if let Some(swap) = logs.last_mut() {
            swap["data"] = format!("0x{}", "00".repeat(160)).into();
        }
    });
    assert_eq!(events, [Differs::Events]);
    // ETH that the node says somebody else got.
    let moved = differs(|it| {
        let logs = first(it)["logs"].as_array_mut().unwrap();
        if let Some(sent) = logs.first_mut() {
            sent["topics"][2] = format!("0x{:064x}", 0xbeef).into();
        }
    });
    assert!(moved.contains(&Differs::Movements), "{moved:?}");
    // The same move said twice is one, and another move beside it is not.
    // The EVM's own log is right here, so what contradicts it is the trace.
    let traced_beside_the_evm = |value: Option<u64>| {
        let (engine, _) = said_otherwise(SIM, |it| {
            let logs = first(it)["logs"].as_array_mut().unwrap();
            if let Some(mut sent) = logs.first().cloned() {
                sent["address"] = "0xfffffffffffffffffffffffffffffffffffffffe".into();
                if let Some(value) = value {
                    logs[0]["data"] = format!("0x{value:064x}").into();
                }
                logs.insert(0, sent);
            }
        });
        tried(&engine, &sim).compared
    };
    assert_eq!(traced_beside_the_evm(None), Compared::Agree);
    let Compared::Differ(all) = traced_beside_the_evm(Some(1)) else {
        panic!("1 wei beside 0.1 ETH")
    };
    assert!(all.iter().any(|it| it.about == Differs::Movements));
}

/// Only what the node ran and what this program ran is a transaction. That
/// one of the two could not send it is a difference, and no second one.
#[test]
fn a_sender_that_only_the_node_lets_pass_is_a_difference() {
    let (engine, _) = altered(SIM, "eth_simulateV1", |it| {
        if !it["error"].is_null() {
            it["error"] = serde_json::Value::Null;
            it["result"] = serde_json::json!([{ "calls": [{
                "status": "0x1", "returnData": "0x", "gasUsed": "0x5208", "logs": [] }] }]);
        }
    });
    let asked = questions::sim("--to USDC --value 5ether", NOBODY, &[]);
    let card = tried(&engine, &asked);
    assert_eq!(card.transactions.len(), 1);
    assert_eq!(card.stopped, None);
    let Compared::Differ(all) = &card.compared else {
        panic!("{:?}", card.compared)
    };
    assert_eq!((all[0].transaction, all[0].about), (0, Differs::Status));
    assert!(all[0].here.contains("cannot be sent"), "{all:?}");
}

/// What is known of a contract is known of its code. Under another code its
/// slots mean something else, and so do its decimals.
#[test]
fn a_contract_with_other_code_has_none_of_its_names() {
    let (_, replay) = engine(SIM);
    let exchanges = &replay.recording().exchanges;
    let code = exchanges.iter().find(|it| {
        it.method == "eth_getCode" && it.params[0].as_str() == Some(&format!("{WETH:#x}"))
    });
    let code: String = serde_json::from_str(code.unwrap().result.as_ref().unwrap().get()).unwrap();
    // A byte that no run comes to, so that both runs do what they did.
    let code = format!("{code}00");
    let (engine, _) = altered(SIM, "eth_simulateV1", |it| {
        let block = &mut it["params"][0]["blockStateCalls"][0];
        if block["stateOverrides"].is_null() {
            block["stateOverrides"] = serde_json::json!({ format!("{WETH:#x}"): { "code": code } });
        }
    });
    let of_weth = |card: SimulationCard| {
        let writes = card.writes.unwrap().into_iter();
        let mut of = writes.filter(|it| it.account == WETH);
        let class = of.next().unwrap().class();
        assert!(of.next().is_none());
        class
    };
    let taken = format!("code:WETH={code}");
    let other = tried(&engine, &questions::sim(SWAP, VITALIK, &[&taken]));
    assert_eq!(other.compared, Compared::Agree);
    assert_ne!(of_weth(other), Some(Class::Named));
    // It is a matter of this question, and not of the next one.
    let (engine, _) = common::engine(SIM);
    let swap = questions::sim(SWAP, VITALIK, &[]);
    assert_eq!(of_weth(tried(&engine, &swap)), Some(Class::Named));
}

/// Other code can return anything. What the ABI of the old one, a handle or
/// the question itself calls that is a guess.
#[test]
fn what_other_code_returns_has_no_names() {
    // It returns 42 in one word, whatever it is called with.
    let code = "0x602a60005260206000f3";
    let answer = format!("0x{:064x}", 42);
    let taken = format!("code:{ROUTER:#x}={code}");
    let typed = {
        let mut sim = questions::sim(SWAP, VITALIK, &[&taken]);
        let ethm_query::Does::Call(call) = &mut sim.transactions[0].does else {
            panic!("it is a call")
        };
        let function = call.function.as_mut().unwrap();
        function.signature = "exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))(uint256 amountOut)".into();
        sim
    };
    for sim in [questions::sim(SWAP, VITALIK, &[&taken]), typed] {
        let (engine, _) = said_otherwise(SIM, |it| {
            let block = &mut it["params"][0]["blockStateCalls"][0];
            if !block["stateOverrides"].is_null() {
                return;
            }
            block["stateOverrides"] =
                serde_json::json!({ format!("{ROUTER:#x}"): { "code": code } });
            let first = first(it);
            first["returnData"] = answer.clone().into();
            first["logs"] = serde_json::json!([]);
        });
        let card = tried(&engine, &sim);
        let Ended::Succeeded(Returned::Bytes(bytes)) = &card.transactions[0].ended else {
            panic!("{:?}", card.transactions[0].ended)
        };
        assert_eq!(bytes.to_string(), answer);
    }
}

#[test]
fn a_node_without_the_method_leaves_the_run_here() {
    let (engine, _) = said_otherwise(SIM, |it| {
        it["result"] = serde_json::Value::Null;
        it["error"] = serde_json::json!({ "refused": {
            "code": -32601, "message": "the method eth_simulateV1 does not exist",
            "data": null, "status": null } });
    });
    let card = tried(&engine, &questions::sim(SWAP, VITALIK, &[]));
    let Compared::OnlyHere(why) = &card.compared else {
        panic!("{:?}", card.compared)
    };
    assert!(why.contains("eth_simulateV1"), "{why}");
    assert!(card.transactions[0].ended.is_success());
    let paid = net(&card, SENDER, Address::ZERO);
    assert_eq!(paid.as_deref(), Some("-100000000000000000"));
}

#[test]
fn a_chain_with_other_rules_is_run_by_its_node_alone() {
    let (engine, _) = engine("base-sim");
    let card = tried(&engine, &questions::simulations_on_base()[0]);
    assert!(matches!(card.compared, Compared::OnlyNode(_)));
    assert_eq!(card.writes, None, "they are not known, which is not none");
    assert_eq!(card.approvals.len(), 1);
}

// --- What was asked wrong ---

#[test]
fn a_question_that_is_wrong_is_refused() {
    let (engine, _) = engine(SIM);
    let refused = |sim: &SimAsked| match questions::simulate(&engine, sim, None) {
        Err(QueryError::Usage(said)) => said,
        other => panic!("{other:?}"),
    };
    let nobody = SimAsked {
        from: None,
        ..questions::sim(SWAP, VITALIK, &[])
    };
    assert!(refused(&nobody).contains("--from"));
    let many = TxText::read("--to WETH --value 1").unwrap();
    let many = SimAsked {
        transactions: vec![many; 65],
        ..nobody
    };
    assert!(refused(&many).contains("64"));
    let nothing = questions::sim("USDC", VITALIK, &[]);
    assert!(refused(&nothing).contains("--value"));
}

// --- What reverted, and what moved ---

fn transaction(answer: Answer) -> TransactionCard {
    match answer.data {
        Data::Transaction(card) | Data::Path(card) => *card,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_transaction_that_reverted_is_replayed_down_to_the_call_that_failed() {
    let (engine, _) = engine(SIM);
    let shown = transaction(questions::show(&engine, FAILED).unwrap());
    let why = questions::why(&engine, &WhyAsked::Transaction(FAILED.into())).unwrap();
    assert!(matches!(why.data, Data::Path(_)));
    for card in [shown, transaction(why)] {
        let replay = card.replay.unwrap();
        assert!(replay.is_here);
        let Ended::Reverted { error, .. } = &replay.ended else {
            panic!("{:?}", replay.ended)
        };
        let error = error.as_ref().unwrap();
        assert_ne!(error.name, "Error", "it is one of the contract's own");
        // The proxy hands on what the code behind it reverted with.
        assert_eq!(replay.path.len(), 2);
        let last = replay.path.last().unwrap();
        assert_eq!(last.ended, replay.ended);
        assert!(last.code.is_some());
    }
}

#[test]
fn a_transaction_that_succeeded_has_no_reason_to_revert() {
    let (engine, _) = engine("mainnet-commands");
    const SWAPPED: &str = "0xbc92464e9ee7bbbb60a60f02212681e045810eeb7f3b88397d082379bca2838f";
    let asked = WhyAsked::Transaction(SWAPPED.into());
    match questions::why(&engine, &asked) {
        Err(QueryError::Usage(said)) => assert!(said.contains("did not revert"), "{said}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn why_says_in_which_blocks_a_price_moved() {
    let (engine, _) = engine(SIM);
    let answer = questions::why(&engine, &questions::why_the_price()).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Rpc);
    let Data::Why(card) = answer.data else {
        panic!("a View")
    };
    let WhyCard { moves, blocks, .. } = *card;
    assert_eq!(blocks.count(), 5);
    assert!(!moves.is_empty());
    for step in &moves {
        assert_ne!(step.before, step.after);
        let swaps = step
            .beside
            .iter()
            .any(|(kind, _)| format!("{kind:?}").contains("Swap"));
        assert!(swaps, "{:?}", step.beside);
        assert!(!step.transactions.is_empty());
    }
    // Each starts where the one before it ended.
    for two in moves.windows(2) {
        assert_eq!(two[0].after, two[1].before);
    }
}

/// The price moves in the block that the node has lost and in the one after.
#[test]
fn a_block_that_a_node_has_lost_is_no_move() {
    const LOST: &str = "0xf53b5869380a096e008aff7f0fa943a4574f3fea3e3015093210b858fef8eb4d";
    let (engine, _) = altered(SIM, "eth_call", |it| {
        if it["params"][1]["blockHash"] == LOST {
            refuse(it);
        }
    });
    let answer = questions::why(&engine, &questions::why_the_price()).unwrap();
    let Data::Why(card) = answer.data else {
        panic!("a View")
    };
    let [gap] = &card.gaps[..] else {
        panic!("{:?}", card.gaps)
    };
    assert_eq!((gap.from, gap.to), (26_752_636, 26_752_636));
    assert_eq!(gap.moved, Some(true));
    assert!(card.moves.is_empty(), "{:?}", card.moves);
    assert!(card.before.returned().is_some() && card.after.returned().is_some());
}

// --- On proven state ---

struct Proven {
    engine: Engine,
    replay: Arc<ReplayRpc>,
    state: State,
    getters: Getters,
}

impl Proven {
    /// A proven chain over the recording of its proofs.
    fn over((engine, replay): (Engine, Arc<ReplayRpc>), is_trusted: bool) -> Self {
        let hash = replay.recording().block_hash.parse().unwrap();
        let state = questions::proven_state(replay.clone(), is_trusted.then_some(hash));
        Self {
            engine,
            replay,
            state,
            getters: Getters::default(),
        }
    }

    fn proofs(&self) -> Proofs<'_> {
        Proofs {
            state: &self.state,
            getters: &self.getters,
        }
    }

    fn call(&self, calls: &ethm_query::Calls) -> Result<Answer, QueryError> {
        let asked = questions::newest(&ethm_query::NoHandles);
        self.engine.call(calls, Some(&self.state), &asked)
    }

    /// How many requests of each round trip asked for a proof or a hint.
    fn trips(&self) -> Vec<(usize, usize)> {
        let count = |calls: &[ethm_providers::RpcCall], of: &str| {
            calls.iter().filter(|it| it.method == of).count()
        };
        let trips = self.replay.asked();
        let of = trips
            .iter()
            .map(|it| (count(it, "eth_createAccessList"), count(it, "eth_getProof")));
        of.filter(|it| *it != (0, 0)).collect()
    }
}

/// A quote reads some hundred slots, and one after the other is a round trip
/// for each.
#[test]
fn a_long_quote_is_proven_in_three_round_trips() {
    let proven = Proven::over(engine(VERIFY), true);
    let answer = proven.call(&questions::a_long_quote()).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Proven);
    assert!(answer.trust.is_strict());
    let trips = proven.trips();
    assert!(trips.len() <= 3, "{trips:?}");
    assert!(
        trips[0].0 > 0 && trips[0].1 == 0,
        "the hint first: {trips:?}"
    );
}

#[test]
fn without_a_trusted_head_a_checked_call_is_not_called_proven() {
    let proven = Proven::over(engine(VERIFY), false);
    let answer = proven.call(&questions::a_long_quote()).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Rpc);
    assert!(!answer.trust.is_strict());
    let notes = &answer.trust.notes;
    assert!(
        notes.iter().any(|it| it.contains("nobody signed")),
        "{notes:?}"
    );
}

#[test]
fn a_simulation_on_proven_state_says_so_and_still_compares() {
    let proven = Proven::over(engine(VERIFY), true);
    let sim = questions::sim(SWAP, VITALIK, &[]);
    let answer = questions::simulate(&proven.engine, &sim, Some(proven.proofs())).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Simulated);
    assert_eq!(answer.trust.basis, Some(ValueWord::Proven));
    assert!(answer.trust.is_strict());
    let honest = card(answer);
    assert_eq!(honest.compared, Compared::Agree);

    // A node that lies about its own run changes nothing of what is shown.
    let lying = said_otherwise(VERIFY, |it| {
        first(it)["returnData"] = format!("0x{:064x}", 7).into();
    });
    let proven = Proven::over(lying, true);
    let answer = questions::simulate(&proven.engine, &sim, Some(proven.proofs())).unwrap();
    let card = card(answer);
    assert!(matches!(card.compared, Compared::Differ(_)));
    assert_eq!(card.transactions, honest.transactions);
}

/// A naming system in which every name is for one address.
struct Everybody(Address);

impl NameProvider for Everybody {
    fn name(&self) -> &'static str {
        "ens"
    }

    fn resolve(&self, name: &str, _: BlockRef) -> Result<Resolution, ProviderError> {
        Ok(Resolution::Found(Resolved {
            name: name.to_owned(),
            address: self.0,
            by: ResolvedBy::Label,
        }))
    }

    fn reverse(
        &self,
        addresses: &[Address],
        _: BlockRef,
    ) -> Result<Vec<Option<String>>, ProviderError> {
        Ok(vec![None; addresses.len()])
    }
}

/// A session with one handle.
struct One(Meant);

impl Handles for One {
    fn resolve(&self, _: &str) -> Result<Meant, HandleError> {
        Ok(self.0.clone())
    }

    fn place(&self, _: &[Address]) -> Option<ethm_providers::Pinned> {
        None
    }

    fn accounts(&self) -> Vec<Address> {
        Vec::new()
    }

    fn views(&self) -> Vec<NamedView> {
        Vec::new()
    }
}

/// A proven chain, and a node that has one address for every name.
fn where_every_name_is(address: Address) -> Proven {
    let recorded = engine(VERIFY).1;
    let web: Arc<dyn Web> = recorded.clone();
    let engine = Engine::new(Sources {
        chain: ethm_providers::ChainId(1).profile(),
        rpc: Arc::new(Rpc::new(recorded.clone(), None)),
        abis: Arc::new(ethm_providers::AbiLookup::new(
            Vec::new(),
            None,
            vec![Box::new(ethm_providers::Sourcify::over(web.clone()))],
            None,
        )),
        labels: Labels::open(1, None, None).unwrap(),
        ens: Some(Arc::new(Everybody(address))),
        web: Some(web),
    });
    Proven::over((engine, recorded), true)
}

/// The state is proven, and whose it is only a node says. That goes for a name
/// in any place of the question, and for the handle of the answer.
#[test]
fn an_address_that_a_node_gave_for_a_name_leaves_a_simulation_told() {
    let is_told = |answer: &Answer| {
        assert_eq!(answer.trust.basis, Some(ValueWord::Rpc));
        assert!(!answer.trust.is_strict());
        let notes = &answer.trust.notes;
        assert!(notes.iter().any(|it| it.contains("ENS name")), "{notes:?}");
    };
    let from = questions::sim(SWAP, "alice.eth", &[]);
    let mut to = questions::sim(SWAP, VITALIK, &[]);
    let mut argument = to.clone();
    let ethm_query::Does::Call(call) = &mut to.transactions[0].does else {
        panic!("it is a call")
    };
    call.target = "alice.eth".into();
    let ethm_query::Does::Call(call) = &mut argument.transactions[0].does else {
        panic!("it is a call")
    };
    let arguments = &mut call.function.as_mut().unwrap().args[0];
    let weth = "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2";
    *arguments = arguments.replacen(weth, "alice.eth", 1);
    assert!(arguments.contains("alice.eth"), "{arguments}");
    for (sim, address) in [(from, SENDER), (to, ROUTER), (argument, WETH)] {
        let proven = where_every_name_is(address);
        let answer = questions::simulate(&proven.engine, &sim, Some(proven.proofs())).unwrap();
        is_told(&answer);
        let spec = card(answer).spec;
        let names: Vec<&str> = spec.resolved().iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, ["alice.eth"]);
        // The handle has the address, and not from whoever asked.
        let session = One(Meant::Simulation(Box::new(spec)));
        let asked = questions::newest(&session);
        let again = proven.engine.sim_of("@s1", Some(proven.proofs()), &asked);
        is_told(&again.unwrap());
    }
}

/// The same for a call: asked again by its handle, it has no name in it that
/// anybody could see.
#[test]
fn a_handle_of_a_call_keeps_the_names_it_was_asked_with() {
    let proven = where_every_name_is(SENDER);
    let is_told = |answer: Answer| {
        assert_eq!(answer.trust.values, ValueWord::Rpc);
        let Data::Calls { mut calls, .. } = answer.data else {
            panic!("a call")
        };
        let call = calls.remove(0);
        assert_eq!(call.resolved.len(), 1);
        call
    };
    let calls = questions::call("USDC", "balanceOf", &["alice.eth"]);
    let first = is_told(proven.call(&calls).unwrap());
    let session = One(Meant::View(Box::new(NamedView {
        call: first.view.clone().unwrap(),
        names: first.names,
        resolved: first.resolved.clone(),
    })));
    let by_handle = ethm_query::Calls {
        calls: vec![Ok(CallText {
            target: "@v1".into(),
            function: None,
        })],
        ..ethm_query::Calls::default()
    };
    let asked = questions::newest(&session);
    let again = proven.engine.call(&by_handle, Some(&proven.state), &asked);
    assert_eq!(is_told(again.unwrap()), first);
}

/// An account that was found by a name is asked about by its handle, and the
/// call is no more proven than it was by the name.
#[test]
fn a_handle_of_an_account_keeps_the_name_it_came_from() {
    let proven = where_every_name_is(SENDER);
    let by_handle = questions::call("USDC", "balanceOf", &["@c1"]);
    for (name, word) in [
        (Some("alice.eth"), ValueWord::Rpc),
        (None, ValueWord::Proven),
    ] {
        let session = One(Meant::Account(SENDER, name.map(str::to_owned)));
        let asked = questions::newest(&session);
        let answer = proven.engine.call(&by_handle, Some(&proven.state), &asked);
        let answer = answer.unwrap();
        assert_eq!(answer.trust.values, word);
        let names: Vec<&str> = answer.resolved.iter().map(|it| it.name.as_str()).collect();
        assert_eq!(names, Vec::from_iter(name));
    }
}

/// A node that answers what a recording has, and beside it what a small chain
/// says of its contracts.
struct Beside {
    recorded: Arc<ReplayRpc>,
    chain: Arc<node::Chain>,
}

impl ChainRpc for Beside {
    fn name(&self) -> String {
        self.recorded.name()
    }

    fn is_public(&self) -> bool {
        self.recorded.is_public()
    }

    fn send(&self, calls: &[RpcCall]) -> Vec<Result<Box<RawValue>, RpcError>> {
        let answers = self.recorded.send(calls).into_iter().zip(calls);
        let answer = answers.map(|(answer, call)| match answer {
            Err(RpcError::Silent(_)) if call.method == "eth_call" => {
                self.chain.send(slice::from_ref(call)).remove(0)
            }
            answer => answer,
        });
        answer.collect()
    }
}

/// The decimals of a token and the price of gas are what a node says, and it
/// can say anything. So a proven answer has none of the first, and the price
/// of the header that was checked.
#[test]
fn nothing_that_a_node_says_is_in_a_proven_simulation() {
    let sim = questions::sim(SWAP, VITALIK, &[]);
    let honest = Proven::over(engine(VERIFY), true);
    let asked = questions::simulate(&honest.engine, &sim, Some(honest.proofs()));
    let shown = card(asked.unwrap());
    assert!(shown.base_fee.is_some());
    assert_eq!(
        net(&shown, SENDER, USDC),
        None,
        "its decimals are not known"
    );
    let of_sender = shown.moved.iter().find(|it| it.account.address == SENDER);
    let is_whole = |it: &Money| matches!(it, Money::Raw { token, .. } if token.address == USDC);
    assert!(
        of_sender.unwrap().net.iter().any(is_whole),
        "{:?}",
        shown.moved
    );

    let cheap = changed(VERIFY, |text| {
        let mut all: serde_json::Value = serde_json::from_str(text).unwrap();
        for it in all["exchanges"].as_array_mut().unwrap() {
            if it["result"]["baseFeePerGas"].is_string() {
                it["result"]["baseFeePerGas"] = "0x1".into();
            }
        }
        all.to_string()
    });
    let recorded = cheap.1;
    let at = recorded.recording().block;
    let hash: B256 = recorded.recording().block_hash.parse().unwrap();
    let two = node::Contract::token(&[1], 2).gives("balanceOf(address)", U256::from(500));
    let chain = node::Chain::new([(USDC, two)]);
    *chain.claims.lock().unwrap() = Some((at, hash));
    let node = Rpc::new(
        Arc::new(Beside {
            recorded: recorded.clone(),
            chain,
        }),
        None,
    );
    let engine = questions::engine(node, recorded, 1);
    // Whoever asked what is told before leaves nothing of it here.
    questions::ask(&engine, &questions::a_balance()).unwrap();
    let answer = questions::simulate(&engine, &sim, Some(honest.proofs())).unwrap();
    assert!(answer.trust.is_strict());
    assert_eq!(card(answer), shown);
}

fn is_failed_check(error: &QueryError) -> bool {
    matches!(error, QueryError::Proof(error) if !error.is_missing())
}

/// Makes a proof wrong.
fn corrupt(exchange: &mut serde_json::Value) {
    let node = &mut exchange["result"]["accountProof"][1];
    let mut bytes = node.as_str().unwrap().to_owned();
    let end = if bytes.ends_with('0') { '1' } else { '0' };
    bytes.pop();
    bytes.push(end);
    *node = bytes.into();
}

/// A node that serves a wrong proof is not asked for its word in its place.
#[test]
fn a_proof_that_does_not_hold_is_no_answer() {
    is_refused(altered(VERIFY, "eth_getProof", corrupt));
}

/// The proofs that are asked for ahead have many slots. The node cannot serve
/// a wrong one there and then have nothing when it is asked again.
#[test]
fn a_wrong_proof_is_not_forgotten_when_the_next_one_is_missing() {
    is_refused(altered(VERIFY, "eth_getProof", |it| {
        match it["params"][1].as_array().unwrap().len() {
            0 => {}
            1 => refuse(it),
            _ => corrupt(it),
        }
    }));
}

fn is_refused(broken: (Engine, Arc<ReplayRpc>)) {
    let proven = Proven::over(broken, true);
    match proven.call(&questions::a_long_quote()) {
        Err(error) => assert!(is_failed_check(&error), "{error:?}"),
        Ok(answer) => panic!("{:?}", answer.trust),
    }
    let sim = questions::sim(SWAP, VITALIK, &[]);
    match questions::simulate(&proven.engine, &sim, Some(proven.proofs())) {
        Err(error) => assert!(is_failed_check(&error), "{error:?}"),
        Ok(answer) => panic!("{:?}", answer.trust),
    }
}

/// What a node said of a token is kept for the answers that are told. A proven
/// one asks the token itself, and is scaled by what that returns.
#[test]
fn a_proven_amount_is_not_scaled_by_what_a_node_said_before() {
    let recorded = engine(VERIFY).1;
    let hash: B256 = recorded.recording().block_hash.parse().unwrap();
    let manager: Address = questions::POOL_MANAGER.parse().unwrap();
    let liar = node::Chain::new([
        (
            USDC,
            node::Contract::token(&[1], 2).gives("balanceOf(address)", U256::from(500)),
        ),
        (manager, node::Contract::new(&[2])),
    ]);
    *liar.claims.lock().unwrap() = Some((recorded.recording().block, hash));
    let engine = Engine::new(ethm_query::Sources {
        chain: ethm_providers::ChainId(1).profile(),
        rpc: Arc::new(Rpc::new(liar, None)),
        abis: Arc::new(ethm_providers::AbiLookup::new(
            Vec::new(),
            None,
            Vec::new(),
            None,
        )),
        labels: Labels::open(1, None, None).unwrap(),
        ens: None,
        web: None,
    });
    let decimals = |answer: Answer| {
        let Data::Calls { calls, .. } = answer.data else {
            panic!("a call")
        };
        let Returned::Values(values) = &calls[0].returned else {
            panic!("{:?}", calls[0])
        };
        match &values[0].reading {
            Some(Reading::Amount(it)) => it.token.decimals,
            other => panic!("{other:?}"),
        }
    };
    let calls = questions::a_balance();
    assert_eq!(decimals(questions::ask(&engine, &calls).unwrap()), 2);
    let state = questions::proven_state(recorded, Some(hash));
    let asked = questions::newest(&ethm_query::NoHandles);
    let answer = engine.call(&calls, Some(&state), &asked).unwrap();
    assert_eq!(answer.trust.values, ValueWord::Proven);
    assert_eq!(decimals(answer), 6);
    // Nor does what was proven become what the node said.
    assert_eq!(decimals(questions::ask(&engine, &calls).unwrap()), 2);
}
