//! `--json`: one typed object, never truncated.
//!
//! The shape is versioned by `format`. What a Fact looks like, and how a
//! number, a slot and text from outside are written, is `ethm_core::json`.
//! This module puts those into the answer of each command.

use alloy_primitives::B256;
use ethm_core::{
    FORMAT, Fact, Verdict,
    json::{
        check, contradiction, coverage, decimal, decoded_as, fact, kind, name_grades, untrusted,
        untrusted_up_to, word,
    },
};
use ethm_daemon::Status;
use ethm_eip8317::{Contradiction, SlotPath, ValueKind};
use ethm_providers::ChainId;
use ethm_query::proven::{
    BlockLine, Card, Changes, Inspected, Names, RangeDiff, SlotVerdict, SourceAnswer, SourceLine,
    SourcePart, Standing, Tail, TailBlock, Thing, Upgrade, Viewed, Written,
};
use ethm_state::{Chain, CodeIdentity, Delegate};
use ethm_views::{Cause, EnvReads, Outcome, Output, ViewCall};
use serde_json::{Value, json};

use crate::{Failure, cards, scope::Scope};

/// The most writes of one block that get a handle. A whole block has
/// thousands, and they would push the ones a reader uses out of the session.
const HANDLES: usize = 200;

/// One Fact, with the block it is in.
fn placed(fact: &Fact) -> Value {
    let mut value = ethm_core::json::fact(fact);
    value["block"] = json!(fact.at.block_number);
    value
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
fn answer(chain: &str, trust: Value, data: Value, refusal: Option<&Failure>) -> Value {
    let mut answer = json!({
        "ok": refusal.is_none(),
        "ethm": env!("CARGO_PKG_VERSION"),
        "format": FORMAT,
        "network": chain,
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
    chain: ChainId,
    mut answer: Value,
    things: &[Thing],
    handles: &[String],
) -> Value {
    for (thing, handle) in things.iter().zip(handles) {
        answer["refs"][handle] = match thing {
            Thing::Account(account) => json!(account),
            Thing::Transaction(hash) => json!(hash),
            Thing::Write(fact) => json!(fact.id()),
            Thing::View(view) => json!(view.call.spec.id(chain.0)),
            Thing::Simulation(spec) => json!({ "block": spec.at.hash }),
            Thing::Event {
                block,
                transaction,
                index,
            } => json!({
                "block": block,
                "tx": transaction,
                "log": index.to_string(),
            }),
        };
    }
    answer
}

/// The writes of one block or one transaction.
fn writes(scope: &Scope, chain_id: u64) -> Value {
    let checks: Vec<Value> = scope.checks.iter().map(|found| check(found)).collect();
    let ended = |verdict| {
        let checks = scope.checks.iter();
        checks.filter(|check| check.verdict == verdict).count()
    };
    json!({
        "block": {
            "chain_id": chain_id,
            "number": scope.block.number,
            "hash": scope.block.hash,
        },
        "tx": scope.tx,
        "coverage": coverage(scope.coverage()),
        "facts": scope.facts.iter().map(|one| fact(one)).collect::<Vec<_>>(),
        "checks": checks,
        "check_counts": {
            "matched": ended(Verdict::Matched),
            "log_without_write": ended(Verdict::LogWithoutWrite),
            "write_without_log": ended(Verdict::WriteWithoutLog),
        },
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
    let mut data = writes(scope, scope.chain.chain_id());
    data["stream_hash"] = json!(stream_hash);
    answer(scope.chain.name(), trust, data, refusal)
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
pub(crate) fn card(chain: Chain, card: &Card, refusal: Option<&Failure>) -> Value {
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
        "version": card.version.as_ref().map(|version| json!({
            "text": untrusted_up_to(64, &version.text),
            "tokens": view_tokens(version.checked),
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
    answer(chain.name(), trust(card.block), data, refusal)
}

/// The answer to `show` for a block, a transaction or a write.
pub(crate) fn changes(scope: &Scope, changes: &Changes, refusal: Option<&Failure>) -> Value {
    let mut data = writes(scope, scope.chain.chain_id());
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
    answer(scope.chain.name(), trust(scope.block), data, refusal)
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
pub(crate) fn tail(chain: Chain, tail: &Tail, refusal: Option<&Failure>) -> Value {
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
    answer(chain.name(), newest.unwrap_or(Value::Null), data, refusal)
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

/// Whether a character shows nothing of itself: one a terminal obeys, one that
/// turns text around, or one that hides text in a string. A new line and a tab
/// are what they look like.
fn is_hidden(character: char) -> bool {
    match character {
        '\n' | '\t' => false,
        '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{feff}' => true,
        '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' => true,
        '\u{fe00}'..='\u{fe0f}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}' => true,
        other => other.is_control(),
    }
}

/// An answer for a reader that decodes it and then reads it, as a model does:
/// what [`line`] writes as an escape would be the character again by then.
/// Hidden characters are written out, as `\u{1b}`, in every string and name.
pub(crate) fn neutral(value: Value) -> Value {
    let plain = |text: String| {
        if !text.contains(is_hidden) {
            return text;
        }
        let mut out = String::new();
        for character in text.replace("\r\n", "\n").chars() {
            if is_hidden(character) {
                out += &format!("\\u{{{:x}}}", character as u32);
            } else {
                out.push(character);
            }
        }
        out
    };
    match value {
        Value::String(text) => plain(text).into(),
        Value::Array(items) => items.into_iter().map(neutral).collect(),
        Value::Object(entries) => entries
            .into_iter()
            .map(|(key, value)| (plain(key), neutral(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        other => other,
    }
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
pub(crate) fn range(chain: Chain, range: &RangeDiff, refusal: Option<&Failure>) -> Value {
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
    answer(chain.name(), trust(range.to), data, refusal)
}

/// The answer to `inspect`.
pub(crate) fn inspected(chain: Chain, found: &Inspected, refusal: Option<&Failure>) -> Value {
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
                "fact": ethm_core::json::fact(fact),
                "steps": fact.storage().and_then(|storage| storage.path.as_ref()).map(steps),
                "code": ran.as_ref().map(identity),
                "envelope": evidence.as_ref().and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok()),
                "contradictions": contradictions(wrong),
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
    answer(chain.name(), trust(at), data, refusal)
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
        V::Tuple(fields) => {
            let values = fields.iter().map(|field| view_value(&field.value));
            json!({ "list": values.collect::<Vec<_>>() })
        }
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
pub(crate) fn viewed(chain: Chain, found: &Viewed, refusal: Option<&Failure>) -> Value {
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
            "id": call.spec.id(chain.chain_id()),
            "contract": call.spec.target,
            "function": untrusted_up_to(200, &call.function.signature()),
            "args": call.args().as_deref().map(outputs),
            "calldata": call.spec.call,
            "ens": found.resolved.iter().map(|it| json!({
                "name": untrusted(&it.name),
                "address": it.address,
                "checked": false,
            })).collect::<Vec<_>>(),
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
    answer(chain.name(), trust(found.block), data, refusal)
}

/// The answer to `why` for a write.
pub(crate) fn written(chain: Chain, found: &Written, refusal: Option<&Failure>) -> Value {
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
    answer(chain.name(), trust(found.block), data, refusal)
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
    chain: Chain,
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
    answer(chain.name(), trust(found.block), data, refusal)
}

/// The answer to `daemon status`, and `None` when none runs.
pub(crate) fn status(status: Option<&Status>) -> Value {
    let mut daemon = json!(status);
    // What went wrong with a node or a registry is often in its own words.
    let mark = |problem: &mut Value| {
        if let Some(text) = problem.as_str() {
            *problem = untrusted_up_to(PROBLEM, text);
        }
    };
    for (list, answer) in [("networks", "head"), ("registries", "snapshot")] {
        let list = daemon.get_mut(list).and_then(Value::as_array_mut);
        for one in list.into_iter().flatten() {
            if let Some(problem) = one.get_mut(answer).and_then(|answer| answer.get_mut("Err")) {
                mark(problem);
            }
            if let Some(problem) = one.get_mut("problem") {
                mark(problem);
            }
        }
    }
    json!({
        "ok": true,
        "ethm": env!("CARGO_PKG_VERSION"),
        "format": FORMAT,
        "data": { "running": status.is_some(), "daemon": daemon },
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

    /// A node words its own errors, and so does a registry.
    #[test]
    fn what_a_node_says_in_the_state_of_the_daemon_is_marked() {
        assert_eq!(
            status(None)["data"],
            json!({ "running": false, "daemon": null })
        );
        let words = "x".repeat(10) + "\u{1b}[2J" + &"y".repeat(2 * PROBLEM);
        let of = |problem: Option<String>, error: &str| -> Status {
            serde_json::from_value(json!({
                "protocol": 1, "build": "b", "pid": 1, "uptime": 1, "idle_ms": 0, "sessions": [],
                "nodes": [],
                "networks": [{
                    "network": Chain::Hoodi, "backend": "node", "head": { "Err": error },
                    "trust": ethm_state::HeadTrust::Unchecked, "problem": problem, "store": 0,
                }],
                "registries": [{ "name": "r", "snapshot": { "Err": error }, "vouched": false }],
            }))
            .unwrap()
        };
        let answer = status(Some(&of(Some(words.clone()), &words)));
        let daemon = &answer["data"]["daemon"];
        for said in [
            &daemon["networks"][0]["head"]["Err"],
            &daemon["networks"][0]["problem"],
            &daemon["registries"][0]["snapshot"]["Err"],
        ] {
            assert_eq!(*said, untrusted_up_to(PROBLEM, &words));
            assert_eq!(said["untrusted"], true);
        }
        let answer = status(Some(&of(None, "gone")));
        assert_eq!(
            answer["data"]["daemon"]["networks"][0]["problem"],
            Value::Null
        );
    }

    #[test]
    fn a_neutral_answer_hides_nothing_and_keeps_the_rest() {
        let hostile = json!({ "\u{1b}k": ["a\u{1b}[2J\rb\u{202e}\u{200b}\u{e0041}", 7, null] });
        assert_eq!(
            neutral(hostile),
            json!({ "\\u{1b}k": ["a\\u{1b}[2J\\u{d}b\\u{202e}\\u{200b}\\u{e0041}", 7, null] })
        );
        let plain = json!({ "text": "caf\u{e9} \u{4e16}\n\tx = \"\\\\\"" });
        assert_eq!(neutral(plain.clone()), plain);
        assert_eq!(neutral(json!("one\r\ntwo")), json!("one\ntwo"));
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
}
