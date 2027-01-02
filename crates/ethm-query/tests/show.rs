//! What `show` answers, by what a live node said once. The numbers that are
//! written here are what `cast` gives for the same block.

mod common;
mod questions;

use alloy_primitives::{U256, U512, address, b256, uint};
use common::{changed, engine, round_trips};
use ethm_providers::{NameOrigin, RpcCall};
use ethm_query::{
    Answer, BlockCard, ContractCard, Data, Money, NameWord, Older, Primary, QueryError, Reading,
    Shown, TransactionCard, ValueWord, WalletCard,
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
    assert_eq!(
        trips, 4,
        "what is there, what it says, and beside that what it emitted and its storage root"
    );
    let (warm, trips) = round_trips(&replay, ask);
    assert_eq!(
        trips, 4,
        "the head, all at once when the first is known, and the same two beside that"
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
    assert_eq!(trips, 5);
    assert_eq!(round_trips(&replay, ask).1, 4);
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
    let ask = || questions::show(&engine, "vitalik.eth").unwrap();
    let (answer, trips) = round_trips(&replay, ask);
    // Eight to find its older transactions and read them. The others are the
    // block, the name, whose name it is, all it holds, the code that it runs,
    // its storage root and how what it did is called.
    assert_eq!(trips, 16);
    assert_eq!(answer.trust.values, ValueWord::Rpc);
    // Its handle keeps this.
    let [resolved] = &answer.resolved[..] else {
        panic!("one name was asked for: {:?}", answer.resolved);
    };
    assert_eq!(resolved.name, "vitalik.eth");
    let asked_for = resolved.address;
    let card = wallet(answer);
    assert_eq!(card.account.address, asked_for);
    assert_eq!(card.ens_name.as_deref(), Some("vitalik.eth"));
    let ens = card.ens.unwrap();
    assert!(ens.resolver.is_some());
    assert_eq!(ens.primary, Primary::Same);
    assert_eq!((card.checked, card.silent), (32, 0));
    let weth = card.tokens.iter().find_map(|it| match it {
        Money::Amount(amount) if amount.token.symbol == "WETH" => Some(amount.scaled()),
        _ => None,
    });
    assert_eq!(weth.as_deref(), Some("2.20636856589838168"));
}

/// The node has all state, so the transactions are found by when the nonce went
/// up, however long ago that was. No index of the chain is asked.
#[test]
fn a_node_with_all_state_says_what_a_wallet_did_last() {
    let (engine, _) = engine("mainnet-commands");
    let answer = questions::show(&engine, "vitalik.eth").unwrap();
    let at = answer.at.unwrap().number;
    let card = wallet(answer);
    let did = card.activity.unwrap();
    assert_eq!((did.blocks.from, did.blocks.to), (at - 49, at));
    assert_eq!(did.transactions.len(), 5);
    assert_eq!((did.more, did.older), (false, None));
    let blocks: Vec<u64> = did.transactions.iter().map(|it| it.block).collect();
    assert!(blocks.is_sorted_by(|one, other| one >= other), "{blocks:?}");
    assert!(blocks[0] < at - 100_000, "{blocks:?}");
    let own = did.transactions.iter();
    assert!(own.clone().all(|it| it.from == card.account));
    let mut called = own.map(|it| it.call.as_ref()?.name.as_deref());
    assert_eq!(called.next_back(), Some(Some("setContenthash")));
}

/// A node that keeps the state of the last blocks says so in one round trip,
/// and nobody else is asked.
#[test]
fn a_node_without_old_state_says_that_there_is_more() {
    let (engine, replay) = engine("mainnet-pruned");
    let (answer, trips) = round_trips(&replay, || {
        questions::show(&engine, questions::SHOWN[3]).unwrap()
    });
    let card = wallet(answer);
    let did = card.activity.unwrap();
    assert_eq!(did.older, Some(Older::NotKept));
    assert!(
        did.transactions
            .iter()
            .all(|it| it.block >= did.blocks.from)
    );
    let counts = replay.asked().into_iter().filter(|it| {
        let is_count = |it: &RpcCall| it.method == "eth_getTransactionCount";
        it.iter().filter(|it| is_count(it)).count() == 3
    });
    assert_eq!(counts.count(), 1, "in one of {trips} round trips");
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

/// A swap over a router that is paid in ETH, and a transaction that failed.
const SWAP: &str = "0xbc92464e9ee7bbbb60a60f02212681e045810eeb7f3b88397d082379bca2838f";
const REVERTED: &str = "0x7e6f4a68858fda8f00e712caae57bf5a9960798e9d92e38feadf9894df0b81db";

#[test]
fn a_transaction_says_what_moved() {
    let (engine, replay) = engine("mainnet-commands");
    let (answer, trips) = round_trips(&replay, || questions::show(&engine, SWAP));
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
    assert_eq!(eth.raw, U512::from(card.value));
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
    let (engine, _) = engine("mainnet-commands");
    let card = transaction(questions::show(&engine, SWAP).unwrap());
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
    let (engine, _) = engine("mainnet-commands");
    let card = transaction(questions::show(&engine, REVERTED).unwrap());
    assert_eq!(card.succeeded, Some(false));
    assert_eq!((card.moved.len(), card.events.len()), (0, 0));
    assert_eq!(
        card.call.unwrap().function.unwrap().signature,
        "receiveMessage(bytes,bytes)"
    );
    assert_ne!(card.gas_used, Some(U256::ZERO));
}

/// The function is one of the code that the wallet runs, and the wallet has no
/// ABI of its own.
#[test]
fn a_call_of_a_wallet_is_read_by_the_code_it_runs() {
    let (engine, _) = engine("mainnet-delegated");
    let card = transaction(questions::show(&engine, questions::CALLS_ITSELF).unwrap());
    let to = card.to.unwrap();
    assert_eq!((&card.from, to.name.as_ref()), (&to, None));
    let delegate = card.delegate.unwrap();
    assert_eq!(
        delegate.address,
        address!("5A7FC11397E9a8AD41BF10bf13F22B0a63f96f6d")
    );
    assert_eq!(delegate.name.unwrap().text, "AmbireAccount7702");
    let call = card.call.unwrap();
    assert_eq!(call.data[..4], [0xab, 0xc5, 0x34, 0x5e]);
    let function = call.function.unwrap();
    // The ABI says so, for it has the name of the argument too.
    assert_eq!(
        function.signature,
        "executeBySender((address,uint256,bytes)[])"
    );
    assert_eq!(function.arguments.unwrap()[0].name, "calls");
}

/// The node names no signer. That wallet ran the code of the delegate after
/// this transaction, as `cast code` says.
#[test]
fn a_transaction_says_who_signed_to_run_which_code() {
    let (engine, _) = engine("mainnet-delegated");
    let card = transaction(questions::show(&engine, questions::SIGNED).unwrap());
    let [signed] = &card.authorizations[..] else {
        panic!("{:?}", card.authorizations);
    };
    let authority = signed.authority.as_ref().unwrap().address;
    assert_eq!(
        authority,
        address!("e5a0c57f6b48ad9f7f1e87bf0be99e8eb49d3bfc")
    );
    let delegate = signed.delegate.as_ref().unwrap().address;
    assert_eq!(
        delegate,
        address!("2d4b708594e4a349adc9e5591640646118421b73")
    );
    assert_eq!((signed.chain, signed.nonce), (Some(U256::ONE), 0));

    // Each part of it is signed for.
    let (engine, _) = changed("mainnet-delegated", |text| {
        let other = "0x2d4b708594e4a349adc9e5591640646118421b74";
        text.replace("0x2d4b708594e4a349adc9e5591640646118421b73", other)
    });
    let card = transaction(questions::show(&engine, questions::SIGNED).unwrap());
    let other = card.authorizations[0].authority.as_ref();
    assert_ne!(other.map(|it| it.address), Some(authority));
}

/// The node dropped the receipt and kept the transaction, which says where it
/// is. What came of it is the one thing that is not known.
#[test]
fn a_transaction_without_a_receipt_is_in_its_block() {
    let (engine, replay) = engine("mainnet-delegated");
    let answer = questions::show(&engine, questions::WITHOUT_RECEIPT).unwrap();
    let at = answer.at.unwrap();
    assert_eq!((at.number, at.is_final), (26_714_793, Some(true)));
    let notes = &answer.trust.notes;
    assert!(
        notes.iter().any(|it| it.contains("not on this node")),
        "{notes:?}"
    );
    assert!(answer.trust.archives.is_empty());
    let card = transaction(answer);
    assert_eq!((card.index, card.succeeded), (Some(185), None));
    assert!(card.lacks_receipt);
    assert_eq!(
        (card.gas_used, card.paid, card.moved.len()),
        (None, None, 0)
    );
    let receipts = replay.asked().concat();
    assert!(
        receipts
            .iter()
            .any(|it| it.method == "eth_getTransactionReceipt")
    );
}

/// The root of its storage answers whether a wallet keeps anything beside the
/// code it runs.
#[test]
fn what_runs_code_says_whether_its_storage_is_empty() {
    let (engine, _) = engine("mainnet-delegated");
    let card = wallet(questions::show(&engine, questions::VITALIK).unwrap());
    assert!(card.delegate.is_some());
    assert!(card.storage.unwrap().is_empty());
    let card = contract(questions::show(&engine, questions::WETH).unwrap());
    assert!(!card.storage.unwrap().is_empty());
    // A node that gives no proofs is no reason to say less of anything else.
    let (engine, _) = changed("mainnet-delegated", |text| {
        text.replace("eth_getProof", "eth_noProof")
    });
    let card = contract(questions::show(&engine, questions::WETH).unwrap());
    assert_eq!(card.storage, None);
    assert_eq!(card.account.name.unwrap().text, "WETH");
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
    let (engine, _) = engine("mainnet-commands");
    let mut answers: Vec<Answer> = questions::SHOWN
        .iter()
        .map(|it| questions::show(&engine, it).unwrap())
        .collect();
    for hash in [SWAP, REVERTED] {
        answers.push(questions::show(&engine, hash).unwrap());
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
