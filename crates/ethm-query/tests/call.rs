//! What `call` answers, by what a live node said once. The numbers that are
//! written here are what `cast` gives for the same block.

mod common;
mod questions;

use alloy_primitives::Address;
use common::{engine, round_trips};
use ethm_providers::{BlockRef, NameOrigin, Pinned};
use ethm_query::{
    Answer, Asked, CallText, Called, Calls, Data, HandleError, Handles, Meant, NamedView,
    OutputSelector, QueryError, Reading, Returned, Shown,
};
use ethm_views::Value;

fn calls(answer: Answer) -> Vec<Called> {
    match answer.data {
        Data::Calls { calls, .. } => calls,
        other => panic!("{other:?}"),
    }
}

fn values(called: &Called) -> &[Shown] {
    match &called.returned {
        Returned::Values(values) => values,
        other => panic!("{other:?}"),
    }
}

fn scaled(shown: &Shown) -> (String, &str) {
    match &shown.reading {
        Some(Reading::Amount(amount)) => (amount.scaled(), &amount.token.symbol),
        other => panic!("{}: {other:?}", shown.name),
    }
}

fn price(shown: &Shown) -> (&str, &str, &str) {
    match &shown.reading {
        Some(Reading::Price(it)) => (&it.value, &it.of.symbol, &it.per.symbol),
        other => panic!("{}: {other:?}", shown.name),
    }
}

#[test]
fn a_batch_is_one_question_at_one_block() {
    let (engine, replay) = engine("mainnet-commands");
    let ask = || questions::ask(&engine, &questions::quotes()).unwrap();
    let (cold, trips) = round_trips(&replay, ask);
    assert_eq!(trips, 2, "the ABI of the quoter, then all quotes");
    let (warm, trips) = round_trips(&replay, ask);
    assert_eq!(trips, 2, "the head, then everything at its hash");
    let Data::Calls { round_trips, .. } = &warm.data else {
        panic!("{warm:?}");
    };
    assert_eq!(*round_trips, Some(2));
    assert_eq!(warm.at.unwrap().hash, cold.at.unwrap().hash);

    let calls = calls(warm);
    let out: Vec<_> = calls.iter().map(|it| scaled(&values(it)[0])).collect();
    assert_eq!(
        out,
        [
            ("16391.617176".into(), "USDC"),
            ("16324.805485".into(), "USDC"),
            ("16294.137995".into(), "USDC"),
        ]
    );
    // `--unit` spoke of one output, and says nothing of the others.
    assert_eq!(values(&calls[0])[3].name, "gasEstimate");
    assert_eq!(values(&calls[0])[3].reading, None);
}

#[test]
fn a_call_that_fails_takes_nothing_from_the_others() {
    let (engine, _) = engine("mainnet-commands");
    let answer = questions::ask(&engine, &questions::endings()).unwrap();
    let calls = calls(answer);
    let error = |at: usize| match &calls[at].returned {
        Returned::Reverted { error, .. } => error.clone(),
        other => panic!("{other:?}"),
    };
    // Nobody calls when nobody is named, so the zero address sends.
    let reason = error(0).unwrap();
    assert_eq!((reason.name.as_str(), reason.origin), ("Error", None));
    assert_eq!(
        reason.arguments[0].value,
        Value::String("ERC20: transfer from the zero address".into())
    );
    assert_eq!(error(1), None);
    let locked = error(2).unwrap();
    assert_eq!(locked.name, "ManagerLocked");
    assert_eq!(locked.origin, Some(NameOrigin::PartialAbi));
    let Returned::Failed(wrong) = &calls[3].returned else {
        panic!("{:?}", calls[3]);
    };
    assert!(
        wrong.is_usage && wrong.problem.contains("nosuch"),
        "{wrong:?}"
    );
    assert_eq!(
        values(&calls[4])[0].value,
        Value::Uint("6".parse().unwrap())
    );
}

/// The root of the price stays beside what it means.
#[test]
fn a_pool_gives_its_price_in_its_own_tokens() {
    let (engine, replay) = engine("mainnet-commands");
    let v3 = questions::call(questions::V3_POOL, "slot0", &[]);
    questions::ask(&engine, &v3).unwrap();
    let (answer, trips) = round_trips(&replay, || questions::ask(&engine, &v3));
    assert_eq!(trips, 2);
    let answer = calls(answer.unwrap());
    let slot0 = values(&answer[0]);
    assert_eq!(slot0[0].name, "sqrtPriceX96");
    let root = "1956148652449202192224978545253898".parse().unwrap();
    assert_eq!(slot0[0].value, Value::Uint(root));
    assert_eq!(price(&slot0[0]), ("1640.42151971", "USDC", "WETH"));
    assert_eq!((slot0[1].name.as_str(), &slot0[1].reading), ("tick", &None));

    // The singleton of v4 has no tokens. The pool does, and one is ETH.
    let v4 = questions::call("UniswapV4StateView", "getSlot0", &[questions::V4_POOL]);
    let answer = calls(questions::ask(&engine, &v4).unwrap());
    assert_eq!(
        price(&values(&answer[0])[0]),
        ("1640.87757809", "USDC", "ETH")
    );

    let v2 = questions::call(
        questions::V2_PAIR,
        "getReserves()(uint112,uint112,uint32)",
        &[],
    );
    let answer = calls(questions::ask(&engine, &v2).unwrap());
    let reserves = values(&answer[0]);
    assert_eq!(scaled(&reserves[0]), ("8309814.238658".into(), "USDC"));
    assert_eq!(
        scaled(&reserves[1]),
        ("5076.427766952745379992".into(), "WETH")
    );
    // The time of the last one is a number and no amount.
    assert_eq!(reserves[2].reading, None);
    // The names came from the ABI, though the types were written.
    assert_eq!(reserves[0].name, "_reserve0");
}

#[test]
fn a_whole_signature_needs_no_abi_first() {
    let (engine, replay) = engine("mainnet-commands");
    let balance = questions::call("USDC", "balanceOf(address)(uint256)", &["PoolManager"]);
    let (answer, _) = round_trips(&replay, || questions::ask(&engine, &balance).unwrap());
    // The first round trip after the head has the call in it.
    let first = &replay.asked()[1];
    assert!(first.iter().any(|it| it.method == "eth_call"), "{first:?}");
    // A Label named the contract, and that is no claim about its code.
    assert_eq!(answer.trust.names, None);
    let calls = calls(answer);
    assert_eq!(
        scaled(&values(&calls[0])[0]),
        ("29020603.990029".into(), "USDC")
    );

    let decimals = questions::call("USDC", "decimals()(uint8)", &[]);
    let (answer, trips) = round_trips(&replay, || questions::ask(&engine, &decimals).unwrap());
    assert_eq!(trips, 2);
    assert_eq!(values(&self::calls(answer)[0])[0].reading, None);
}

#[test]
fn a_name_stands_for_its_address_in_an_argument() {
    let (engine, _) = engine("mainnet-commands");
    let allowance = questions::call("WETH", "allowance", &["vitalik.eth", "Permit2"]);
    let answer = questions::ask(&engine, &allowance).unwrap();
    let called = calls(answer).remove(0);
    let arguments = called.view.as_ref().unwrap().args().unwrap();
    let permit2 = "0x000000000022D473030F116dDEE9F6B43aC78BA3"
        .parse()
        .unwrap();
    assert_eq!(arguments[1].value, Value::Address(permit2));
    assert_eq!(scaled(&values(&called)[0]), ("0".into(), "WETH"));
}

/// A session with one account and one View.
struct Session(NamedView);

impl Handles for Session {
    fn resolve(&self, handle: &str) -> Result<Meant, HandleError> {
        match handle {
            "@c1" => Ok(Meant::Account(self.0.call.spec.target, None)),
            "@v1" => Ok(Meant::View(Box::new(self.0.clone()))),
            _ => Err(HandleError::Gone(format!("{handle} is gone"))),
        }
    }

    fn accounts(&self) -> Vec<Address> {
        vec![self.0.call.spec.target]
    }

    fn views(&self) -> Vec<NamedView> {
        Vec::new()
    }

    fn place(&self, _: &[Address]) -> Option<Pinned> {
        None
    }
}

#[test]
fn a_view_runs_again_by_its_handle() {
    let (engine, _) = engine("mainnet-commands");
    let decimals = questions::call("USDC", "decimals()(uint8)", &[]);
    let first = questions::ask(&engine, &decimals).unwrap();
    let view = calls(first.clone())[0].view.clone().unwrap();
    let session = Session(view.into());
    let ask = |target: &str| {
        let calls = Calls {
            calls: vec![Ok(CallText {
                target: target.into(),
                function: None,
            })],
            ..Calls::default()
        };
        let asked = Asked {
            at: BlockRef::Latest.into(),
            handles: &session,
            until: None,
        };
        engine.call(&calls, None, &asked)
    };
    let again = ask("@v1").unwrap();
    assert_eq!(calls(again)[0].returned, calls(first)[0].returned);
    assert!(matches!(ask("@c1"), Err(QueryError::Usage(_))));
    let Err(QueryError::Handle(error)) = ask("@v2") else {
        panic!("it has no such handle");
    };
    assert_eq!(error, HandleError::Gone("@v2 is gone".into()));
}

#[test]
fn a_unit_for_an_output_that_is_not_there_is_refused() {
    let (engine, _) = engine("mainnet-commands");
    let quotes = Calls {
        units: vec![(OutputSelector::read("amountOutt"), "USDC".into())],
        ..questions::quotes()
    };
    let error = questions::ask(&engine, &quotes).unwrap_err();
    assert!(
        matches!(&error, QueryError::Usage(it) if it.contains("amountOutt")),
        "{error}"
    );
    // And the token has to be one that is known by more than its symbol.
    let quotes = Calls {
        units: vec![(OutputSelector::read("amountOut"), "NOTATOKEN".into())],
        ..questions::quotes()
    };
    let error = questions::ask(&engine, &quotes).unwrap_err();
    assert!(matches!(error, QueryError::Usage(_)), "{error}");
}
