//! The text of `why`: a View with the steps that moved it, and a write with
//! the transaction behind it.

use ethm_core::{Fact, FactKind};
use ethm_eip8317::ValueKind;
use ethm_query::proven::{Moved, Thing, Viewed, Written};
use ethm_state::Chain;
use ethm_views::{Cause, CauseStep, Outcome, Output, Value, ViewCall};

use crate::{
    line::{Line, Page, Style},
    scope::Span,
    text::{self, at_idx, plural, standing},
    words::{self, Room, grades, grouped, label, moved, quoted, raw, typed, word_in},
};

/// The most values of a list, and the most changed values of a step, that go
/// on one line.
pub(crate) const IN_LINE: usize = 3;

fn block_number(number: u64) -> String {
    grouped(&number.to_string())
}

/// One value a function returned or was given.
pub(crate) fn value(value: &Value, room: Room) -> String {
    match value {
        Value::Uint(number) => typed(&number.to_be_bytes::<32>(), ValueKind::Uint, 256, room),
        Value::Int(number) => typed(
            &number.into_raw().to_be_bytes::<32>(),
            ValueKind::Int,
            256,
            room,
        ),
        Value::Address(account) => words::address_in(*account, room),
        Value::Bool(yes) => yes.to_string(),
        Value::Bytes(bytes) if bytes.is_empty() => "0x".into(),
        Value::Bytes(bytes) => words::raw_in(bytes, room),
        Value::String(text) => quoted(text),
        Value::List(all) => {
            let most = match room {
                Room::Ends => IN_LINE,
                Room::Whole => usize::MAX,
            };
            let mut shown: Vec<String> = all
                .iter()
                .take(most)
                .map(|it| self::value(it, room))
                .collect();
            if all.len() > most {
                shown.push(format!("… {} in all", all.len()));
            }
            format!("[{}]", shown.join(", "))
        }
        Value::Tuple(fields) => {
            let fields: Vec<Value> = fields.iter().map(|it| it.value.clone()).collect();
            self::value(&Value::List(fields), room)
        }
    }
}

/// Values with the names their function gives them.
fn listed(all: &[Output], room: Room) -> String {
    let one = |output: &Output| match output.name.as_str() {
        "" => value(&output.value, room),
        name => format!("{} {}", label(name), value(&output.value, room)),
    };
    all.iter().map(one).collect::<Vec<_>>().join(", ")
}

/// How a run ended, when that is not with values of the function's types.
fn ended(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Returned(bytes) if bytes.is_empty() => "returns nothing".into(),
        Outcome::Returned(bytes) => format!("returns {}", raw(bytes)),
        Outcome::Reverted(bytes) => match outcome.reason() {
            Some(reason) => format!("reverts with {}", quoted(&reason)),
            None if bytes.is_empty() => "reverts with no reason".into(),
            None => format!("reverts with {}", raw(bytes)),
        },
        Outcome::Halted(why) => format!("fails: {}", quoted(why)),
    }
}

/// A View from one outcome to another: only the values that differ. The two
/// can be the same, when it moved and came back.
fn change(call: &ViewCall, old: &Outcome, new: &Outcome, room: Room) -> String {
    if old == new {
        return "back to what it was".into();
    }
    let (Some(before), Some(after)) = (call.outputs(old), call.outputs(new)) else {
        let whole = |outcome: &Outcome| match call.outputs(outcome) {
            Some(values) => listed(&values, room),
            None => ended(outcome),
        };
        return format!("{} → {}", whole(old), whole(new));
    };
    let several = before.len() > 1;
    let mut differ: Vec<String> = before
        .iter()
        .zip(&after)
        .enumerate()
        .filter(|(_, (old, new))| old.value != new.value)
        .map(|(at, (old, new))| {
            let name = match (several, old.name.as_str()) {
                (false, _) => String::new(),
                (true, "") => format!("value {} ", at + 1),
                (true, name) => format!("{} ", label(name)),
            };
            format!(
                "{name}{} → {}",
                value(&old.value, room),
                value(&new.value, room)
            )
        })
        .collect();
    let most = match room {
        Room::Ends => IN_LINE,
        Room::Whole => differ.len(),
    };
    let more = differ.len().saturating_sub(most);
    differ.truncate(most);
    if more > 0 {
        differ.push(format!("and {more} more"));
    }
    differ.join(", ")
}

/// A Fact as the cause of a step.
fn cause(chain: Chain, viewed: &Viewed, fact: &Fact, room: Room) -> Vec<Line> {
    let mut start = Line::from("   ")
        .handle(Thing::Write(Box::new(fact.clone())))
        .text(" ");
    if fact.account != viewed.call.spec.target {
        start = start.account(chain, fact.account, true).text(" ");
        if let Some(name) = viewed.names.get(&fact.account) {
            start = start.text(format!("{} ", label(name)));
        }
    }
    changed(fact, room)
        .into_iter()
        .map(|body| {
            start
                .clone()
                .text(format!("{body}  "))
                .styled(Style::Faint, grades(fact))
        })
        .collect()
}

/// What a Fact changed, whatever it is of.
fn changed(fact: &Fact, room: Room) -> Vec<String> {
    let whole = |what: &str| {
        format!(
            "{what}  {}",
            moved(
                fact.old.map(|old| word_in(old, room)),
                word_in(fact.new, room)
            )
        )
    };
    match &fact.kind {
        FactKind::Storage(storage) => text::written(fact, storage, room),
        FactKind::Balance => {
            let ether = moved(fact.old.map(text::ether), text::ether(fact.new));
            vec![format!("balance  {ether}")]
        }
        FactKind::Nonce => vec![whole("nonce")],
        FactKind::Code => vec![whole("code")],
    }
}

fn step(chain: Chain, viewed: &Viewed, found: &Moved, step: &CauseStep, room: Room) -> Vec<Line> {
    let change = change(&viewed.call, &step.before, &step.after, room);
    let (idx, ids) = match &step.cause {
        Cause::Env(reads) if reads.is_empty() => {
            return vec![format!("  fork   {change}  the rules code runs by changed").into()];
        }
        Cause::Env(reads) => {
            let reads: Vec<&str> = reads.names().collect();
            return vec![format!("  clock  {change}  {}", reads.join(", ")).into()];
        }
        Cause::Writes { idx, facts } => (*idx, facts),
    };
    let when = at_idx(
        idx,
        if found.transactions.contains_key(&idx) {
            idx as usize
        } else {
            0
        },
    );
    let when = match found.transactions.get(&idx) {
        Some(hash) => Line::from("  ")
            .transaction(chain, when, *hash)
            .either("", format!("  {hash}")),
        None => format!("  {when}").into(),
    };
    let mut lines = vec![when.text(format!("  {change}"))];
    for id in ids {
        for fact in found.facts.iter().filter(|fact| fact.id() == *id) {
            lines.extend(cause(chain, viewed, fact, room));
        }
    }
    lines
}

/// Whether only the block itself moved the View, as it does in every block
/// for one that reads the clock.
fn only_clock(found: &Moved) -> bool {
    let steps = found.delta.steps.as_deref().unwrap_or_default();
    let clock = |step: &CauseStep| matches!(&step.cause, Cause::Env(reads) if !reads.is_empty());
    !steps.is_empty() && steps.iter().all(clock)
}

/// The lines of each change, oldest first. Blocks in a row in which only
/// time passed are one line.
fn changes(chain: Chain, viewed: &Viewed, room: Room) -> Vec<Vec<Line>> {
    let call = &viewed.call;
    let mut groups: Vec<Vec<Line>> = Vec::new();
    let mut left = viewed.moves.as_slice();
    while let Some(first) = left.first() {
        let quiet = left.iter().take_while(|found| only_clock(found)).count();
        if quiet > 1 {
            let last = &left[quiet - 1];
            let blocks = format!(
                "blocks {}..{}",
                block_number(first.block.number),
                block_number(last.block.number)
            );
            let moved = change(call, &first.delta.old, &last.delta.new, room);
            groups.push(vec![
                format!("{blocks}  only the clock moved it").into(),
                format!("  clock  {moved}").into(),
            ]);
            left = &left[quiet..];
            continue;
        }
        left = &left[1..];
        let number = block_number(first.block.number);
        let whole = change(call, &first.delta.old, &first.delta.new, room);
        groups.push(match first.delta.steps.as_deref() {
            None => vec![Line::from(format!(
                "after block {} to {number}  {whole}  nothing here says why",
                block_number(first.after.number)
            ))],
            Some(steps) => {
                let title = match steps.len() {
                    1 => format!("block {number}"),
                    _ => format!("block {number}  {whole}"),
                };
                let mut lines = vec![title.into()];
                for one in steps {
                    lines.extend(step(chain, viewed, first, one, room));
                }
                lines
            }
        });
    }
    groups
}

fn reads(viewed: &Viewed) -> String {
    let reads = &viewed.reads;
    let slots = reads.slots.len() as u64;
    let accounts = reads.accounts().len() as u64;
    let mut parts = vec![format!(
        "{} in {}",
        plural(slots, "slot"),
        plural(accounts, "account")
    )];
    if !reads.balances.is_empty() {
        parts.push(plural(reads.balances.len() as u64, "balance"));
    }
    parts.extend(reads.env.names().map(str::to_owned));
    parts.join(", ")
}

/// Renders the daemon's answer to `why` for a View.
pub(crate) fn viewed(chain: Chain, found: &Viewed, cap: Option<usize>) -> Vec<Line> {
    let room = Room::of(cap);
    let call = &found.call;
    let target = call.spec.target;
    let mut header = Line::new()
        .styled(Style::Strong, chain.name())
        .text(" ")
        .account(chain, target, true);
    if let Some(name) = found.names.get(&target) {
        header = header.styled(Style::Strong, format!(" {}", label(name)));
    }
    header = header
        .text(format!(" at block {} · ", block_number(found.block.number)))
        .then(standing(found.block));

    let args = call.args().unwrap_or_default();
    let args: Vec<String> = args.iter().map(|arg| value(&arg.value, room)).collect();
    let outputs = call.outputs(&found.outcome);
    let answer = match outputs.as_deref() {
        Some([one]) => value(&one.value, room),
        Some(all) => plural(all.len() as u64, "value"),
        None => ended(&found.outcome),
    };
    let view = Line::from(format!(
        "{}({})",
        label(&call.function.name),
        args.join(", ")
    ))
    .handle(Thing::View(Box::new(found.view())))
    .text("  ")
    .styled(Style::Strong, answer)
    .text("  ")
    .styled(
        Style::Faint,
        if found.checked { "view chain" } else { "view" },
    )
    .text(format!(" · reads {}", reads(found)));

    let mut page = Page::new(cap);
    page.push(header);
    page.push(view);
    for it in &found.resolved {
        page.push(text::resolved(&it.name));
    }
    if let Some(all) = outputs.as_deref().filter(|all| all.len() > 1) {
        for (at, output) in all.iter().enumerate() {
            let name = match output.name.as_str() {
                "" => format!("value {}", at + 1),
                name => label(name),
            };
            page.push(format!("  {name}  {}", value(&output.value, room)));
        }
    }
    if cap.is_none() {
        for (account, slot) in &found.reads.slots {
            page.push(format!("  reads {account:#x} slot {slot:#x}"));
        }
    }
    for (_, wrong) in &found.contradictions {
        let line = text::contradiction(Span::Range(&[]), wrong, room);
        page.push(Line::new().styled(Style::Bad, format!("!! {line}")));
    }
    if let Some(reorg) = found.reorg {
        page.push(Line::new().styled(
            Style::Bad,
            format!(
                "!! reorg: {} after block {} undone, and this starts over from there",
                plural(reorg.dropped, "block"),
                block_number(reorg.ancestor)
            ),
        ));
    }
    let Some(after) = found.after else {
        page.push("note  the state before this block is not served, so nothing to compare with");
        return page.lines;
    };
    if let Some(gap) = &found.gap {
        let gap: String = words::escaped(gap).chars().take(160).collect();
        page.push(Line::new().styled(Style::Warn, format!("note  not followed: {gap}")));
    }
    if found
        .moves
        .iter()
        .any(|it| it.delta.steps.is_some() && !it.committed)
    {
        page.push(Line::new().styled(
            Style::Warn,
            "note  UNVERIFIED steps: they come from lists that no header commits to",
        ));
    }
    for note in text::notes(0, found.source_problem.as_deref()) {
        page.push(note);
    }
    if found.moves.is_empty() {
        let since = block_number(after.number);
        let apart = found.block.number - after.number;
        page.push(match apart {
            0 => format!("no new block since the last look, block {since}"),
            _ if found.gap.is_some() => format!("the same as after block {since}"),
            _ => {
                let ran = apart - found.untouched as u64;
                let blocks = plural(apart, "block");
                let start = format!("unchanged since block {since}");
                if ran == 0 {
                    format!("{start}: nothing it reads was written in {blocks}")
                } else if ran == apart {
                    format!("{start}, though {blocks} touched what it reads")
                } else {
                    format!("{start}, though {ran} of {blocks} touched what it reads")
                }
            }
        });
        return page.lines;
    }

    // The newest change matters most, so the room goes to it first.
    let mut groups = changes(chain, found, room);
    page.room = page.room.map(|room| room.saturating_sub(90));
    let mut kept = Vec::new();
    let mut cut = 0u64;
    while let Some(mut group) = groups.pop() {
        if kept.is_empty() {
            // Of the newest one at least its first lines are shown.
            while group.len() > 1 && !page.fits(&group) {
                group.pop();
                cut += 1;
            }
        } else if cut > 0 || !page.fits(&group) {
            // Older blocks after a newest one that is not whole would look
            // like all there is.
            let rest: usize = groups.iter().map(Vec::len).sum();
            cut += (group.len() + rest) as u64;
            break;
        }
        let width: usize = group.iter().map(|line| line.width() + 1).sum();
        page.room = page.room.map(|room| room.saturating_sub(width));
        kept.push(group);
    }
    let mut lines = page.lines;
    lines.extend(kept.into_iter().rev().flatten());
    if cut > 0 {
        lines.push(Line::new().styled(
            Style::Faint,
            format!(
                "… not shown: {} of its steps · {}",
                plural(cut, "line"),
                text::RERUN
            ),
        ));
    }
    lines
}

/// What gets a handle in a JSON answer about a View.
pub(crate) fn things(found: &Viewed) -> Vec<Thing> {
    let mut things = vec![
        Thing::View(Box::new(found.view())),
        Thing::Account(found.call.spec.target),
    ];
    let mut add = |thing: Thing| {
        if !things.contains(&thing) {
            things.push(thing);
        }
    };
    // As many as one answer about writes gives, the newest first.
    for moved in found.moves.iter().rev() {
        for hash in moved.transactions.values() {
            add(Thing::Transaction(*hash));
        }
        for fact in &moved.facts {
            add(Thing::Account(fact.account));
            add(Thing::Write(Box::new(fact.clone())));
        }
    }
    things.truncate(200);
    things
}

/// That no log of a transaction is a standard event for a slot it wrote.
fn no_event(logs: usize) -> String {
    match logs {
        0 => "none".into(),
        1 => "its only log is no standard event for this slot".into(),
        logs => format!("none of its {logs} logs is a standard event for this slot"),
    }
}

/// Renders the daemon's answer to `why` for a write.
pub(crate) fn written(chain: Chain, found: &Written, room: Room) -> Vec<Line> {
    let fact = &*found.fact;
    let named = |line: Line, account| {
        let line = line.account(chain, account, true);
        match found.names.get(&account) {
            Some(name) => line.text(format!(" {}", label(name))),
            None => line,
        }
    };
    let header = Line::new().styled(
        Style::Strong,
        format!(
            "{} block {}",
            chain.name(),
            block_number(found.block.number)
        ),
    );
    let header = match &found.by {
        Some(by) => header
            .text(" ")
            .transaction(chain, format!("tx {}", by.index), by.hash)
            .either("", format!(" {}", by.hash)),
        None => header.text(if fact.at.idx == 0 { " pre" } else { " post" }),
    };
    let mut lines = vec![header.text(" · ").then(standing(found.block))];
    for (_, wrong) in &found.contradictions {
        let line = text::contradiction(Span::Range(&[]), wrong, room);
        lines.push(Line::new().styled(Style::Bad, format!("!! {line}")));
    }
    let place = Line::from("write").handle(Thing::Write(found.fact.clone()));
    lines.push(named(place.text(" "), fact.account));
    lines.extend(
        changed(fact, room)
            .into_iter()
            .map(|body| Line::from(format!("  {body}  ")).styled(Style::Faint, grades(fact))),
    );
    let Some(by) = &found.by else {
        lines.push(if fact.at.idx == 0 {
            "from   the block itself, before its first transaction".into()
        } else {
            "from   the block itself, after its last transaction".into()
        });
        return lines;
    };
    lines.push(match by.from {
        Some(from) => Line::from("from   ")
            .account(chain, from, true)
            .text(", who signed it"),
        None => "from   unknown: the node does not serve the transaction's bytes".into(),
    });
    let to = match by.to {
        Some(to) => named(Line::from("calls  "), to),
        None => "calls  nobody: it creates a contract".into(),
    };
    lines.push(match (&by.call, by.input.len()) {
        (Some(call), _) => to.text(format!(
            " {}({})",
            label(&call.function),
            listed(&call.args, room)
        )),
        (None, 0) => to.text(" with no calldata"),
        (None, len) if len >= 4 && by.to.is_some() => to.text(format!(
            " function {}, which no verified ABI names, with {}",
            raw(&by.input[..4]),
            plural(len as u64, "byte")
        )),
        (None, len) => to.text(format!(" with {}", plural(len as u64, "byte"))),
    });
    if found.logs.is_empty() {
        lines.push(format!("logs   {}", no_event(by.logs)).into());
    }
    for check in &found.logs {
        let subject = match check.log {
            Some(log) => format!("log {log} {}", check.event),
            None => format!("{} slot", check.event),
        };
        let line = format!("logs   {subject} {}", check.verdict);
        lines.push(if check.matched {
            line.into()
        } else {
            Line::new().styled(Style::Bad, format!("!! {line}"))
        });
    }
    lines
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use alloy_primitives::{Address, B256, U256};
    use ethm_query::ResolvedName;
    use ethm_query::proven::{BlockLine, Cursor, Names};
    use ethm_state::StatePoint;
    use ethm_views::{EnvReads, ReadSet, ViewDelta, function};

    use super::*;
    use crate::scope::{Strict, viewed_refusal};

    fn returned(value: U256) -> Outcome {
        Outcome::Returned(value.to_be_bytes::<32>().into())
    }

    fn at(number: u64) -> Cursor {
        Cursor {
            number,
            hash: B256::with_last_byte(number as u8),
        }
    }

    /// A block that takes a View through these values, by the clock or by
    /// one transaction after another.
    fn block(number: u64, values: &[U256], clock: bool) -> Moved {
        let steps = values.windows(2).enumerate().map(|(at, pair)| CauseStep {
            cause: if clock {
                Cause::Env(EnvReads::TIMESTAMP)
            } else {
                Cause::Writes {
                    idx: at as u32 + 1,
                    facts: Vec::new(),
                }
            },
            before: returned(pair[0]),
            after: returned(pair[1]),
        });
        Moved {
            after: at(number - 1),
            block: at(number),
            committed: true,
            delta: ViewDelta {
                from: StatePoint::end(at(number - 1).hash),
                to: StatePoint::end(at(number).hash),
                old: returned(values[0]),
                new: returned(values[values.len() - 1]),
                steps: Some(steps.collect()),
            },
            facts: Vec::new(),
            transactions: BTreeMap::new(),
        }
    }

    fn followed(moves: Vec<Moved>) -> Viewed {
        let function = function("phase()(uint256)", 0, None).unwrap();
        let (first, last) = (&moves[0], &moves[moves.len() - 1]);
        Viewed {
            resolved: Vec::new(),
            block: BlockLine {
                number: last.block.number,
                hash: last.block.hash,
                finalized: true,
                standing: ethm_query::proven::Standing::Checked,
            },
            call: ViewCall::new(Address::ZERO, function, &[]).unwrap(),
            outcome: last.delta.new.clone(),
            reads: ReadSet::default(),
            checked: true,
            after: Some(first.after),
            resumed: true,
            reorg: None,
            moves,
            untouched: 0,
            gap: None,
            names: Names::new(),
            contradictions: Vec::new(),
            source_problem: None,
        }
    }

    fn shown(found: &Viewed, cap: Option<usize>) -> String {
        let mut lines = viewed(Chain::Hoodi, found, cap);
        if cap.is_none() {
            lines = crate::line::in_full(lines);
        }
        crate::line::write(&lines, &[], false)
    }

    fn text(moves: Vec<Moved>, cap: Option<usize>) -> String {
        shown(&followed(moves), cap)
    }

    /// The View is proven, and nothing proves whom a name is for.
    #[test]
    fn an_address_that_a_node_gave_for_a_name_is_not_proven() {
        let one = [U256::from(1), U256::from(2)];
        let mut found = followed(vec![block(11, &one, true)]);
        assert!(viewed_refusal(&found, Some(Strict::Unverified)).is_none());
        found.resolved.push(ResolvedName {
            name: "alice.eth".into(),
            address: Address::repeat_byte(0xab),
        });
        let text = shown(&found, None);
        let said = "alice.eth · resolved by the node, not checked";
        assert!(text.contains(said), "{text}");
        let refused = viewed_refusal(&found, Some(Strict::Unverified)).unwrap();
        assert_eq!(refused.exit, 3);
        assert!(refused.message.contains("alice.eth"), "{}", refused.message);
    }

    /// `--all` is for somebody who wants to copy it.
    #[test]
    fn with_no_cap_every_address_is_whole() {
        let mut found = followed(vec![block(11, &[U256::from(1), U256::from(2)], true)]);
        let function = function("owner(address)(address)", 1, None).unwrap();
        let account = Address::repeat_byte(0xab);
        let whole = account.to_string();
        found.call = ViewCall::new(account, function, std::slice::from_ref(&whole)).unwrap();
        found.outcome = Outcome::Returned(account.into_word().into());
        found.moves = Vec::new();
        let text = shown(&found, None);
        assert_eq!(text.matches(&whole).count(), 3, "{text}");
        assert!(!text.contains('…'), "{text}");
        assert!(shown(&found, Some(crate::text::MAX_CHARS)).contains('…'));
    }

    #[test]
    fn a_clock_that_comes_around_says_so() {
        let [one, two] = [1, 2].map(U256::from);
        let around = vec![block(11, &[one, two], true), block(12, &[two, one], true)];
        let text = text(around, None);
        assert!(
            text.contains("blocks 11..12  only the clock moved it\n  clock  back to what it was\n"),
            "{text}"
        );
    }

    #[test]
    fn writes_that_come_around_in_one_block_say_so() {
        let [one, two] = [1, 2].map(U256::from);
        let text = text(vec![block(11, &[one, two, one], false)], None);
        assert!(text.contains("block 11  back to what it was\n"), "{text}");
    }

    #[test]
    fn no_older_block_comes_after_a_newest_one_that_is_cut() {
        let small = [1, 2].map(U256::from);
        let large: Vec<U256> = (0..20).map(|bit| U256::MAX >> bit).collect();
        let moves = || vec![block(11, &small, false), block(12, &large, false)];
        let whole = text(moves(), None);
        assert!(
            whole.contains("block 11\n") && whole.contains("block 12  "),
            "{whole}"
        );
        // Whatever the room, the older block shows only under a whole newer
        // one, and every line is shown or counted.
        let lines = whole.lines().count();
        let mut cuts = 0;
        for cap in (300..whole.len() + 200).step_by(7) {
            let text = text(moves(), Some(cap));
            let Some((_, cut)) = text.split_once("… not shown: ") else {
                continue;
            };
            cuts += 1;
            assert!(
                !text.contains("block 11\n") || text.contains("tx 18"),
                "{cap}: {text}"
            );
            let cut: usize = cut.split(' ').next().unwrap().parse().unwrap();
            assert_eq!(text.lines().count() - 1 + cut, lines, "{cap}: {text}");
        }
        assert!(cuts > 50, "only {cuts} answers were cut");
    }

    #[test]
    fn logs_are_counted_in_words() {
        assert_eq!(no_event(0), "none");
        assert_eq!(
            no_event(1),
            "its only log is no standard event for this slot"
        );
        assert_eq!(
            no_event(3),
            "none of its 3 logs is a standard event for this slot"
        );
    }
}
