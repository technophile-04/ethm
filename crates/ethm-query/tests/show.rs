//! What `show` answers, by what a live node said once. The numbers that are
//! written here are what `cast` gives for the same block.

mod common;
mod questions;

use alloy_primitives::{U256, address, b256, uint};
use common::{changed, engine, round_trips};
use ethm_providers::NameOrigin;
use ethm_query::{
    Answer, BlockCard, ContractCard, Data, Money, NameWord, Primary, QueryError, Reading, Shown,
    TransactionCard, ValueWord, WalletCard,
};
use ethm_state::ProxyPattern;
use ethm_views::Value;

fn contract(answer: Answer) -> ContractCard {
    match answer.data {
        Data::Contract(card) => *card,
        other => panic!("{other:?}"),
    }
}

fn wallet(answer: Answer) -> WalletCard {
    match answer.data {
        Data::Wallet(card) => *card,
        other => panic!("{other:?}"),
    }
}

fn block(answer: Answer) -> BlockCard {
    match answer.data {
        Data::Block(card) => *card,
        other => panic!("{other:?}"),
    }
}

fn transaction(answer: Answer) -> TransactionCard {
    match answer.data {
        Data::Transaction(card) => *card,
        other => panic!("{other:?}"),
    }
}

/// An amount as it is counted in whole tokens, with the token's symbol.
fn scaled(shown: &Shown) -> Option<(String, &str)> {
    match &shown.reading {
        Some(Reading::Amount(amount)) => Some((amount.scaled(), &amount.token.symbol)),
        _ => None,
    }
}

#[test]
fn a_contract_is_named_by_the_best_source_there_is() {
    let (engine, replay) = engine("mainnet-commands");
    let ask = || questions::show(&engine, questions::POOL_MANAGER).unwrap();
    let (cold, trips) = round_trips(&replay, ask);
    assert_eq!(trips, 2, "what is there, and what it says");
    let (warm, trips) = round_trips(&replay, ask);
    assert_eq!(
        trips, 2,
        "the head, and both at once when the first is known"
    );
    assert_eq!(warm, cold);

    assert_eq!(cold.at.unwrap().number, replay.recording().block);
    assert_eq!(cold.trust.values, ValueWord::Rpc);
    assert_eq!(cold.trust.names, Some(NameWord::PartialAbi));
    assert_eq!(cold.trust.notes, Vec::<String>::new());
    let card = contract(cold);
    assert_eq!(card.account.name.unwrap().text, "PoolManager");
    assert_eq!((card.code.size, card.proxy), (24_009, None));
    assert_eq!(card.source.unwrap().origin, NameOrigin::PartialAbi);
    assert_eq!(card.reads[0].function, "owner");
    let owner = address!("1a9C8182C09F50C8318d769245beA52c32BE35BC");
    assert_eq!(card.reads[0].outputs[0].value, Value::Address(owner));
}

#[test]
fn a_proxy_is_shown_with_the_code_it_runs() {
    let (engine, replay) = engine("mainnet-commands");
    // One more for the code behind it.
    let ask = || questions::show(&engine, "USDC").unwrap();
    let (answer, trips) = round_trips(&replay, ask);
    assert_eq!(trips, 3);
    assert_eq!(round_trips(&replay, ask).1, 2);
    // Its Label does not hide how well the source of its functions fits.
    assert_eq!(answer.trust.names, Some(NameWord::PartialAbi));
    let card = contract(answer);
    let name = card.account.name.unwrap();
    assert_eq!(
        (name.text.as_str(), name.origin),
        ("USDC", NameOrigin::Label)
    );
    let proxy = card.proxy.unwrap();
    assert_eq!(proxy.pattern, ProxyPattern::ZeppelinOs);
    assert_eq!(
        proxy.implementation.unwrap().address,
        address!("43506849D7C04F9138D1A2050bbF3A0c054402dd")
    );
    assert_eq!(card.source.unwrap().name, "FiatTokenV2_2");
    let supply = card.reads.iter().find(|it| it.function == "totalSupply");
    assert_eq!(
        scaled(&supply.unwrap().outputs[0]),
        Some(("46993761060.403451".into(), "USDC"))
    );
    // A number that no rule speaks of stays as it is.
    let decimals = card.reads.iter().find(|it| it.function == "decimals");
    assert_eq!(decimals.unwrap().outputs[0].reading, None);
}

#[test]
fn a_wallet_is_found_by_its_name() {
    let (engine, replay) = engine("mainnet-commands");
    let ask = || questions::show(&engine, "shivbhonde.eth").unwrap();
    let (answer, trips) = round_trips(&replay, ask);
    // The block, the name, whose name it is and all it holds.
    assert_eq!(trips, 4);
    assert_eq!(
        (answer.trust.values, answer.trust.names),
        (ValueWord::Rpc, None)
    );
    let card = wallet(answer);
    assert_eq!(card.ens_name.as_deref(), Some("shivbhonde.eth"));
    let ens = card.ens.unwrap();
    assert!(ens.resolver.is_some());
    assert_eq!(ens.primary, Primary::Same);
    assert_eq!(card.delegate, None);
    assert_eq!((card.checked, card.silent), (32, 0));
    let weth = card.tokens.iter().find_map(|it| match it {
        Money::Amount(amount) if amount.token.symbol == "WETH" => Some(amount.scaled()),
        _ => None,
    });
    assert_eq!(weth.as_deref(), Some("1.059695246384533865"));
}

#[test]
fn an_account_that_runs_other_code_is_a_wallet_still() {
    let (engine, _) = engine("mainnet-commands");
    let card = wallet(questions::show(&engine, questions::SHOWN[3]).unwrap());
    assert_eq!(card.ens_name.as_deref(), Some("vitalik.eth"));
    let delegate = card.delegate.unwrap();
    assert_eq!(
        delegate.address,
        address!("5A7FC11397E9a8AD41BF10bf13F22B0a63f96f6d")
    );
    assert_eq!(delegate.name.unwrap().text, "AmbireAccount7702");
}

/// The contract keeps the address of a beacon, and only that one says whose
/// code runs.
#[test]
fn a_proxy_that_asks_a_beacon_is_followed() {
    let (engine, _) = engine("mainnet-commands");
    let card = contract(questions::show(&engine, questions::SHOWN[4]).unwrap());
    let proxy = card.proxy.unwrap();
    assert_eq!(proxy.pattern, ProxyPattern::Beacon);
    assert_eq!(
        proxy.implementation.unwrap().address,
        address!("b71dB550d089d494053e9967401c04AB34B568CC")
    );
    assert_eq!(card.source.unwrap().name, "TopUpV2");
}

/// Its header and its receipts are all that is asked for: no storage writes,
/// and nothing about each contract in it.
#[test]
fn a_block_takes_one_round_trip() {
    for name in ["hoodi-show", "base-show"] {
        let (engine, replay) = engine(name);
        let (answer, trips) = round_trips(&replay, || questions::show(&engine, "latest"));
        let answer = answer.unwrap();
        assert_eq!(trips, 1, "{name}");
        let at = answer.at.unwrap();
        assert_eq!(at.number, replay.recording().block);
        assert_eq!(at.is_final, Some(false));
        let card = block(answer);
        assert!(card.transactions > 0 && card.gas_used <= card.gas_limit);
        let outcome = card.outcome.unwrap();
        let sent = outcome.sent.unwrap();
        assert!(sent.token_transfers >= sent.tokens);
        assert!(outcome.busiest.is_sorted_by(|one, other| one.1 >= other.1));
        let methods = replay.asked().concat();
        assert!(
            methods
                .iter()
                .all(|it| it.method != "eth_getBlockAccessList"),
            "{name}"
        );

        let (answer, trips) = round_trips(&replay, || questions::show(&engine, "finalized"));
        assert_eq!(trips, 1, "{name}");
        assert_eq!(answer.unwrap().at.unwrap().is_final, Some(true));
    }
}

/// Counted by hand out of the recording.
#[test]
fn a_block_adds_up() {
    let (engine, replay) = engine("base-show");
    let card = block(questions::show(&engine, "latest").unwrap());
    let recording = replay.recording();
    let latest = |method: &str| {
        let it = recording
            .exchanges
            .iter()
            .find(|it| it.method == method && it.params[0] == "latest");
        let result = it.unwrap().result.as_ref().unwrap();
        serde_json::from_str::<serde_json::Value>(result.get()).unwrap()
    };
    let receipts = latest("eth_getBlockReceipts");
    let receipts = receipts.as_array().unwrap();
    let transfer = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";
    let logs = receipts
        .iter()
        .flat_map(|it| it["logs"].as_array().unwrap());
    let transfers = logs.filter(|it| it["topics"][0] == transfer).count();
    let outcome = card.outcome.unwrap();
    assert_eq!(outcome.sent.unwrap().token_transfers, transfers);
    let reverted = receipts.iter().filter(|it| it["status"] == "0x0").count();
    assert_eq!(outcome.sent.unwrap().reverted, reverted);
    assert_eq!(card.transactions, receipts.len());
}

/// The hashes in the recording, the swap first.
fn recorded_transactions(replay: &ethm_providers::ReplayRpc) -> Vec<String> {
    let exchanges = replay.recording().exchanges.iter();
    let asked = exchanges.filter(|it| it.method == "eth_getTransactionByHash");
    asked
        .map(|it| it.params[0].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_transaction_says_what_moved() {
    let (engine, replay) = engine("mainnet-commands");
    let hash = &recorded_transactions(&replay)[0];
    let (answer, trips) = round_trips(&replay, || questions::show(&engine, hash));
    assert_eq!(
        trips, 2,
        "the transaction, then what its contracts are called"
    );
    let answer = answer.unwrap();
    // The router has a Label, which does not hide that its source is a partial
    // match.
    assert_eq!(answer.trust.names, Some(NameWord::PartialAbi));
    assert!(
        answer.trust.notes[0].contains("in no receipt"),
        "{:?}",
        answer.trust.notes
    );
    let card = transaction(answer);
    assert_eq!((card.succeeded, card.index), (Some(true), Some(155)));
    assert_eq!(card.paid, Some(uint!(75_992_757_191_684_U256)));
    let sender = &card.moved[0];
    assert_eq!(sender.account, card.from);
    let [Money::Amount(eth), Money::Amount(got)] = &sender.net[..] else {
        panic!("{sender:?}");
    };
    assert!(eth.token.is_native() && eth.negative);
    assert_eq!(eth.raw, card.value);
    assert_eq!(got.scaled(), "0.047909955082769124");
    // The pool gave wstETH for WETH, and the router between kept none.
    let pool = address!("109830a1aaad605bbf02a9dfa7b0b92ec2fb7daa");
    let pool = card.moved.iter().find(|it| it.account.address == pool);
    let net = pool.unwrap().net.iter().map(|it| match it {
        Money::Amount(it) => (it.scaled(), it.token.symbol.as_str()),
        other => panic!("{other:?}"),
    });
    assert_eq!(
        net.collect::<Vec<_>>(),
        [
            ("-0.047909955082769124".into(), "wstETH"),
            ("0.06".into(), "WETH")
        ]
    );
    let router = card.to.unwrap();
    assert!(card.moved.iter().all(|it| it.account != router));
}

#[test]
fn a_swap_is_read_in_the_tokens_of_its_pool() {
    let (engine, replay) = engine("mainnet-commands");
    let hash = &recorded_transactions(&replay)[0];
    let card = transaction(questions::show(&engine, hash).unwrap());
    let names: Vec<_> = card
        .events
        .iter()
        .map(|it| it.name.as_deref().unwrap())
        .collect();
    assert_eq!(names, ["Deposit", "Transfer", "Transfer", "Swap"]);
    let swap = card.events[3].fields.as_ref().unwrap();
    assert_eq!(
        scaled(&swap[2]),
        Some(("-0.047909955082769124".into(), "wstETH"))
    );
    assert_eq!(scaled(&swap[3]), Some(("0.06".into(), "WETH")));
    let Some(Reading::Price(price)) = &swap[4].reading else {
        panic!("{swap:?}");
    };
    assert_eq!(
        (price.of.symbol.as_str(), price.per.symbol.as_str()),
        ("WETH", "wstETH")
    );
    // No rule speaks of the liquidity.
    assert_eq!(swap[5].reading, None);
}

#[test]
fn a_transaction_that_reverted_moved_nothing() {
    let (engine, replay) = engine("mainnet-commands");
    let hash = &recorded_transactions(&replay)[1];
    let card = transaction(questions::show(&engine, hash).unwrap());
    assert_eq!(card.succeeded, Some(false));
    assert_eq!((card.moved.len(), card.events.len()), (0, 0));
    assert_eq!(
        card.call.unwrap().function.unwrap().signature,
        "receiveMessage(bytes,bytes)"
    );
    assert_ne!(card.gas_used, Some(U256::ZERO));
}

/// `USDC` is a Label. What a token calls itself is only text.
#[test]
fn a_symbol_stands_for_no_address() {
    // The token with the Label `SHIB` says that it is `EVIL`.
    let (engine, _) = changed("mainnet-commands", |text| {
        assert!(text.contains("53484942"));
        text.replace("53484942", "4556494c")
    });
    let card = wallet(questions::show(&engine, questions::SHOWN[3]).unwrap());
    let has_said = card.tokens.iter().any(|it| match it {
        Money::Amount(it) => it.token.symbol == "EVIL",
        _ => false,
    });
    assert!(has_said, "{:?}", card.tokens);
    for symbol in ["EVIL", "evil", "FiatTokenV2_2", "USD Coin"] {
        let error = questions::show(&engine, symbol).unwrap_err();
        assert!(matches!(error, QueryError::Usage(_)), "{symbol}: {error}");
        let call = questions::call(symbol, "decimals()(uint8)", &[]);
        let ended = questions::ask(&engine, &call);
        assert!(matches!(ended, Err(QueryError::Usage(_))), "{ended:?}");
    }
    let error = questions::show(&engine, "nosuch").unwrap_err().to_string();
    assert!(error.contains("no label on mainnet"), "{error}");
}

/// Nothing here was held against a header, so no answer can say it was.
#[test]
fn what_a_node_says_is_never_proven() {
    let (engine, replay) = engine("mainnet-commands");
    let mut answers: Vec<Answer> = questions::SHOWN
        .iter()
        .map(|it| questions::show(&engine, it).unwrap())
        .collect();
    for hash in recorded_transactions(&replay) {
        answers.push(questions::show(&engine, &hash).unwrap());
    }
    answers.push(questions::ask(&engine, &questions::quotes()).unwrap());
    for answer in answers {
        assert_eq!(answer.trust.values, ValueWord::Rpc, "{:?}", answer.data);
        assert!(!answer.trust.is_strict());
    }
}

#[test]
fn a_target_that_is_nothing_is_refused_before_anything_is_asked() {
    let (engine, replay) = engine("mainnet-commands");
    for wrong in ["0x12", "", "@c1", "a b"] {
        assert!(questions::show(&engine, wrong).is_err(), "{wrong}");
    }
    assert_eq!(replay.asked().len(), 0);
    let nobody = b256!("00000000000000000000000000000000000000000000000000000000000000ff");
    let error = questions::show(&engine, &nobody.to_string()).unwrap_err();
    assert!(matches!(error, QueryError::Node(_)), "{error}");
}
