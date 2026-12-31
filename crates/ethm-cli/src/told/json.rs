//! The object of an answer of the told path.
//!
//! Integers are decimal strings, bytes are hex, and text that anybody could
//! have chosen is an object with `untrusted`. Where a rule says what an
//! integer is an amount of, the amount stands beside it with every digit.

use alloy_primitives::{U256, hex};
use ethm_core::json::{decimal, untrusted, untrusted_up_to};
use ethm_daemon::Thing;
use ethm_providers::{ChainId, NameOrigin};
use ethm_query::{
    Amount, Answer, BlockCard, CallCard, Called, CodeCard, ContractCard, Data, DecodedError,
    DecodedEvent, EnsCard, Money, Named, Party, Primary, Reading, Returned, Shown, Token,
    TransactionCard, WalletCard,
};
use ethm_views::Value as Said;
use serde_json::{Value, json};

use crate::{failure::Failure, json as object, line};

/// The longest message of this program's own that is given.
const MESSAGE: usize = 400;
/// The largest number that every JSON parser holds whole.
const WHOLE: u64 = (1 << 53) - 1;

/// The object. `things` have the handles in its `refs`, which name the next
/// commands.
pub(crate) fn answer(
    answer: &Answer,
    refusal: Option<&Failure>,
    things: &[Thing],
    handles: &[String],
) -> Value {
    let chain = answer.chain;
    let (verb, data) = match &answer.data {
        Data::Contract(it) => ("show", contract(chain, it)),
        Data::Wallet(it) => ("show", wallet(chain, it)),
        Data::Block(it) => ("show", block(chain, it)),
        Data::Transaction(it) => ("show", transaction(chain, it)),
        Data::Calls { calls, round_trips } => (
            "call",
            json!({
                "kind": "calls",
                "calls": calls.iter().map(call).collect::<Vec<_>>(),
                "round_trips": round_trips,
            }),
        ),
    };
    let mut whole = json!({
        "ok": refusal.is_none(),
        "ethm": env!("CARGO_PKG_VERSION"),
        "verb": verb,
        "chain": { "id": chain_id(chain.0), "name": chain.to_string() },
        "at": answer.at.map(|at| json!({
            "block": at.number.to_string(),
            "hash": at.hash,
            "time": at.time.map(|it| it.to_string()),
            "final": at.is_final,
        })),
        "trust": {
            "values": answer.trust.values,
            "names": answer.trust.names,
            "node": answer.trust.node,
            "notes": answer.trust.notes.iter().map(|it| untrusted_up_to(MESSAGE, it)).collect::<Vec<_>>(),
        },
        "data": data,
        "refs": {},
        "next": super::next(answer, things)
            .iter()
            .map(|it| line::argument(it, things, handles))
            .collect::<Vec<_>>(),
        "left_out": null,
    });
    if let Some(refusal) = refusal {
        whole["error"] = object::error(refusal)["error"].clone();
    }
    object::with_refs(chain, whole, things, handles)
}

/// A chain id: a number, or its digits where a parser could round it.
fn chain_id(id: u64) -> Value {
    match id {
        0..=WHOLE => json!(id),
        _ => json!(id.to_string()),
    }
}

/// Text from outside. What is longer than any such text may be printed is cut,
/// and all of it is beside that as bytes, which nobody takes for words.
fn text(it: &str) -> Value {
    let mut value = untrusted(it);
    if value["text"] != it {
        value["bytes"] = json!(hex::encode_prefixed(it));
    }
    value
}

fn origin(it: NameOrigin) -> &'static str {
    match it {
        NameOrigin::Exact => "exact",
        NameOrigin::LocalAbi => "local_abi",
        NameOrigin::GivenAbi => "given_abi",
        NameOrigin::PartialAbi => "partial_abi",
        NameOrigin::Label => "label",
        NameOrigin::FourByte => "4byte",
    }
}

fn named(it: &Named) -> Value {
    let mut name = untrusted(&it.text);
    name["origin"] = json!(origin(it.origin));
    name
}

fn party(it: &Party) -> Value {
    json!({ "address": it.address, "name": it.name.as_ref().map(named) })
}

fn token(it: &Token) -> Value {
    match it.is_native() {
        true => Value::Null,
        false => json!(it.address),
    }
}

/// `token` is null for the chain's own coin.
fn amount(it: &Amount) -> Value {
    let sign = if it.negative { "-" } else { "" };
    json!({
        "raw": format!("{sign}{}", it.raw),
        "decimals": it.token.decimals,
        "scaled": it.scaled(),
        "token": token(&it.token),
        "symbol": symbol(&it.token),
        "untrusted": true,
    })
}

/// It is null for the coin of a chain that nobody described.
fn symbol(it: &Token) -> Value {
    match it.is_native() && it.symbol.is_empty() {
        true => Value::Null,
        false => json!(it.symbol),
    }
}

fn coin(chain: ChainId, wei: U256) -> Value {
    amount(&Amount::new(wei, Token::native(&chain.profile())))
}

fn money(it: &Money) -> Value {
    let signed = |raw: &U256, negative: bool| format!("{}{raw}", if negative { "-" } else { "" });
    match it {
        Money::Amount(it) => json!({ "amount": amount(it) }),
        Money::Raw {
            token,
            raw,
            negative,
        } => json!({ "raw": signed(raw, *negative), "token": party(token) }),
        Money::Item {
            token,
            id,
            negative,
        } => json!({ "id": decimal(*id), "is_gain": !negative, "token": party(token) }),
    }
}

fn value(it: &Said) -> Value {
    match it {
        Said::Uint(it) => decimal(*it),
        Said::Int(it) => json!(it.to_string()),
        Said::Address(it) => json!(it),
        Said::Bool(it) => json!(it),
        Said::Bytes(it) => json!(it),
        Said::String(it) => text(it),
        Said::List(all) => all.iter().map(value).collect(),
        Said::Tuple(fields) => fields
            .iter()
            .map(|it| json!({ "name": untrusted(&it.name), "value": value(&it.value) }))
            .collect(),
    }
}

fn shown(it: &Shown) -> Value {
    let mut out = json!({ "name": untrusted(&it.name), "value": value(&it.value) });
    match &it.reading {
        None => {}
        Some(Reading::Amount(it)) => out["amount"] = amount(it),
        Some(Reading::Price(it)) => {
            let side =
                |it: &Token| json!({ "token": token(it), "symbol": symbol(it), "untrusted": true });
            out["price"] = json!({ "value": it.value, "of": side(&it.of), "per": side(&it.per) });
        }
        Some(Reading::Label(name)) => out["label"] = untrusted(name),
    }
    out
}

fn all(them: &[Shown]) -> Value {
    them.iter().map(shown).collect()
}

fn code(it: &CodeCard) -> Value {
    json!({ "hash": it.hash, "size": it.size })
}

fn contract(chain: ChainId, it: &ContractCard) -> Value {
    json!({
        "kind": "contract",
        "account": party(&it.account),
        "ens_name": it.ens_name.as_deref().map(untrusted),
        "code": code(&it.code),
        "proxy": it.proxy.as_ref().map(|proxy| json!({
            "pattern": proxy.pattern,
            "beacon": proxy.beacon.as_ref().map(party),
            "implementation": proxy.implementation.as_ref().map(party),
            "code": proxy.code.as_ref().map(code),
        })),
        "source": it.source.as_ref().map(|source| json!({
            "name": untrusted(&source.name),
            "origin": origin(source.origin),
            "compiler": untrusted(&source.compiler),
            "files": source.files,
        })),
        "balance": coin(chain, it.balance),
        "reads": it.reads.iter().map(|read| json!({
            "function": untrusted(&read.function),
            "outputs": all(&read.outputs),
        })).collect::<Vec<_>>(),
        "readable": it.readable,
    })
}

fn ens(it: &EnsCard) -> Value {
    let (primary, name) = match &it.primary {
        Primary::Same => ("same", None),
        Primary::Other(name) => ("other", Some(untrusted(name))),
        Primary::NotSet => ("not_set", None),
        Primary::Unknown => ("unknown", None),
    };
    json!({
        "resolver": it.resolver,
        "gateways": it.gateways.iter().map(|it| untrusted(it)).collect::<Vec<_>>(),
        "primary": primary,
        "primary_name": name,
    })
}

fn wallet(chain: ChainId, it: &WalletCard) -> Value {
    json!({
        "kind": "wallet",
        "account": party(&it.account),
        "ens_name": it.ens_name.as_deref().map(untrusted),
        "ens": it.ens.as_ref().map(ens),
        "nonce": it.nonce.to_string(),
        "delegate": it.delegate.as_ref().map(party),
        "balance": coin(chain, it.balance),
        "tokens": it.tokens.iter().map(money).collect::<Vec<_>>(),
        "tokens_checked": it.checked,
        "tokens_silent": it.silent,
    })
}

/// What only receipts say is null without them.
fn block(chain: ChainId, it: &BlockCard) -> Value {
    let outcome = it.outcome.as_ref();
    let sent = outcome.and_then(|it| it.sent.as_ref());
    json!({
        "kind": "block",
        "parent": it.parent,
        "transactions": it.transactions,
        "reverted": sent.map(|it| it.reverted),
        "gas_used": it.gas_used.to_string(),
        "gas_limit": it.gas_limit.to_string(),
        "base_fee": it.base_fee.map(decimal),
        "sent": sent.map(|it| coin(chain, it.sum)),
        "senders": sent.map(|it| it.senders),
        "token_transfers": sent.map(|it| it.token_transfers),
        "tokens": sent.map(|it| it.tokens),
        "busiest": outcome.map(|it| it.busiest.iter().map(|(contract, events)| json!({
            "contract": party(contract),
            "events": events,
        })).collect::<Vec<_>>()),
        "emitters": outcome.map(|it| it.emitters),
    })
}

fn called(it: &CallCard) -> Value {
    json!({
        "data": it.data,
        "function": it.function.as_ref().map(|function| json!({
            "name": untrusted(&function.name),
            "signature": text(&function.signature),
            "origin": origin(function.origin),
            "arguments": function.arguments.as_deref().map(all),
        })),
    })
}

fn event(it: &DecodedEvent) -> Value {
    json!({
        "index": it.index,
        "emitter": party(&it.emitter),
        "name": it.name.as_deref().map(untrusted),
        "origin": it.origin.map(origin),
        "fields": it.fields.as_deref().map(all),
        "topics": it.topics,
        "data": it.data,
    })
}

fn transaction(chain: ChainId, it: &TransactionCard) -> Value {
    json!({
        "kind": "transaction",
        "hash": it.hash,
        "index": it.index,
        "succeeded": it.succeeded,
        "from": party(&it.from),
        "to": it.to.as_ref().map(party),
        "created": it.created.as_ref().map(party),
        "value": coin(chain, it.value),
        "call": it.call.as_ref().map(called),
        "nonce": it.nonce.to_string(),
        "gas_limit": it.gas_limit.to_string(),
        "gas_used": it.gas_used.map(decimal),
        "paid": it.paid.map(|it| coin(chain, it)),
        "moved": it.moved.iter().map(|it| json!({
            "account": party(&it.account),
            "net": it.net.iter().map(money).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "events": it.events.iter().map(event).collect::<Vec<_>>(),
    })
}

fn error(it: &DecodedError) -> Value {
    json!({
        "name": untrusted(&it.name),
        "selector": it.selector,
        "arguments": all(&it.arguments),
        "origin": it.origin.map(origin),
    })
}

fn call(it: &Called) -> Value {
    let mut out = json!({
        "contract": it.contract.as_ref().map(party),
        "function": it.view.as_ref().map(|view| untrusted(&view.function.name)),
        "data": it.view.as_ref().map(|view| view.spec.call.clone()),
        "from": it.from,
        "names": it.names.map(origin),
    });
    let (ended, key, what) = match &it.returned {
        Returned::Values(values) => ("returned", "outputs", all(values)),
        Returned::Bytes(bytes) => ("returned", "bytes", json!(bytes)),
        Returned::Reverted { data, error: said } => (
            "reverted",
            "revert",
            json!({ "data": data, "error": said.as_ref().map(error) }),
        ),
        Returned::Failed(wrong) => (
            "no_answer",
            "problem",
            json!({ "is_usage": wrong.is_usage, "message": untrusted_up_to(MESSAGE, &wrong.problem) }),
        ),
    };
    out["ended"] = json!(ended);
    out[key] = what;
    out
}

#[cfg(test)]
mod tests {
    use alloy_primitives::{Address, B256};
    use ethm_query::{At, Trust, ValueWord};

    use super::*;

    fn wallet_on(chain: u64, primary: &str) -> Answer {
        let account = Party {
            address: Address::repeat_byte(0x11),
            name: None,
        };
        Answer {
            chain: ChainId(chain),
            at: Some(At {
                number: 7,
                hash: B256::repeat_byte(1),
                time: None,
                is_final: None,
            }),
            trust: Trust::of("http://127.0.0.1".into(), [ValueWord::Rpc], []),
            data: Data::Wallet(Box::new(WalletCard {
                account,
                ens_name: None,
                ens: Some(EnsCard {
                    resolver: None,
                    gateways: Vec::new(),
                    primary: Primary::Other(primary.into()),
                }),
                nonce: 1,
                delegate: None,
                balance: U256::from(1_500_000_000_000_000_000_u64),
                tokens: Vec::new(),
                checked: 0,
                silent: 0,
            })),
        }
    }

    fn printed(answer: &Answer) -> String {
        let lines = super::super::card(answer, None, None);
        let handles = vec!["@c1".to_owned(); line::things(&lines).len()];
        line::write(&lines, &handles, false)
    }

    /// 2^53 + 1 is the first number that a JSON parser rounds.
    #[test]
    fn a_chain_id_is_never_rounded() {
        let id = |chain| {
            let whole = answer(&wallet_on(chain, "a.eth"), None, &[], &[]);
            whole["chain"]["id"].clone()
        };
        assert_eq!(id(9_007_199_254_740_993), json!("9007199254740993"));
        assert_eq!(id((1 << 53) - 1), json!(9_007_199_254_740_991_u64));
        assert_eq!(id(8453), json!(8453));
    }

    #[test]
    fn the_coin_of_a_chain_nobody_described_has_no_made_up_name() {
        let shown = |chain| {
            let answer = wallet_on(chain, "a.eth");
            let text = printed(&answer);
            let symbol =
                super::answer(&answer, None, &[], &[])["data"]["balance"]["symbol"].clone();
            (text, symbol)
        };
        let (text, symbol) = shown(9_007_199_254_740_993);
        assert!(
            !text.contains("ETH") && text.contains("1.5 native"),
            "{text}"
        );
        assert_eq!(symbol, Value::Null);
        let (text, symbol) = shown(8453);
        assert!(text.contains("1.5 ETH"), "{text}");
        assert_eq!(symbol, "ETH");
    }

    /// Text from the chain is quoted, escaped and cut at 64 characters in both
    /// forms, and what was cut is there as bytes.
    #[test]
    fn long_text_from_the_chain_is_cut_in_both_forms() {
        let long = format!("{}\u{1b}[2J.eth", "a".repeat(80));
        let answer = wallet_on(1, &long);
        let text = printed(&answer);
        assert!(!text.contains(&"a".repeat(65)), "{text}");
        assert!(text.contains(&format!("\"{}", "a".repeat(60))), "{text}");
        let it = super::text(&long);
        assert_eq!(it["untrusted"], true);
        assert!(it["text"].as_str().unwrap().chars().count() <= 65, "{it}");
        assert_eq!(it["bytes"], hex::encode_prefixed(&long));
        assert!(super::text("short").get("bytes").is_none());
    }
}
