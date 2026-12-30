//! `--json`: one typed object, never truncated.
//!
//! The shape is versioned by `format`. Every string that did not come from
//! this program is an object with `"untrusted": true`, cut at 64 characters.
//!
//! A decoded integer is a decimal string: the value of a `uint`, an `int` or
//! a length, and an array index. Addresses, hashes, slots and raw bytes are
//! lowercase `0x` hex.

use alloy_primitives::{B256, U256};
use ethm_core::{Class, Coverage, FORMAT, Fact, FactKind, KeyOrigin, PlaceGrade, ValueGrade};
use ethm_daemon::{
    BlockLine, Card, Changes, Inspected, Names, RangeDiff, SlotVerdict, SourceAnswer, SourceLine,
    SourcePart, Standing, Status, Tail, TailBlock, Thing, Upgrade, Viewed, Written,
};
use ethm_eip8317::{
    Contradiction, HashOrder, KeyEnc, NameGrades, NamedValue, Root, SlotPath, Step, ValueKind,
};
use ethm_state::{CodeIdentity, Delegate, Network};
use ethm_views::{Cause, EnvReads, Outcome, Output, ViewCall};
use serde_json::{Value, json};

use crate::{Failure, cards, scope::Scope, words};

/// The most writes of one block that get a handle. A whole block has
/// thousands, and they would push the ones a reader uses out of the session.
const HANDLES: usize = 200;

fn untrusted(text: &str) -> Value {
    untrusted_up_to(64, text)
}

fn untrusted_up_to(most: usize, text: &str) -> Value {
    let cut: String = text.chars().take(most).collect();
    json!({ "text": cut, "untrusted": true })
}

fn word(value: U256) -> Value {
    json!(format!("{value:#x}"))
}

fn decimal(value: U256) -> Value {
    json!(value.to_string())
}

fn decoded(value: &NamedValue, bytes: &[u8]) -> Value {
    decoded_as(value.kind, value.bits, value.valid, bytes)
}

/// The bytes of one named value. An integer is its decimal digits, with a
/// sign for a negative `int`. Everything else is the bytes as hex, and so
/// are bytes that are not a value of the type.
fn decoded_as(kind: ValueKind, bits: u16, valid: bool, bytes: &[u8]) -> Value {
    match kind {
        ValueKind::Uint | ValueKind::Length if valid => decimal(U256::from_be_slice(bytes)),
        ValueKind::Int if valid => json!(words::signed(bytes, bits).to_string()),
        _ => json!(alloy_primitives::hex::encode_prefixed(bytes)),
    }
}

fn path(path: &SlotPath) -> Value {
    let root = match path.root() {
        Root::Slot(slot) => json!({ "slot": word(*slot) }),
        Root::Erc1967(role) => json!({ "erc1967": role.name() }),
        Root::Erc7201(id) => json!({ "erc7201": untrusted(id) }),
        Root::Keccak(id) => json!({ "keccak": untrusted(id) }),
    };
    let steps: Vec<Value> = path
        .steps()
        .iter()
        .map(|step| match step {
            Step::Key { key, enc, order } => json!({
                "key": key,
                "enc": match enc {
                    KeyEnc::Word => "word",
                    KeyEnc::Raw => "raw",
                    KeyEnc::Hashed => "hashed",
                },
                "order": match order {
                    HashOrder::KeySlot => "key_slot",
                    HashOrder::SlotKey => "slot_key",
                },
            }),
            Step::Deref => json!("deref"),
            Step::Add(offset) => json!({ "add": word(*offset) }),
        })
        .collect();
    json!({ "root": root, "steps": steps, "slot": word(path.eval()) })
}

fn kind(kind: ValueKind) -> &'static str {
    match kind {
        ValueKind::Uint => "uint",
        ValueKind::Int => "int",
        ValueKind::Address => "address",
        ValueKind::Bool => "bool",
        ValueKind::Bytes => "bytes",
        ValueKind::String => "string",
        ValueKind::Length => "length",
    }
}

fn name_grades(grades: NameGrades) -> Vec<&'static str> {
    grades.iter().map(words::name_grade).collect()
}

fn fact(fact: &Fact) -> Value {
    let subject = match fact.kind {
        FactKind::Storage(_) => "storage",
        FactKind::Balance => "balance",
        FactKind::Nonce => "nonce",
        FactKind::Code => "code",
    };
    // What only a storage write has is null for the rest.
    let storage = fact.storage();
    let naming = storage.and_then(|storage| storage.naming.as_ref()).map(|naming| {
        let values: Vec<Value> = naming
            .values
            .iter()
            .enumerate()
            .map(|(position, value)| {
                let text = (value.kind == ValueKind::String)
                    .then(|| untrusted(&String::from_utf8_lossy(&value.new)));
                json!({
                    "label": value.label.iter().map(|label| untrusted(label)).collect::<Vec<_>>(),
                    "indices": naming.indices_of(position).into_iter().map(decimal).collect::<Vec<_>>(),
                    "kind": kind(value.kind),
                    "lo": value.lo,
                    "bits": value.bits,
                    "new": decoded(value, &value.new),
                    "old": value.old.as_ref().map(|old| decoded(value, old)),
                    "changed": value.changed,
                    "valid": value.valid,
                    "enum_name": value.enum_name.as_deref().map(untrusted),
                    "text": text,
                })
            })
            .collect();
        json!({
            "layout": naming.layout.0,
            "entry": naming.entry().map(untrusted),
            "keys": naming.keys.iter().map(|key| kind(*key)).collect::<Vec<_>>(),
            "indices": naming.indices.iter().copied().map(decimal).collect::<Vec<_>>(),
            "values": values,
        })
    });
    json!({
        "fact_id": fact.id(),
        "idx": fact.at.idx,
        "account": fact.account,
        "subject": subject,
        "slot": storage.map(|storage| word(storage.slot)),
        "new": word(fact.new),
        "old": fact.old.map(word),
        "path": storage.and_then(|storage| storage.path.as_ref()).map(path),
        "naming": naming,
        "unexplained": storage.map(|storage| word(storage.unexplained)),
        "grades": {
            "value": match fact.value {
                ValueGrade::Chain => "chain",
                ValueGrade::Unverified => "unverified",
            },
            "place": storage.map(|storage| match storage.place() {
                PlaceGrade::Hash => "hash",
                PlaceGrade::None => "none",
            }),
            "name": storage.map(|storage| name_grades(storage.name_grades())),
            "key_origin": storage.map(|storage| match storage.key_origin {
                KeyOrigin::None => "none",
                KeyOrigin::Committed => "committed",
                KeyOrigin::Supplied => "supplied",
            }),
        },
        "tokens": fact.tokens().into_iter().map(|token| token.token()).collect::<Vec<_>>(),
        "class": fact.class().map(Class::word),
    })
}

/// One Fact, with the block it is in.
fn placed(fact: &Fact) -> Value {
    let mut value = self::fact(fact);
    value["block"] = json!(fact.at.block_number);
    value
}

fn coverage(coverage: Coverage) -> Value {
    json!({
        "writes": coverage.writes,
        "named": coverage.named,
        "located": coverage.located,
        "dark": coverage.dark,
    })
}

fn contradiction(layout: B256, found: &Contradiction) -> Value {
    json!({
        "layout": layout,
        "kind": found.kind.name(),
        "entry": untrusted(&found.entry),
        "block": found.block,
        // What a contract holds at the end of a block is no write.
        "idx": (found.idx != u32::MAX).then_some(found.idx),
        "account": found.account,
        "slot": word(found.slot),
        "mask": word(found.mask),
    })
}

fn contradictions(all: &[(B256, Contradiction)]) -> Vec<Value> {
    all.iter()
        .map(|(layout, found)| contradiction(*layout, found))
        .collect()
}

/// The one object every answer is.
///
/// With a `refusal` the answer is whole and the reader's own policy turned
/// it down: `ok` is false, and the object carries the error beside the data
/// it is about.
fn answer(network: &str, trust: Value, data: Value, refusal: Option<&Failure>) -> Value {
    let mut answer = json!({
        "ok": refusal.is_none(),
        "ethm": env!("CARGO_PKG_VERSION"),
        "format": FORMAT,
        "network": network,
        "trust": trust,
        "data": data,
        "refs": {},
        "truncated": false,
    });
    if let Some(refusal) = refusal {
        answer["error"] = error_body(refusal);
    }
    answer
}

/// The most characters of what is wrong with a head: a sentence and an
/// address, as in the text.
const PROBLEM: usize = 160;

/// Says in an answer why its head is not the newest trusted one.
pub(crate) fn with_problem(mut answer: Value, problem: Option<&str>) -> Value {
    if let Some(problem) = problem {
        // The trust of an answer about no block is null.
        answer["trust"]["problem"] = untrusted_up_to(PROBLEM, problem);
    }
    answer
}

/// The line of a followed `tail` when that reason comes, changes or goes.
pub(crate) fn problem(problem: Option<&str>) -> Value {
    event(
        "problem",
        json!({ "problem": problem.map(|problem| untrusted_up_to(PROBLEM, problem)) }),
    )
}

/// The writes that get a handle, as things to name: the first of a block.
pub(crate) fn named<'a>(
    facts: impl IntoIterator<Item = &'a Fact>,
) -> impl Iterator<Item = &'a Fact> {
    let writes = facts.into_iter().filter(|fact| fact.storage().is_some());
    writes.take(HANDLES)
}

/// Puts the handles of an answer in it: each with what it names.
pub(crate) fn with_refs(
    network: Network,
    mut answer: Value,
    things: &[Thing],
    handles: &[String],
) -> Value {
    for (thing, handle) in things.iter().zip(handles) {
        answer["refs"][handle] = match thing {
            Thing::Account(account) => json!(account),
            Thing::Transaction(hash) => json!(hash),
            Thing::Write(fact) => json!(fact.id()),
            Thing::View(view) => json!(view.spec.id(network.chain_id())),
        };
    }
    answer
}

/// The writes of one block or one transaction.
fn writes(scope: &Scope, chain_id: u64) -> Value {
    let checks: Vec<Value> = scope
        .checks
        .iter()
        .map(|check| {
            json!({
                "idx": check.idx,
                "account": check.account,
                "event": check.event.name(),
                "log": check.log,
                "verdict": check.verdict.word(),
                "slots": check.slots.iter().map(|slot| word(*slot)).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "block": {
            "chain_id": chain_id,
            "number": scope.block.number,
            "hash": scope.block.hash,
        },
        "tx": scope.tx,
        "coverage": coverage(scope.coverage()),
        "facts": scope.facts.iter().map(|fact| self::fact(fact)).collect::<Vec<_>>(),
        "checks": checks,
        "contradictions": scope
            .contradictions
            .iter()
            .map(|(layout, found)| contradiction(layout.0, found))
            .collect::<Vec<_>>(),
    })
}

/// The answer of `ethm diff` on a recorded block.
pub(crate) fn recorded(scope: &Scope, stream_hash: B256, refusal: Option<&Failure>) -> Value {
    let trust = json!({
        "header": "hashes to the block hash in the fixture",
        "transactions": "match the header's transactionsRoot",
        "receipts": "match the header's receiptsRoot",
        "change_list": if scope.block.standing == Standing::Checked {
            "committed"
        } else {
            "unverified"
        },
    });
    let mut data = writes(scope, scope.network.chain_id());
    data["stream_hash"] = json!(stream_hash);
    answer(scope.network.name(), trust, data, refusal)
}

fn trust(block: BlockLine) -> Value {
    json!({
        "header": if block.standing == Standing::UntrustedHeader { "unverified" } else { "trusted" },
        "change_list": if block.standing == Standing::Checked { "committed" } else { "unverified" },
        "finalized": block.finalized,
    })
}

fn block(block: BlockLine) -> Value {
    json!({ "number": block.number, "hash": block.hash })
}

fn names(names: &Names) -> Value {
    names
        .iter()
        .map(|(account, name)| (format!("{account:#x}"), untrusted(name)))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn identity(identity: &CodeIdentity) -> Value {
    let mut value = json!({
        "account": identity.account,
        "code_hash": identity.code_hash,
        "has_code": identity.has_code(),
        "proxy": null,
        "runs": identity.running().map(|(address, code_hash)| json!({
            "address": address,
            "code_hash": code_hash,
        })),
    });
    match identity.delegate {
        Delegate::None => {}
        Delegate::To(target) => {
            value["proxy"] = json!({ "pattern": target.pattern, "beacon": null });
        }
        Delegate::Unresolved { pattern, ask } => {
            value["proxy"] = json!({ "pattern": pattern, "beacon": ask });
        }
    }
    value
}

fn upgrades(all: &[Upgrade]) -> Vec<Value> {
    all.iter()
        .map(|found| {
            json!({
                "block": found.block,
                "idx": found.idx,
                "transaction": found.transaction,
                "before": identity(&found.before),
                "after": identity(&found.after),
            })
        })
        .collect()
}

fn source_line(source: &SourceLine) -> Value {
    json!({
        "name": untrusted(&source.name),
        "compiler": untrusted(&source.compiler),
        "match": source.matched,
    })
}

/// The answer to `show` for an account.
pub(crate) fn card(network: Network, card: &Card, refusal: Option<&Failure>) -> Value {
    // Each value is proven against the state root in the header.
    let proven = card.block.standing != Standing::UntrustedHeader;
    let values: Vec<Value> = card
        .values
        .iter()
        .map(|value| {
            json!({
                "slot": word(value.slot),
                "label": value.label.iter().map(|label| untrusted(label)).collect::<Vec<_>>(),
                "kind": kind(value.kind),
                "lo": value.lo,
                "bits": value.bits,
                "value": decoded_as(value.kind, value.bits, value.valid, &value.value),
                "old": value.old.as_ref().map(|old| decoded_as(value.kind, value.bits, value.valid, old)),
                "valid": value.valid,
                "enum_name": value.enum_name.as_deref().map(untrusted),
                "text": (value.kind == ValueKind::String)
                    .then(|| untrusted(&String::from_utf8_lossy(&value.value))),
                "grades": {
                    "value": if proven { "chain" } else { "unverified" },
                    "name": name_grades(value.grades),
                },
            })
        })
        .collect();
    let checks: Vec<Value> = card
        .slot_checks
        .iter()
        .map(|check| {
            let (verdict, found, actual) = match &check.verdict {
                SlotVerdict::Match => ("match", Vec::new(), None),
                SlotVerdict::Contradicted => ("contradicted", Vec::new(), None),
                SlotVerdict::NoLayout => ("no_layout", Vec::new(), None),
                SlotVerdict::Mismatch { found, actual } => (
                    "mismatch",
                    found.iter().map(|name| untrusted(name)).collect(),
                    *actual,
                ),
            };
            json!({
                "slot": word(check.slot),
                "expected": untrusted(&check.expected),
                "verdict": verdict,
                "found": found,
                "actual_slot": actual.map(word),
            })
        })
        .collect();
    let data = json!({
        "block": block(card.block),
        "account": card.account,
        "ens": card.name.as_deref().map(|name| json!({ "name": untrusted(name), "checked": false })),
        "balance": decimal(card.balance),
        "code": identity(&card.identity),
        "source": card.source.as_ref().map(source_line),
        "proxy_source": card.proxy_source.as_ref().map(source_line),
        "source_problem": card.source_problem.as_deref().map(untrusted),
        "layout": card.layout,
        "token": card.token.as_ref().map(|token| json!({
            "decimals": token.decimals,
            "symbol": token.symbol.as_deref().map(untrusted),
            "supply_slot": token.supply.map(|place| word(place.slot)),
            "tokens": view_tokens(token.checked),
        })),
        "values": values,
        "unchanged": card.unchanged,
        "upgrades": upgrades(&card.upgrades),
        "ran_before": card.ran_before.map(|(block, code_hash)| json!({ "block": block, "code_hash": code_hash })),
        "recent": card.recent,
        "contradictions": contradictions(&card.contradictions),
        "slot_checks": checks,
        "since": card.since,
    });
    answer(network.name(), trust(card.block), data, refusal)
}

/// The answer to `show` for a block, a transaction or a write.
pub(crate) fn changes(scope: &Scope, changes: &Changes, refusal: Option<&Failure>) -> Value {
    let mut data = writes(scope, scope.network.chain_id());
    data["transactions"] = json!(changes.transactions);
    data["names"] = names(&changes.names);
    data["unread"] = json!(changes.unread);
    data["source_problem"] = json!(changes.source_problem.as_deref().map(untrusted));
    data["since"] = json!(changes.since);
    data["unchanged"] = json!(changes.unchanged);
    if changes.unchanged {
        // The counts say what there is, and the reader has it.
        data["facts"] = json!([]);
        data["checks"] = json!([]);
    }
    answer(scope.network.name(), trust(scope.block), data, refusal)
}

fn tail_block(found: &TailBlock) -> Value {
    json!({
        "number": found.block.number,
        "hash": found.block.hash,
        "trust": trust(found.block),
        "transactions": found.transactions,
        "coverage": coverage(found.coverage),
        "facts": found.facts.iter().map(fact).collect::<Vec<_>>(),
        "contradictions": contradictions(&found.contradictions),
        "failed_checks": found.failed_checks,
        "upgrades": upgrades(&found.upgrades),
    })
}

/// The answer to `tail`.
pub(crate) fn tail(network: Network, tail: &Tail, refusal: Option<&Failure>) -> Value {
    let newest = tail.blocks.last().map(|block| trust(block.block));
    let data = json!({
        "head": tail.head,
        "contracts": tail.contracts,
        "names": names(&tail.names),
        "blocks": tail.blocks.iter().map(tail_block).collect::<Vec<_>>(),
        "skipped": tail.skipped,
        "reorg": tail.reorg,
        "source_problem": tail.source_problem.as_deref().map(untrusted),
    });
    answer(network.name(), newest.unwrap_or(Value::Null), data, refusal)
}

/// An object as printed: one line of ASCII. JSON lets the characters that a
/// terminal obeys, or that turn text around, stand in a string as they are.
/// Written as escapes they mean the same to a parser and nothing to a
/// terminal.
pub(crate) fn line(value: &Value) -> String {
    let mut out = String::new();
    for character in value.to_string().chars() {
        match character {
            ' '..='~' => out.push(character),
            other => {
                for unit in other.encode_utf16(&mut [0; 2]) {
                    out += &format!("\\u{unit:04x}");
                }
            }
        }
    }
    out.push('\n');
    out
}

/// One line of `tail --follow --json`: an object with its `type`.
pub(crate) fn event(kind: &str, data: Value) -> Value {
    let mut event = data;
    event["type"] = json!(kind);
    event
}

/// The lines for what a followed `tail` found: a reorg first, then for each
/// block its line, its code changes and its writes. `handles` are those of
/// the writes in [`named`], block after block.
pub(crate) fn events(tail: &Tail, handles: Vec<String>) -> Vec<Value> {
    let mut handles = handles.into_iter();
    let mut events = Vec::new();
    if let Some(reorg) = tail.reorg {
        events.push(event("reorg", json!(reorg)));
    }
    if let Some((first, last)) = tail.skipped {
        events.push(event("skipped", json!({ "first": first, "last": last })));
    }
    for found in &tail.blocks {
        let mut line = tail_block(found);
        for list in ["facts", "upgrades", "contradictions"] {
            line[list] = Value::Null;
        }
        events.push(event("block", line));
        for upgrade in upgrades(&found.upgrades) {
            events.push(event("upgrade", upgrade));
        }
        let mut left = named(&found.facts).count();
        for fact in &found.facts {
            let mut write = placed(fact);
            let has_one = left > 0 && fact.storage().is_some();
            left -= usize::from(has_one);
            write["ref"] = json!(has_one.then(|| handles.next()).flatten());
            events.push(event("write", write));
        }
    }
    events
}

/// The answer to `diff` for a contract.
pub(crate) fn range(network: Network, range: &RangeDiff, refusal: Option<&Failure>) -> Value {
    let facts: Vec<Value> = range
        .facts
        .iter()
        .zip(&range.by)
        .map(|(fact, by)| {
            let mut value = placed(fact);
            value["transaction"] = json!(by);
            value
        })
        .collect();
    let data = json!({
        "account": range.account,
        "after": block(range.after),
        "to": block(range.to),
        "names": names(&range.names),
        "writes": range.writes,
        "restored": range.restored,
        "facts": facts,
        "upgrades": upgrades(&range.upgrades),
        "contradictions": contradictions(&range.contradictions),
        "source_problem": range.source_problem.as_deref().map(untrusted),
        "since": range.since,
    });
    answer(network.name(), trust(range.to), data, refusal)
}

/// The answer to `inspect`.
pub(crate) fn inspected(network: Network, found: &Inspected, refusal: Option<&Failure>) -> Value {
    let (at, data) = match found {
        Inspected::Write {
            block: at,
            transaction,
            fact,
            identity: ran,
            evidence,
            contradictions: wrong,
        } => (
            *at,
            json!({
                "block": block(*at),
                "transaction": transaction,
                "fact": self::fact(fact),
                "steps": fact.storage().and_then(|storage| storage.path.as_ref()).map(steps),
                "code": ran.as_ref().map(identity),
                "envelope": evidence.as_ref().and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok()),
                "contradictions": contradictions(wrong),
            }),
        ),
        Inspected::Account {
            block: at,
            identity: runs,
            source,
            layout,
        } => (
            *at,
            json!({
                "block": block(*at),
                "code": identity(runs),
                "source": source.as_ref().map(source_line),
                "layout": layout,
            }),
        ),
        Inspected::Transaction {
            block: at,
            hash,
            index,
            to,
            input,
            logs,
            coverage: writes,
            contradictions: wrong,
            unread,
            source_problem,
        } => (
            *at,
            json!({
                "block": block(*at),
                "transaction": hash,
                "index": index,
                "to": to,
                "input": input,
                "logs": logs,
                "coverage": coverage(*writes),
                "contradictions": contradictions(wrong),
                "unread": unread,
                "source_problem": source_problem.as_deref().map(untrusted),
            }),
        ),
    };
    answer(network.name(), trust(at), data, refusal)
}

/// What a value that was run and not read is worth: its own grade, and that
/// everything it read was checked.
fn view_tokens(checked: bool) -> Vec<&'static str> {
    if checked {
        vec!["view", "chain"]
    } else {
        vec!["view"]
    }
}

/// A decoded value: its type in one word, and the value whole. Integers are
/// decimal strings.
fn view_value(value: &ethm_views::Value) -> Value {
    use ethm_views::Value as V;
    match value {
        V::Uint(value) => json!({ "uint": value.to_string() }),
        V::Int(value) => json!({ "int": value.to_string() }),
        V::Address(value) => json!({ "address": value }),
        V::Bool(value) => json!({ "bool": value }),
        V::Bytes(value) => json!({ "bytes": value }),
        V::String(value) => json!({ "string": untrusted(value) }),
        V::List(values) => json!({ "list": values.iter().map(view_value).collect::<Vec<_>>() }),
    }
}

fn outputs(all: &[Output]) -> Vec<Value> {
    all.iter()
        .map(
            |output| json!({ "name": untrusted(&output.name), "value": view_value(&output.value) }),
        )
        .collect()
}

fn outcome(call: &ViewCall, outcome: &Outcome) -> Value {
    let (ended, data) = match outcome {
        Outcome::Returned(data) => ("returned", json!(data)),
        Outcome::Reverted(data) => ("reverted", json!(data)),
        Outcome::Halted(why) => ("halted", json!(why)),
    };
    json!({
        "ended": ended,
        "data": data,
        "values": call.outputs(outcome).as_deref().map(outputs),
        "reason": outcome.reason().as_deref().map(untrusted),
    })
}

fn env(reads: EnvReads) -> Vec<&'static str> {
    reads.names().collect()
}

/// The answer to `why` for a View.
pub(crate) fn viewed(network: Network, found: &Viewed, refusal: Option<&Failure>) -> Value {
    let call = &found.call;
    let mut slots = serde_json::Map::new();
    for (account, slot) in &found.reads.slots {
        let of = slots.entry(format!("{account:#x}")).or_insert(json!([]));
        if let Some(of) = of.as_array_mut() {
            of.push(word(*slot));
        }
    }
    let moves: Vec<Value> = found
        .moves
        .iter()
        .map(|moved| {
            let steps = moved.delta.steps.as_ref().map(|steps| {
                let step = |step: &ethm_views::CauseStep| {
                    let mut value = match &step.cause {
                        Cause::Env(reads) if reads.is_empty() => json!({ "cause": "fork" }),
                        Cause::Env(reads) => json!({ "cause": "clock", "reads": env(*reads) }),
                        Cause::Writes { idx, facts } => json!({
                            "cause": "writes",
                            "idx": idx,
                            "transaction": moved.transactions.get(idx),
                            "fact_ids": facts,
                        }),
                    };
                    value["before"] = outcome(call, &step.before);
                    value["after"] = outcome(call, &step.after);
                    value
                };
                steps.iter().map(step).collect::<Vec<_>>()
            });
            json!({
                "after_block": moved.after,
                "block": moved.block,
                "change_list": if moved.committed { "committed" } else { "unverified" },
                "old": outcome(call, &moved.delta.old),
                "new": outcome(call, &moved.delta.new),
                "steps": steps,
                "facts": moved.facts.iter().map(placed).collect::<Vec<_>>(),
            })
        })
        .collect();
    let data = json!({
        "block": block(found.block),
        "view": {
            "id": call.spec.id(network.chain_id()),
            "contract": call.spec.target,
            "function": untrusted_up_to(200, &call.function.signature()),
            "args": call.args().as_deref().map(outputs),
            "calldata": call.spec.call,
        },
        "answer": outcome(call, &found.outcome),
        "tokens": view_tokens(found.checked),
        "reads": {
            "slots": slots,
            "balances": found.reads.balances,
            "codes": found.reads.codes,
            "absent": found.reads.absent,
            "block": env(found.reads.env),
        },
        "after_block": found.after,
        "since_last_look": found.resumed,
        "reorg": found.reorg,
        "moves": moves,
        "untouched_blocks": found.untouched,
        "gap": found.gap.as_deref().map(|gap| untrusted_up_to(200, gap)),
        "names": names(&found.names),
        "contradictions": contradictions(&found.contradictions),
        "source_problem": found.source_problem.as_deref().map(untrusted),
    });
    answer(network.name(), trust(found.block), data, refusal)
}

/// The answer to `why` for a write.
pub(crate) fn written(network: Network, found: &Written, refusal: Option<&Failure>) -> Value {
    let data = json!({
        "block": block(found.block),
        "fact": placed(&found.fact),
        "transaction": found.by.as_ref().map(|by| json!({
            "hash": by.hash,
            "index": by.index,
            "from": by.from,
            "to": by.to,
            "input": by.input,
            "call": by.call.as_ref().map(|call| json!({
                "function": untrusted(&call.function),
                "args": outputs(&call.args),
            })),
            "logs": by.logs,
        })),
        "logs": found.logs.iter().map(|check| json!({
            "event": check.event,
            "log": check.log,
            "verdict": check.verdict,
        })).collect::<Vec<_>>(),
        "names": names(&found.names),
        "contradictions": contradictions(&found.contradictions),
        "source_problem": found.source_problem.as_deref().map(untrusted),
    });
    answer(network.name(), trust(found.block), data, refusal)
}

/// The slot after the root of a path and after each of its steps.
fn steps(path: &SlotPath) -> Vec<Value> {
    let mut at = path.root().eval();
    std::iter::once(word(at))
        .chain(path.steps().iter().map(|step| {
            at = step.apply(at);
            word(at)
        }))
        .collect()
}

/// The answer to `source`. Files are the author's own text, whole, and
/// marked as from outside. With `lines` a file is only that part of itself,
/// and says so.
pub(crate) fn source(
    network: Network,
    found: &SourceAnswer,
    lines: Option<(usize, usize)>,
    refusal: Option<&Failure>,
) -> Value {
    let part = match &found.part {
        SourcePart::Files(files) => json!({ "files": files
            .iter()
            .map(|(path, size)| json!({ "path": path, "bytes": size }))
            .collect::<Vec<_>>() }),
        SourcePart::File { path, text } => {
            let all = text.lines().count();
            let (from, to) = cards::part_of(lines, all);
            let part: String = text
                .split_inclusive('\n')
                .skip(from - 1)
                .take((to + 1).saturating_sub(from))
                .collect();
            json!({ "path": path, "text": part, "lines": [from, to], "of": all })
        }
        SourcePart::Abi(abi) => json!({ "abi": abi }),
        SourcePart::Layout(layout) => json!({ "layout": layout }),
    };
    let data = json!({
        "block": block(found.block),
        "code": identity(&found.identity),
        "source": source_line(&found.source),
        "untrusted": part,
        "unchanged_since": found.unchanged_since,
        "since": found.since,
    });
    answer(network.name(), trust(found.block), data, refusal)
}

/// The answer to `daemon status`, and `None` when none runs.
pub(crate) fn status(status: Option<&Status>) -> Value {
    json!({
        "ok": true,
        "ethm": env!("CARGO_PKG_VERSION"),
        "format": FORMAT,
        "data": { "running": status.is_some(), "daemon": status },
    })
}

/// The answer to a command that only did something.
pub(crate) fn done(data: Value) -> Value {
    json!({ "ok": true, "ethm": env!("CARGO_PKG_VERSION"), "format": FORMAT, "data": data })
}

fn error_body(failure: &Failure) -> Value {
    json!({
        "code": failure.code,
        "message": failure.message,
        "hint": failure.hint,
    })
}

/// A failure, in place of the answer.
pub(crate) fn error(failure: &Failure) -> Value {
    json!({ "ok": false, "error": error_body(failure) })
}

#[cfg(test)]
mod tests {
    use alloy_primitives::Bytes;

    use super::*;

    #[test]
    fn a_line_is_ascii_and_reads_back_the_same() {
        let value =
            json!({ "text": "\u{9b}2J\u{202e}\u{1b}]8;;\n\u{7f} caf\u{e9} \u{1f980} \\ \"" });
        let line = line(&value);
        assert!(
            line.trim_end()
                .bytes()
                .all(|byte| (b' '..=b'~').contains(&byte)),
            "{line}"
        );
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), value);
    }

    /// A reader that sees no trust also sees what took it.
    #[test]
    fn the_problem_with_a_head_is_in_the_answer() {
        let bare = json!({ "trust": { "header": "unverified" } });
        assert_eq!(with_problem(bare.clone(), None), bare);
        let said = with_problem(bare, Some("no\nanswer"));
        assert_eq!(said["trust"]["header"], "unverified");
        assert_eq!(said["trust"]["problem"], untrusted("no\nanswer"));
        // An answer about no block has no trust to put it beside.
        let said = with_problem(json!({ "trust": null }), Some("no answer"));
        assert_eq!(said["trust"]["problem"], untrusted("no answer"));
    }

    fn value(kind: ValueKind, bits: u16, new: &[u8], valid: bool) -> NamedValue {
        NamedValue {
            label: vec!["x".into()],
            kind,
            lo: 0,
            bits,
            new: Bytes::copy_from_slice(new),
            old: None,
            changed: None,
            valid,
            enum_name: None,
        }
    }

    /// A decoded integer is its decimal digits, and everything else is hex.
    #[test]
    fn decoded_integers_are_decimal_strings_and_the_rest_is_hex() {
        let read = |kind, bits, bytes: &[u8], valid| {
            let value = value(kind, bits, bytes, valid);
            decoded(&value, &value.new)
        };
        assert_eq!(read(ValueKind::Uint, 16, &[0x01, 0x00], true), "256");
        assert_eq!(read(ValueKind::Length, 256, &[0x2a], true), "42");
        assert_eq!(read(ValueKind::Int, 24, &[0xff, 0xff, 0xfb], true), "-5");
        assert_eq!(read(ValueKind::Int, 24, &[0x00, 0x00, 0x05], true), "5");
        // More digits than a JSON number holds.
        assert_eq!(
            read(ValueKind::Uint, 256, &[0xff; 32], true),
            U256::MAX.to_string()
        );
        assert_eq!(read(ValueKind::Bool, 8, &[1], true), "0x01");
        assert_eq!(
            read(ValueKind::Bytes, 32, &[0xAB, 0xCD, 0, 1], true),
            "0xabcd0001"
        );
        assert_eq!(
            read(ValueKind::Address, 160, &[0xAA; 20], true),
            format!("0x{}", "aa".repeat(20))
        );
        // Bytes that are not a value of the type are never read as one.
        assert_eq!(read(ValueKind::Uint, 16, &[0x01, 0x00], false), "0x0100");
        assert_eq!(read(ValueKind::Int, 8, &[0xff], false), "0xff");
    }
}
