//! The object of an answer of the told path.
//!
//! Integers are decimal strings, bytes are hex, and text that anybody could
//! have chosen is an object with `untrusted`. Where a rule says what an
//! integer is an amount of, the amount stands beside it with every digit.

use alloy_primitives::{U256, U512, hex};
use ethm_core::Class;
use ethm_core::json::{decimal, untrusted, untrusted_up_to};
use ethm_providers::{ChainId, NameOrigin};
use ethm_query::proven::Thing;
use ethm_query::{
    ActivityLine, Allowed, Amount, Answer, Approval, At, BlockCard, Blocks, CallCard, Called,
    CodeCard, Compared, ContractCard, Data, DecodedError, DecodedEvent, DiffCard, Difference,
    Ended, Ending, EnsCard, Flow, Found, FrameCard, Group, GroupKey, Kind, LogsCard, Money, Moved,
    Named, NamedView, NetLine, Older, Party, Primary, ProxyCard, Reading, Returned, Shown,
    SimulationCard, SourceCard, SourceFound, Stopped, StorageRoot, Subject, TailBlock, TailCard,
    Tailed, Token, TransactionCard, WalletCard, WhyCard,
};
use ethm_views::Value as Said;
use serde_json::{Value, json};

use super::{Extra, Written};
use crate::{failure::Failure, json as object, line, source as of_source};

/// The longest message of this program's own that is given.
const MESSAGE: usize = 400;
/// The largest number that every JSON parser holds whole.
const WHOLE: u64 = (1 << 53) - 1;

/// The object. `things` have the handles in its `refs`, which name the next
/// commands.
pub(crate) fn answer(
    answer: &Answer,
    extra: Extra<'_>,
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
        Data::Event(it) => {
            let mut one = event(it);
            one["kind"] = json!("event");
            ("show", one)
        }
        Data::Logs(it) => ("logs", logs(it)),
        Data::Tail(it) => ("tail", tail(chain, it, extra)),
        Data::Diff(it) => ("diff", diff(chain, it, extra)),
        Data::Simulation(it) => ("sim", simulation(chain, it)),
        Data::Why(it) => ("why", why(it)),
        Data::Path(it) => ("why", transaction(chain, it)),
        Data::Source(it) => ("source", source(it, extra)),
    };
    let mut whole = json!({
        "ok": refusal.is_none(),
        "ethm": env!("CARGO_PKG_VERSION"),
        "verb": verb,
        "chain": self::chain(chain),
        "at": answer.at.map(|at| json!({
            "block": at.number.to_string(),
            "hash": at.hash,
            "time": at.time.map(|it| it.to_string()),
            "final": at.is_final,
        })),
        "trust": {
            "values": answer.trust.values,
            "basis": answer.trust.basis,
            "names": answer.trust.names,
            "node": answer.trust.node,
            "archives": answer.trust.archives.iter().map(|it| json!({
                "node": it.node,
                "answered": it.answered,
            })).collect::<Vec<_>>(),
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

/// A chain, by its id and its name.
pub(crate) fn chain(chain: ChainId) -> Value {
    json!({ "id": chain_id(chain.0), "name": chain.to_string() })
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
    let signed = |raw: &U512, negative: bool| format!("{}{raw}", if negative { "-" } else { "" });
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

fn proxy(it: &ProxyCard) -> Value {
    json!({
        "pattern": it.pattern,
        "beacon": it.beacon.as_ref().map(party),
        "implementation": it.implementation.as_ref().map(party),
        "code": it.code.as_ref().map(code),
    })
}

fn source_card(it: &SourceCard) -> Value {
    json!({
        "name": untrusted(&it.name),
        "origin": origin(it.origin),
        "compiler": untrusted(&it.compiler),
        "files": it.files,
    })
}

fn source(it: &SourceFound, extra: Extra<'_>) -> Value {
    json!({
        "kind": "source",
        "account": party(&it.account),
        "code": code(&it.code),
        "proxy": it.proxy.as_ref().map(proxy),
        "source": source_card(&it.source),
        "untrusted": of_source::object(&it.part, extra.form),
        "written_to": extra.form.saved,
    })
}

fn contract(chain: ChainId, it: &ContractCard) -> Value {
    json!({
        "kind": "contract",
        "account": party(&it.account),
        "ens_name": it.ens_name.as_deref().map(untrusted),
        "code": code(&it.code),
        "proxy": it.proxy.as_ref().map(proxy),
        "source": it.source.as_ref().map(source_card),
        "balance": coin(chain, it.balance),
        "storage": it.storage.map(storage),
        "reads": it.reads.iter().map(|read| json!({
            "function": untrusted(&read.function),
            "outputs": all(&read.outputs),
        })).collect::<Vec<_>>(),
        "readable": it.readable,
        "recent": it.recent.as_ref().map(|it| json!({
            "blocks": blocks(&it.blocks),
            "events": it.count,
            "kinds": kinds(&it.kinds),
        })),
    })
}

fn storage(it: StorageRoot) -> Value {
    json!({ "root": it.0, "is_empty": it.is_empty() })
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
        "storage": it.storage.map(storage),
        "balance": coin(chain, it.balance),
        "tokens": it.tokens.iter().map(money).collect::<Vec<_>>(),
        "tokens_checked": it.checked,
        "tokens_checked_recent": it.checked_recent,
        "tokens_silent": it.silent,
        "activity": it.activity.as_ref().map(|it| json!({
            "blocks": blocks(&it.blocks),
            "transactions": it.transactions.iter().map(activity).collect::<Vec<_>>(),
            "has_more": it.more,
            "older": match &it.older {
                None => Value::Null,
                Some(Older::NotKept) => json!({ "reason": "not_kept" }),
                Some(Older::Failed(problem)) => json!({
                    "reason": "failed",
                    "message": untrusted_up_to(MESSAGE, problem),
                }),
            },
        })),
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
        "block": it.block.to_string(),
        "tx": it.transaction,
        "emitter": party(&it.emitter),
        "name": it.name.as_deref().map(untrusted),
        "origin": it.origin.map(origin),
        "fields": it.fields.as_deref().map(all),
        "topics": it.topics,
        "data": it.data,
    })
}

fn blocks(it: &Blocks) -> Value {
    json!({
        "from": it.from.to_string(),
        "to": it.to.to_string(),
        "count": it.count(),
        "seconds": it.seconds,
        "asked_from": it.asked.map(|it| it.to_string()),
    })
}

fn kind(it: &Kind) -> Value {
    json!({ "name": it.name.as_deref().map(untrusted), "origin": it.origin.map(origin) })
}

fn kinds(all: &[(Kind, usize)]) -> Value {
    let one = |(it, count): &(Kind, usize)| {
        let mut one = kind(it);
        one["count"] = json!(count);
        one
    };
    all.iter().map(one).collect()
}

fn moneys(all: &[Money]) -> Value {
    all.iter().map(money).collect()
}

fn moved(all: &[Moved]) -> Value {
    let one = |it: &Moved| json!({ "account": party(&it.account), "net": moneys(&it.net) });
    all.iter().map(one).collect()
}

fn events(them: &[DecodedEvent]) -> Value {
    them.iter().map(event).collect()
}

fn activity(it: &ActivityLine) -> Value {
    json!({
        "hash": it.hash,
        "block": it.block.to_string(),
        "from": party(&it.from),
        "to": it.to.as_ref().map(party),
        "succeeded": it.succeeded,
        "call": it.call.as_ref().map(kind),
        "net": moneys(&it.net),
    })
}

fn subjects(all: &[Subject]) -> Value {
    let one = |it: &Subject| {
        let mut one = party(&it.account);
        one["ens_name"] = json!(it.ens_name.as_deref().map(untrusted));
        one
    };
    all.iter().map(one).collect()
}

fn group_key(it: &GroupKey) -> Value {
    match it {
        GroupKey::Field(it) => shown(it),
        GroupKey::Contract(it) => json!({ "contract": party(it) }),
        GroupKey::Transaction { hash, block } => {
            json!({ "tx": hash, "block": block.to_string() })
        }
        GroupKey::Block(block) => json!({ "block": block.to_string() }),
        GroupKey::Event(it) => json!({ "event": kind(it) }),
    }
}

fn group(it: &Group) -> Value {
    json!({
        "key": it.key.iter().map(group_key).collect::<Vec<_>>(),
        "count": it.count,
        "sums": it.sums.iter().map(|(field, sum)| json!({
            "field": untrusted(field),
            "amount": amount(sum),
        })).collect::<Vec<_>>(),
    })
}

fn flow(it: &Flow) -> Value {
    let lines = |all: &[NetLine]| -> Value {
        let one = |it: &NetLine| {
            json!({
                "account": party(&it.account),
                "net": money(&it.net),
                "largest": money(&it.largest),
                "largest_tx": it.by,
            })
        };
        all.iter().map(one).collect()
    };
    json!({
        "token": party(&it.token),
        "events": it.events,
        "accounts": it.accounts,
        "gained": lines(&it.gained),
        "lost": lines(&it.lost),
    })
}

fn logs(it: &LogsCard) -> Value {
    let mut out = json!({
        "kind": "logs",
        "targets": subjects(&it.targets),
        "event": it.event.as_deref().map(untrusted),
        "blocks": blocks(&it.blocks),
        "stopped": it.stopped.as_deref().map(|it| untrusted_up_to(MESSAGE, it)),
        "count": it.count,
        "transactions": it.transactions,
        "kinds": kinds(&it.kinds),
    });
    match &it.found {
        Found::Events(all) => out["events"] = events(all),
        Found::Groups {
            fields,
            groups,
            total,
        } => {
            out["grouped_by"] = json!(fields);
            out["group_count"] = json!(total);
            out["groups"] = groups.iter().map(group).collect();
        }
        Found::Net { flows, tokens } => {
            out["token_count"] = json!(tokens);
            out["net"] = flows.iter().map(flow).collect();
        }
    }
    out
}

/// What was written, or null when nobody said.
fn writes(extra: Extra<'_>) -> Value {
    let Some(it) = extra.writes else {
        return Value::Null;
    };
    match &it.found {
        Written::Counts(blocks) => json!({
            "blocks": blocks.iter().map(|(block, writes)| json!({
                "number": block.to_string(),
                "writes": writes,
            })).collect::<Vec<_>>(),
            "is_proven": it.is_proven,
        }),
        Written::Moved {
            writes,
            places,
            named,
        } => json!({
            "writes": writes,
            "places": places,
            "named": named.iter().map(ethm_core::json::fact).collect::<Vec<_>>(),
            "is_proven": it.is_proven,
        }),
    }
}

fn view(it: &NamedView) -> Value {
    json!({
        "contract": it.call.spec.target,
        "function": untrusted(&it.call.function.name),
        "data": it.call.spec.call,
        "names": it.names.map(origin),
    })
}

fn tail(chain: ChainId, it: &TailCard, extra: Extra<'_>) -> Value {
    let mut out = json!({
        "kind": "tail",
        "contracts": subjects(&it.targets),
        "range": blocks(&it.blocks),
        "head": { "number": it.last.number.to_string(), "hash": it.last.hash },
        "is_reorg": it.is_reorg,
        "followed": it.followed.iter().map(|it| json!({
            "view": view(&it.view),
            "before": all(&it.before),
            "after": all(&it.after),
        })).collect::<Vec<_>>(),
        "writes": writes(extra),
    });
    out["blocks"] = match &it.found {
        Tailed::Blocks(lines) => lines
            .iter()
            .map(|it| {
                let mut one = block(chain, &it.block);
                one["number"] = json!(it.number.to_string());
                one["hash"] = json!(it.hash);
                one["time"] = json!(it.time.to_string());
                one
            })
            .collect(),
        Tailed::Targets(found) => found.iter().map(|one| tail_block(it, one)).collect(),
    };
    out
}

fn tail_block(card: &TailCard, it: &TailBlock) -> Value {
    json!({
        "number": it.number.to_string(),
        "hash": it.hash,
        "time": it.time.to_string(),
        "events": kinds(&it.kinds),
        "calls": kinds(&it.calls),
        "net": moved(&it.net),
        "views": it.moves.iter().map(|it| json!({
            "view": card.followed.get(it.view).map(|it| view(&it.view)),
            "before": all(&it.before),
            "after": all(&it.after),
        })).collect::<Vec<_>>(),
        "transactions": it.transactions.iter().map(|it| json!({
            "hash": it.hash,
            "from": party(&it.from),
            "to": it.to.as_ref().map(party),
            "succeeded": it.succeeded,
            "call": it.call.as_ref().map(kind),
            "events": events(&it.events),
            "net": moved(&it.net),
        })).collect::<Vec<_>>(),
    })
}

fn diff(chain: ChainId, it: &DiffCard, extra: Extra<'_>) -> Value {
    let at = |it: &At| {
        json!({
            "number": it.number.to_string(),
            "hash": it.hash,
            "time": it.time.map(|it| it.to_string()),
        })
    };
    let side = |it: &Option<Party>| it.as_ref().map(party);
    json!({
        "kind": "diff",
        "account": party(&it.after.account),
        "ens_name": it.after.ens_name.as_deref().map(untrusted),
        "after": at(&it.from),
        "to": at(&it.to),
        "is_compared": it.is_compared,
        "runs": it.runs.as_ref().map(|it| json!({
            "before": side(&it.before),
            "after": side(&it.after),
            "block": it.by.map(|(block, _)| block.to_string()),
            "tx": it.by.map(|(_, hash)| hash),
        })),
        "code": code(&it.after.code),
        "balance": { "before": coin(chain, it.balance), "after": coin(chain, it.after.balance) },
        "changed": it.changed.iter().map(|it| json!({
            "function": untrusted(&it.function),
            "before": it.before.as_deref().map(all),
            "after": it.after.as_deref().map(all),
        })).collect::<Vec<_>>(),
        "same": it.same,
        "events": {
            "blocks": blocks(&it.blocks),
            "count": it.count,
            "kinds": kinds(&it.kinds),
            "samples": events(&it.samples),
        },
        "writes": writes(extra),
    })
}

fn transaction(chain: ChainId, it: &TransactionCard) -> Value {
    json!({
        "kind": "transaction",
        "hash": it.hash,
        "index": it.index,
        "lacks_receipt": it.lacks_receipt,
        "succeeded": it.succeeded,
        "from": party(&it.from),
        "to": it.to.as_ref().map(party),
        "delegate": it.delegate.as_ref().map(party),
        "authorizations": it.authorizations.iter().map(|it| json!({
            "authority": it.authority.as_ref().map(party),
            "delegate": it.delegate.as_ref().map(party),
            "chain": it.chain.map(decimal),
            "nonce": it.nonce.to_string(),
        })).collect::<Vec<_>>(),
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
        "replay": it.replay.as_ref().map(|it| {
            let mut one = ended(&it.ended);
            one["ran"] = json!(if it.is_here { "here" } else { "at the node" });
            one["path"] = path(chain, &it.path);
            one
        }),
    })
}

/// How something that ran ended, in the words that a call has for it.
fn ended(it: &Ended) -> Value {
    match it {
        Ended::Succeeded(Returned::Values(values)) => {
            json!({ "ended": "returned", "outputs": all(values) })
        }
        Ended::Succeeded(Returned::Bytes(bytes)) => json!({ "ended": "returned", "bytes": bytes }),
        Ended::Succeeded(_) => json!({ "ended": "returned" }),
        Ended::Reverted { data, error: said } => json!({
            "ended": "reverted",
            "revert": { "data": data, "error": said.as_ref().map(error) },
        }),
        Ended::Halted(rule) => {
            json!({ "ended": "halted", "reason": untrusted_up_to(MESSAGE, rule) })
        }
    }
}

fn path(chain: ChainId, all: &[FrameCard]) -> Value {
    let one = |it: &FrameCard| {
        let mut one = ended(&it.ended);
        one["kind"] = json!(it.kind.word());
        one["from"] = party(&it.from);
        one["to"] = json!(it.to.as_ref().map(party));
        one["code"] = json!(it.code.as_ref().map(party));
        one["call"] = json!(it.call.as_ref().map(called));
        one["value"] = coin(chain, it.value);
        one
    };
    all.iter().map(one).collect()
}

fn approval(it: &Approval) -> Value {
    let (allowed, sum, id) = match &it.allowed {
        Allowed::Nothing => ("nothing", None, None),
        Allowed::Some(sum) => ("some", Some(money(sum)), None),
        Allowed::Everything => ("everything", None, None),
        Allowed::Item(id) => ("item", None, Some(decimal(*id))),
        Allowed::EveryItem => ("every_item", None, None),
    };
    json!({
        "owner": party(&it.owner),
        "spender": party(&it.spender),
        "token": party(&it.token),
        "through": it.through.as_ref().map(party),
        "allowed": allowed,
        "sum": sum,
        "id": id,
    })
}

/// `writes` is null where nothing ran here, which is not the same as none.
fn simulation(chain: ChainId, it: &SimulationCard) -> Value {
    let transactions = it.transactions.iter().map(|it| {
        let mut one = ended(&it.ended);
        one["from"] = party(&it.from);
        one["to"] = json!(it.to.as_ref().map(party));
        one["value"] = coin(chain, it.value);
        one["call"] = json!(it.call.as_ref().map(called));
        one["gas_used"] = json!(it.gas_used.to_string());
        one["events"] = events(&it.events);
        one["path"] = path(chain, &it.path);
        one
    });
    let (result, reason, differences) = match &it.compared {
        Compared::Agree => ("agree", None, Vec::new()),
        Compared::Differ(all) => {
            let one = |it: &Difference| {
                json!({
                    "transaction": it.transaction,
                    "about": it.about,
                    "node": untrusted_up_to(MESSAGE, &it.node),
                    "here": untrusted_up_to(MESSAGE, &it.here),
                })
            };
            ("differ", None, all.iter().map(one).collect())
        }
        Compared::OnlyNode(why) => ("only_node", Some(why), Vec::new()),
        Compared::OnlyHere(why) => ("only_here", Some(why), Vec::new()),
    };
    json!({
        "kind": "simulation",
        "transactions": transactions.collect::<Vec<_>>(),
        "stopped": it.stopped.as_ref().map(|it| match it {
            Stopped::NotEnough { sender, has, value, needs } => json!({
                "reason": "not_enough",
                "sender": sender,
                "has": coin(chain, *has),
                "sends": coin(chain, *value),
                "needs": coin(chain, *needs),
            }),
            Stopped::Invalid(problem) => json!({
                "reason": "invalid",
                "message": untrusted_up_to(MESSAGE, problem),
            }),
        }),
        "moved": moved(&it.moved),
        "approvals": it.approvals.iter().map(approval).collect::<Vec<_>>(),
        "writes": it.writes.as_ref().map(|all| {
            let of = |class| all.iter().filter(|it| it.class() == Some(class)).count();
            json!({
                "count": all.len(),
                "named": of(Class::Named),
                "located": of(Class::Located),
                "dark": of(Class::Dark),
                "facts": all.iter().map(ethm_core::json::fact).collect::<Vec<_>>(),
            })
        }),
        "base_fee": it.base_fee.map(decimal),
        "overrides": it.spec.overrides(),
        "compared": {
            "result": result,
            "reason": reason.map(|it| untrusted_up_to(MESSAGE, it)),
            "differences": differences,
        },
    })
}

fn why(it: &WhyCard) -> Value {
    let side = |it: &Option<Vec<Shown>>| it.as_deref().map(all);
    let end = |it: &Ending| it.returned().map(all);
    json!({
        "kind": "why",
        "contract": party(&it.contract),
        "view": view(&it.view),
        "range": blocks(&it.blocks),
        "before": end(&it.before),
        "after": end(&it.after),
        "gaps": it.gaps.iter().map(|it| json!({
            "from": it.from.to_string(),
            "to": it.to.to_string(),
            "moved": it.moved,
        })).collect::<Vec<_>>(),
        "reads": it.reads.iter().map(party).collect::<Vec<_>>(),
        "has_change_lists": it.has_change_lists,
        "moves": it.moves.iter().map(|it| json!({
            "block": it.number.to_string(),
            "hash": it.hash,
            "time": it.time.to_string(),
            "before": side(&it.before),
            "after": side(&it.after),
            "events_beside": kinds(&it.beside),
            "transactions_beside": it.transactions,
            "transaction_count": it.transactions_in_all,
            "is_narrowed": it.is_narrowed,
        })).collect::<Vec<_>>(),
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
    use ethm_query::{Trust, ValueWord};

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
            resolved: Vec::new(),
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
                storage: None,
                balance: U256::from(1_500_000_000_000_000_000_u64),
                tokens: Vec::new(),
                checked: 0,
                checked_recent: 0,
                silent: 0,
                activity: None,
            })),
        }
    }

    fn printed(answer: &Answer) -> String {
        let lines = super::super::card(answer, Extra::default(), None);
        let handles = vec!["@c1".to_owned(); line::things(&lines).len()];
        line::write(&lines, &handles, false)
    }

    /// 2^53 + 1 is the first number that a JSON parser rounds.
    #[test]
    fn a_chain_id_is_never_rounded() {
        let id = |chain| {
            let whole = answer(&wallet_on(chain, "a.eth"), Extra::default(), None, &[], &[]);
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
                super::answer(&answer, Extra::default(), None, &[], &[])["data"]["balance"]["symbol"].clone();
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
