//! The default text output of writes, and its budget.
//!
//! This module owns what a line of a write looks like, the order of lines,
//! and what is cut when the answer does not fit. It decides nothing about
//! trust: every grade it prints was set by `ethm-core`.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
};

use alloy_primitives::{Address, B256, U256};
use ethm_core::{Class, Coverage, CrossCheck, Fact, FactKind, StorageFact, Verdict};
use ethm_eip8317::Contradiction;
use ethm_query::proven::{
    BlockLine, Changes, RangeDiff, Since, Standing, TAIL, Tail, TailBlock, Thing, Upgrade,
};
use ethm_state::{Chain, CodeIdentity, Delegate};

use crate::{
    line::{Line, Page, Style},
    scope::{Scope, Span},
    words::{
        Room, address_in, bit_range, escaped, grades, grouped, label, label_of_name, moved, name,
        path, shown, word, word_in,
    },
};

/// The default cap on printed characters. An answer here is mostly hex and
/// digits, which a tokenizer splits finely: measured on the stored snapshots,
/// 1,000 characters stays under 400 tokens and 1,100 does not.
pub(crate) const MAX_CHARS: usize = 1_000;
/// How the last line says to get what a cap cut.
pub(crate) const RERUN: &str = "add --all to list them";
/// Dark contracts listed one per line when the answer is capped. The rest
/// are counted in the last line.
const DARK_LINES: usize = 4;
/// Failed checks of one kind listed one per line when the answer is capped.
/// More of them are one line with their number.
const CHECK_LINES: usize = 3;
/// The least room worth giving to one block of several.
const BLOCK_ROOM: usize = 160;

/// How an answer is cut.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// The most characters, `None` for everything.
    pub(crate) cap: Option<usize>,
    /// Only writes of this class. The counts stay those of all.
    pub(crate) only: Option<Class>,
}

/// What was left out of an answer.
#[derive(Clone, Default)]
struct Cut {
    lines: usize,
    named: u64,
    located: u64,
    dark: u64,
    dark_contracts: BTreeSet<Address>,
}

impl Cut {
    fn add(&mut self, more: Self) {
        self.lines += more.lines;
        self.named += more.named;
        self.located += more.located;
        self.dark += more.dark;
        self.dark_contracts.extend(more.dark_contracts);
    }

    /// The parts of the last line.
    fn parts(&self) -> Vec<String> {
        let mut parts = Vec::new();
        if self.lines > 0 {
            let what = match self.lines {
                1 => "contradiction, failed check or code change",
                _ => "contradictions, failed checks or code changes",
            };
            parts.push(format!("{} {what}", self.lines));
        }
        if self.named > 0 {
            parts.push(format!("{} named", self.named));
        }
        if self.located > 0 {
            parts.push(format!("{} located", self.located));
        }
        if self.dark > 0 {
            parts.push(format!(
                "{} dark in {}",
                self.dark,
                plural(self.dark_contracts.len() as u64, "contract")
            ));
        }
        parts
    }
}

pub(crate) fn plural(count: u64, one: &str) -> String {
    format!(
        "{} {one}{}",
        grouped(&count.to_string()),
        if count == 1 { "" } else { "s" }
    )
}

/// A block access index in words: a transaction by its index, or what runs
/// before and after them all.
pub(crate) fn at_idx(idx: u32, transactions: usize) -> String {
    match idx {
        0 => "pre".into(),
        idx if idx as usize > transactions => "post".into(),
        idx => format!("tx {}", idx - 1),
    }
}

/// When one Fact of a scope happened.
fn when(scope: &Scope, position: usize) -> Line {
    let fact = scope.facts[position];
    let idx = fact.at.idx;
    let (hash, text) = match scope.span {
        Span::Block(transactions) => (
            transactions.get((idx as usize).wrapping_sub(1)).copied(),
            at_idx(idx, transactions.len()),
        ),
        Span::Range(by) => {
            let by = by.get(position).copied().flatten();
            let block = grouped(&fact.at.block_number.to_string());
            // Without a transaction it ran before them all or after.
            let within = at_idx(idx, if by.is_some() { idx as usize } else { 0 });
            (by, format!("block {block} {within}"))
        }
    };
    match hash {
        Some(hash) if scope.handles => Line::new().transaction(scope.chain, text, hash),
        _ => text.into(),
    }
}

fn account(scope: &Scope, account: Address) -> Line {
    Line::new().account(scope.chain, account, scope.handles)
}

/// The lines of one storage write: one per value a layout names in it, or
/// one for the whole slot.
fn write_lines(scope: &Scope, position: usize, storage: &StorageFact, room: Room) -> Vec<Line> {
    let fact = scope.facts[position];
    let start = if scope.handles {
        // A handle comes with a space before it.
        Line::from(" ")
            .handle(Thing::Write(Box::new(fact.clone())))
            .text("  ")
    } else {
        Line::from("  ")
    };
    let start = start.then(when(scope, position));
    let trust = grades(fact);
    written(fact, storage, room)
        .into_iter()
        .map(|body| {
            start
                .clone()
                .text(format!("  {body}  "))
                .styled(Style::Faint, trust.clone())
        })
        .collect()
}

/// What one storage write changed: a name with the old and the new value for
/// each value a layout names in the slot, or one for the whole slot.
pub(crate) fn written(fact: &Fact, storage: &StorageFact, room: Room) -> Vec<String> {
    // A name with no grade is the claim of a layout nothing has proven yet,
    // and the mark says so. A name the block shows wrong is not here at all:
    // `ethm-core` takes a contradicted entry out of its Facts, so such a
    // write has no naming and prints below as a place and a raw value.
    let mark = if fact.class() == Some(Class::Named) {
        ""
    } else {
        "?"
    };
    let mut bodies = Vec::new();
    let values = storage.naming.iter().flat_map(|naming| &naming.values);
    for (position, value) in values.enumerate() {
        if value.changed == Some(false) {
            continue;
        }
        let invalid = if value.valid {
            ""
        } else {
            " (not a value of its type)"
        };
        bodies.push(format!(
            "{}{mark}  {}{invalid}",
            name(storage, position, room),
            moved(
                value.old.as_ref().map(|old| shown(value, old, room)),
                shown(value, &value.new, room)
            ),
        ));
    }
    if bodies.is_empty() {
        let place = match &storage.path {
            Some(found) => path(found, room),
            None => format!("slot {}", word_in(storage.slot, room)),
        };
        bodies.push(format!(
            "{place}  {}",
            moved(
                fact.old.map(|old| word_in(old, room)),
                word_in(fact.new, room)
            )
        ));
    }
    bodies
}

/// That the address of an ENS name is what a node said.
pub(crate) fn resolved(name: &str) -> String {
    format!(
        "name    {} · resolved by the node, not checked",
        label_of_name(name)
    )
}

/// Where a write showed a layout wrong: the transaction, the account, the
/// entry, and the slot and bits a layout author needs to fix the file.
pub(crate) fn contradiction(span: Span, found: &Contradiction, room: Room) -> String {
    let when = match span {
        Span::Block(transactions) => at_idx(found.idx, transactions.len()),
        Span::Range(_) => format!("block {}", grouped(&found.block.to_string())),
    };
    let account = address_in(found.account, room);
    format!("{when}  {account}  {}", wrong_entry(found, room))
}

/// The entry that is shown wrong, with the slot and bits that show it.
pub(crate) fn wrong_entry(found: &Contradiction, room: Room) -> String {
    format!(
        "layout entry {} contradicted: {} in slot {}, bits {}",
        label(&found.entry),
        found.kind.name(),
        word_in(found.slot, room),
        bit_range(found.mask),
    )
}

fn check_line(scope: &Scope, check: &CrossCheck, room: Room) -> String {
    let subject = match check.log {
        Some(_) => format!("log {} by", check.event.name()),
        None => format!("write to the {} slot of", check.event.name()),
    };
    let transactions = match scope.span {
        Span::Block(transactions) => transactions.len(),
        Span::Range(_) => usize::MAX,
    };
    format!(
        "{}  {subject} {}  {}",
        at_idx(check.idx, transactions),
        address_in(check.account, room),
        check.verdict.word()
    )
}

fn share(part: u64, whole: u64) -> String {
    format!(
        "{part} ({}%)",
        (100 * part + whole / 2).checked_div(whole).unwrap_or(0)
    )
}

/// The writes of a scope by class.
pub(crate) fn counts(coverage: Coverage) -> String {
    format!(
        "{} · named {} located {} dark {}",
        plural(coverage.writes, "write"),
        share(coverage.named, coverage.writes),
        share(coverage.located, coverage.writes),
        share(coverage.dark, coverage.writes),
    )
}

/// The same for a block that was read from a file. No state is read then, so
/// nothing says that it was checked.
fn standing_of_file(block: BlockLine) -> Line {
    match block.standing {
        Standing::NoCommitment => Line::new().styled(
            Style::Warn,
            "UNVERIFIED: this pre-fork header commits to no Change List",
        ),
        _ => standing(block),
    }
}

/// What stands behind a block, and whether it can still be undone.
pub(crate) fn standing(block: BlockLine) -> Line {
    let line = match block.standing {
        Standing::Checked => Line::from("checked"),
        Standing::NoCommitment => Line::new().styled(
            Style::Warn,
            "state checked, writes UNVERIFIED: this pre-fork header commits to no Change List",
        ),
        Standing::UntrustedHeader => Line::new().styled(
            Style::Warn,
            "UNVERIFIED: nothing vouches for this header, so no value has the chain grade",
        ),
    };
    if block.finalized {
        line
    } else {
        line.text(" · not final")
    }
}

/// What a `--delta` answer was compared with.
pub(crate) fn since(since: Option<Since>) -> Line {
    match since {
        Some(Since {
            block: Some(block), ..
        }) => format!(" · since block {}", grouped(&block.to_string())).into(),
        Some(Since { reorged: true, .. }) => Line::new().styled(
            Style::Warn,
            " · all of it: a reorg undid the block of the last look",
        ),
        Some(_) => " · the first look".into(),
        None => Line::new(),
    }
}

/// A change of the code an account runs. The line says in which block and of
/// which account only when the lines around it do not.
pub(crate) fn upgrade(chain: Chain, found: &Upgrade, block: bool, account: bool) -> Line {
    let mut line = Line::new().styled(Style::Bad, "!! ");
    if block {
        line = line.text(format!("block {} ", grouped(&found.block.to_string())));
    }
    line = match found.transaction {
        Some(hash) => line.transaction(chain, format!("tx {}", found.idx - 1), hash),
        None => line.text(if found.idx == 0 { "pre" } else { "post" }),
    };
    if account {
        line = line.text("  ").account(chain, found.after.account, true);
    }
    let runs = |line: Line, identity: &CodeIdentity| match identity.delegate {
        Delegate::To(target) => line.account(chain, target.address, true),
        Delegate::Unresolved { ask, .. } => line
            .text("what its beacon names, ")
            .account(chain, ask, true),
        Delegate::None if identity.has_code() => {
            line.text(format!("code {}", word(identity.code_hash.into())))
        }
        Delegate::None => line.text("no code"),
    };
    let line = runs(line.text("  runs "), &found.after).text(", before ");
    runs(line, &found.before)
}

/// The lines of a scope, as many as fit.
fn body(scope: &Scope, page: &mut Page, limits: Limits) -> Cut {
    let mut cut = Cut::default();
    let capped = limits.cap.is_some();
    let room = Room::of(limits.cap);
    let wanted = |class: Class| limits.only.is_none_or(|only| only == class);
    let mut offer = |page: &mut Page, line: Line| {
        if !page.offer(vec![line]) {
            cut.lines += 1;
        }
    };

    // 1. What went wrong: a layout a write shows wrong, a log with no write.
    let bad = |text: String| Line::new().styled(Style::Bad, format!("!! {text}"));
    for (_, found) in &scope.contradictions {
        offer(page, bad(contradiction(scope.span, found, room)));
    }
    let mut failed: BTreeMap<(&str, bool), Vec<&CrossCheck>> = BTreeMap::new();
    for check in &scope.checks {
        if check.verdict != Verdict::Matched {
            let kind = (check.event.name(), check.log.is_some());
            failed.entry(kind).or_default().push(check);
        }
    }
    for ((event, logged), checks) in failed {
        if !capped || checks.len() <= CHECK_LINES {
            for check in checks {
                offer(page, bad(check_line(scope, check, room)));
            }
            continue;
        }
        let of: BTreeSet<Address> = checks.iter().map(|check| check.account).collect();
        let (count, contracts) = (checks.len() as u64, plural(of.len() as u64, "contract"));
        offer(
            page,
            bad(if logged {
                format!(
                    "{} without matching storage writes across {contracts}",
                    plural(count, &format!("{event} log"))
                )
            } else {
                format!(
                    "{} to {event} slots without a matching log across {contracts}",
                    plural(count, "write")
                )
            }),
        );
    }

    // 2. Code changes.
    let numbered = || scope.facts.iter().copied().enumerate();
    let codes = numbered().filter(|(_, fact)| {
        // An upgrade line says more of the same change.
        fact.kind == FactKind::Code && !scope.upgraded.contains(&(fact.account, fact.at.idx))
    });
    for (position, fact) in codes {
        let line = when(scope, position)
            .text("  ")
            .then(account(scope, fact.account))
            .text("  code changed  ")
            .styled(Style::Faint, grades(fact));
        offer(page, line);
    }

    // 3. Dark writes, one line per contract. A reader that asked for the
    //    dark ones gets each of them below.
    let mut per_account: BTreeMap<Address, Vec<(usize, &Fact, &StorageFact)>> = BTreeMap::new();
    for (position, fact) in numbered() {
        if let Some(storage) = fact.storage() {
            per_account
                .entry(fact.account)
                .or_default()
                .push((position, fact, storage));
        }
    }
    let mut dark_accounts: Vec<(Address, u64)> = per_account
        .iter()
        .map(|(account, writes)| {
            let dark = writes
                .iter()
                .filter(|(_, fact, _)| fact.class() == Some(Class::Dark))
                .count() as u64;
            (*account, dark)
        })
        .filter(|(_, dark)| *dark > 0 && limits.only.is_none())
        .collect();
    dark_accounts.sort_by_key(|(account, dark)| (u64::MAX - dark, *account));
    let value_grade = if scope.block.standing == Standing::Checked {
        "chain dark"
    } else {
        "dark"
    };
    for (position, (dark_account, dark)) in dark_accounts.iter().enumerate() {
        let line = Line::new()
            .styled(Style::Warn, "dark")
            .text("  ")
            .then(account(scope, *dark_account))
            .text(format!(
                "  {dark} write{}  ",
                if *dark == 1 { "" } else { "s" }
            ))
            .styled(Style::Faint, value_grade);
        let listed = (!capped || position < DARK_LINES) && page.offer(vec![line]);
        if !listed {
            cut.dark += dark;
            cut.dark_contracts.insert(*dark_account);
        }
    }

    // 4. Each contract's writes: the ones with a proven name first, then the
    //    ones with a place. With no cap, its dark writes too.
    let mut accounts: Vec<_> = per_account.iter().collect();
    accounts.sort_by_key(|(account, writes)| {
        let named = writes
            .iter()
            .any(|(_, fact, _)| fact.class() == Some(Class::Named));
        let asked = writes
            .iter()
            .any(|(_, _, storage)| storage.naming.is_some());
        (!named, !asked, usize::MAX - writes.len(), **account)
    });
    for (written, writes) in accounts {
        let mut titled = false;
        for class in [Class::Named, Class::Located, Class::Dark] {
            if !wanted(class) || (class == Class::Dark && capped && limits.only.is_none()) {
                continue;
            }
            for (position, _, storage) in writes
                .iter()
                .filter(|(_, fact, _)| fact.class() == Some(class))
            {
                let mut lines = write_lines(scope, *position, storage, room);
                // The first line of the answer names the only contract.
                if !titled && scope.alone != Some(*written) {
                    let total = writes.len();
                    let title = account(scope, *written).text(match scope.name_of(*written) {
                        Some(name) => format!("  {name}"),
                        None => String::new(),
                    });
                    let count = format!("  {total} write{}", if total == 1 { "" } else { "s" });
                    lines.insert(0, title.text(count));
                }
                if page.offer(lines) {
                    titled = true;
                } else {
                    match class {
                        Class::Named => cut.named += 1,
                        Class::Located => cut.located += 1,
                        // Only without the lines per contract above.
                        Class::Dark => {
                            cut.dark += 1;
                            cut.dark_contracts.insert(*written);
                        }
                    }
                }
            }
        }
    }
    cut
}

/// The last line, when something was left out.
fn cut_line(parts: &[String], more: &str) -> Option<Line> {
    (!parts.is_empty()).then(|| {
        Line::new().styled(
            Style::Faint,
            format!("… not shown: {} · {more}", parts.join(", ")),
        )
    })
}

/// What an answer is missing because something was not served.
pub(crate) fn notes(unread: usize, source_problem: Option<&str>) -> Vec<Line> {
    let mut notes = Vec::new();
    if unread > 0 {
        notes.push(format!(
            "note  {} got no layout: the node does not serve the state before this block",
            plural(unread as u64, "contract")
        ));
    }
    if let Some(problem) = source_problem {
        let problem: String = escaped(problem).chars().take(120).collect();
        notes.push(format!("note  some names may be missing: {problem}"));
    }
    notes.into_iter().map(Line::from).collect()
}

/// Why the head an answer was read under is not the newest trusted one.
pub(crate) fn head_note(problem: &str) -> Line {
    let problem: String = escaped(problem).chars().take(160).collect();
    Line::new().styled(Style::Warn, format!("note  head: {problem}"))
}

fn room(lines: &[Line]) -> usize {
    let mut page = Page::new(Some(usize::MAX));
    lines.iter().cloned().for_each(|line| page.push(line));
    usize::MAX - page.room.unwrap_or_default()
}

/// The first line of one block or one part of it.
fn header(scope: &Scope) -> Line {
    let mut header = Line::new().styled(
        Style::Strong,
        format!(
            "{} block {}",
            scope.chain.name(),
            grouped(&scope.block.number.to_string())
        ),
    );
    if let (Some(tx), Span::Block(transactions)) = (scope.tx, scope.span) {
        let text = format!("tx {tx}");
        header = header.text(" ");
        header = match transactions.get(tx as usize) {
            Some(hash) if scope.handles => header.transaction(scope.chain, text, *hash),
            _ => header.text(text),
        };
    }
    header
        .text(format!(" · {} · ", counts(scope.coverage())))
        .then(if scope.handles {
            standing(scope.block)
        } else {
            standing_of_file(scope.block)
        })
}

/// Renders one block or one part of it.
pub(crate) fn block(scope: &Scope, limits: Limits, after: Vec<Line>) -> Vec<Line> {
    let header = header(scope);
    let mut matched: BTreeMap<&str, usize> = BTreeMap::new();
    for check in &scope.checks {
        if check.verdict == Verdict::Matched {
            *matched.entry(check.event.name()).or_default() += 1;
        }
    }
    let mut last = Vec::new();
    if !matched.is_empty() {
        let parts: Vec<String> = matched
            .iter()
            .map(|(event, count)| format!("{count} {event}"))
            .collect();
        last.push(format!("logs  {} matched their writes", parts.join(", ")).into());
    }
    last.extend(after);

    // What comes last is always printed, so its room is taken first. The
    // line that says what was cut is sized for its longest form.
    // The first line counts twice: it is the densest in tokens.
    let reserve = 120 + RERUN.len() + room(&last) + room(std::slice::from_ref(&header));
    let mut page = Page::new(limits.cap);
    page.push(header);
    page.room = page.room.map(|room| room.saturating_sub(reserve));
    let cut = body(scope, &mut page, limits);

    // Every log check, when nothing is capped.
    if limits.cap.is_none() {
        for check in &scope.checks {
            if check.verdict == Verdict::Matched {
                page.push(check_line(scope, check, Room::Whole));
            }
        }
    }
    let mut lines = page.lines;
    lines.extend(last);
    lines.extend(cut_line(&cut.parts(), RERUN));
    lines
}

/// Renders the daemon's answer to `show` for a block, a transaction or a
/// write.
pub(crate) fn changes(scope: &Scope, changes: &Changes, limits: Limits) -> Vec<Line> {
    if changes.unchanged {
        let header = header(scope).then(since(changes.since));
        return vec![header.text(" · nothing changed")];
    }
    let after = notes(changes.unread.len(), changes.source_problem.as_deref());
    let mut lines = block(scope, limits, after);
    if let Some(header) = lines.first_mut() {
        *header = std::mem::take(header).then(since(changes.since));
    }
    lines
}

/// The first line of a `tail`.
fn tail_header(chain: Chain, tail: &Tail) -> Line {
    let mut header = Line::new().styled(Style::Strong, chain.name());
    if let (Some(first), Some(last)) = (tail.blocks.first(), tail.blocks.last()) {
        let (first, last) = (first.block.number, last.block.number);
        header = header.styled(
            Style::Strong,
            if first == last {
                format!(" block {}", grouped(&last.to_string()))
            } else {
                format!(
                    " blocks {}..{}",
                    grouped(&first.to_string()),
                    grouped(&last.to_string())
                )
            },
        );
    }
    for (position, contract) in tail.contracts.iter().enumerate() {
        // The counts say how much there is, and these say of what.
        if position == 3 {
            let more = tail.contracts.len() - position;
            header = header.text(format!(" and {more} more"));
            break;
        }
        header = header
            .text(if position == 0 { " · " } else { ", " })
            .account(chain, *contract, true);
        if let Some(name) = tail.names.get(contract) {
            header = header.text(format!(" {}", label(name)));
        }
    }
    header
}

pub(crate) fn total(blocks: &[TailBlock]) -> Coverage {
    let mut all = Coverage::default();
    for block in blocks {
        all.writes += block.coverage.writes;
        all.named += block.coverage.named;
        all.located += block.coverage.located;
        all.dark += block.coverage.dark;
    }
    all
}

/// What a `tail` says before its blocks: blocks that were undone, and blocks
/// that are too many to show.
fn tail_breaks(tail: &Tail) -> Vec<Line> {
    let mut lines = Vec::new();
    if let Some(reorg) = tail.reorg {
        lines.push(Line::new().styled(
            Style::Bad,
            format!(
                "!! reorg: {} after block {} undone, what follows replaces them",
                plural(reorg.dropped, "block"),
                grouped(&reorg.ancestor.to_string())
            ),
        ));
    }
    if let Some((first, last)) = tail.skipped {
        // Without an end the same newest blocks would be shown again, and
        // with one that is too late the first of those.
        let contracts: String = tail
            .contracts
            .iter()
            .map(|it| format!("{it:#x} "))
            .collect();
        lines.push(
            format!(
                "… {} not read: {first}..{last} · ethm tail {contracts}--from {first} --block {}",
                plural(last - first + 1, "block"),
                last.min(first + TAIL - 1)
            )
            .into(),
        );
    }
    lines
}

/// The lines of one block of a `tail`: the changes of code, then the rest.
fn tail_block(
    chain: Chain,
    tail: &Tail,
    block: &TailBlock,
    page: &mut Page,
    limits: Limits,
) -> Cut {
    let scope = Scope::tail(chain, block, tail);
    let mut cut = Cut::default();
    let mut warn = |page: &mut Page, line: Line| {
        if !page.offer(vec![line]) {
            cut.lines += 1;
        }
    };
    for found in &block.upgrades {
        warn(page, upgrade(chain, found, false, scope.alone.is_none()));
    }
    if block.failed_checks > 0 {
        let line = format!(
            "!! {} not matched by writes · ethm show {} --writes",
            plural(u64::from(block.failed_checks), "standard event"),
            block.block.number
        );
        warn(page, Line::new().styled(Style::Bad, line));
    }
    cut.add(body(&scope, page, limits));
    cut
}

/// Renders the daemon's answer to `tail`.
pub(crate) fn tail(chain: Chain, tail: &Tail, limits: Limits) -> Vec<Line> {
    let mut page = Page::new(limits.cap);
    let header = tail_header(chain, tail);
    let names = |page: &mut Page| {
        for it in &tail.resolved {
            page.push(resolved(&it.name));
        }
    };
    let Some(newest) = tail.blocks.last() else {
        let head = grouped(&tail.head.number.to_string());
        page.push(header.text(format!(" · no new block since {head}")));
        names(&mut page);
        tail_breaks(tail)
            .into_iter()
            .for_each(|line| page.push(line));
        return page.lines;
    };
    let shows = |block: &TailBlock| {
        !block.facts.is_empty()
            || !block.upgrades.is_empty()
            || block.failed_checks > 0
            || !block.contradictions.is_empty()
    };
    // The weakest block says what stands behind the whole.
    let weakest = tail
        .blocks
        .iter()
        .map(|block| block.block)
        .find(|block| block.standing != Standing::Checked)
        .unwrap_or(newest.block);
    page.push(
        header
            .text(format!(" · {} · ", counts(total(&tail.blocks))))
            .then(standing(BlockLine {
                finalized: newest.block.finalized,
                ..weakest
            })),
    );
    names(&mut page);
    tail_breaks(tail)
        .into_iter()
        .for_each(|line| page.push(line));
    let last = notes(0, tail.source_problem.as_deref());
    page.room = page
        .room
        .map(|left| left.saturating_sub(150 + RERUN.len() + room(&last)));

    // The newest block matters most, so the room is given out from there,
    // each block an equal part of what is left.
    let blocks: Vec<&TailBlock> = tail.blocks.iter().filter(|block| shows(block)).collect();
    let several = tail.blocks.len() > 1;
    let mut sections: Vec<Vec<Line>> = Vec::new();
    let mut cut = Cut::default();
    let mut unlisted = Vec::new();
    for (position, block) in blocks.iter().enumerate().rev() {
        let part = page
            .room
            .map(|room| (room / (position + 1)).max(BLOCK_ROOM).min(room));
        let mut section = Page::new(part);
        if several {
            let title = Line::new().styled(
                Style::Strong,
                format!("block {}", grouped(&block.block.number.to_string())),
            );
            let title = title.text(format!(" · {}", counts(block.coverage)));
            if !section.offer(vec![title]) {
                unlisted.push(*block);
                continue;
            }
        }
        cut.add(tail_block(chain, tail, block, &mut section, limits));
        page.room = page
            .room
            .map(|room| room - (part.unwrap_or_default() - section.room.unwrap_or_default()));
        sections.push(section.lines);
    }
    let mut lines = page.lines;
    lines.extend(sections.into_iter().rev().flatten());
    lines.extend(last);
    let mut parts = cut.parts();
    if !unlisted.is_empty() {
        let missed: Vec<TailBlock> = unlisted.into_iter().cloned().collect();
        let all = total(&missed);
        parts.push(format!(
            "{} with {}, {} dark",
            plural(missed.len() as u64, "older block"),
            plural(all.writes, "write"),
            all.dark
        ));
    }
    lines.extend(cut_line(&parts, RERUN));
    lines
}

/// Renders the daemon's answer to `diff` for a contract.
pub(crate) fn range(chain: Chain, range: &RangeDiff, limits: Limits) -> Vec<Line> {
    let scope = Scope::range(chain, range);
    let (after, to) = (range.after.number, range.to.number);
    let mut header = Line::new()
        .styled(Style::Strong, chain.name())
        .text(" ")
        .account(chain, range.account, true);
    if let Some(name) = scope.name_of(range.account) {
        header = header.text(format!(" {name}"));
    }
    header = header.text(format!(
        " · after block {} to {} · ",
        grouped(&after.to_string()),
        grouped(&to.to_string())
    ));
    let same = range.facts.is_empty() && range.upgrades.is_empty() && range.writes == 0;
    let by = range.name.as_deref().map(|it| Line::from(resolved(it)));
    if same {
        let same = header
            .text("nothing changed · ")
            .then(standing(range.to))
            .then(since(range.since));
        return std::iter::once(same).chain(by).collect();
    }
    let places = scope.coverage();
    header = header
        .text(format!(
            "{}, {} changed: named {} located {} dark {}",
            plural(range.writes, "write"),
            plural(places.writes, "place"),
            places.named,
            places.located,
            places.dark,
        ))
        .text(if range.restored > 0 {
            format!(", {} back to what it was", range.restored)
        } else {
            String::new()
        })
        .text(" · ")
        .then(standing(range.to))
        .then(since(range.since));

    let last = notes(0, range.source_problem.as_deref());
    let mut page = Page::new(limits.cap);
    page.push(header);
    by.into_iter().for_each(|line| page.push(line));
    page.room = page
        .room
        .map(|left| left.saturating_sub(120 + RERUN.len() + room(&last)));
    let mut cut = Cut::default();
    for found in &range.upgrades {
        if !page.offer(vec![upgrade(chain, found, true, false)]) {
            cut.lines += 1;
        }
    }
    for fact in &range.facts {
        if fact.kind == FactKind::Balance {
            let line = format!("balance  {}", moved(fact.old.map(ether), ether(fact.new)));
            if !page.offer(vec![
                Line::from(line + "  ").styled(Style::Faint, grades(fact)),
            ]) {
                cut.lines += 1;
            }
        }
    }
    cut.add(body(&scope, &mut page, limits));
    let mut lines = page.lines;
    lines.extend(last);
    lines.extend(cut_line(&cut.parts(), RERUN));
    lines
}

/// An amount of wei in ether, to the last digit.
pub(crate) fn ether(wei: U256) -> String {
    format!("{} ETH", scaled(wei, 18))
}

/// An integer that counts in units of 10^-`decimals`, to the last digit.
pub(crate) fn scaled(amount: impl Display, decimals: u8) -> String {
    let decimals = usize::from(decimals);
    let digits = format!("{amount:0>width$}", width = decimals + 1);
    let (whole, part) = digits.split_at(digits.len() - decimals);
    let part = part.trim_end_matches('0');
    if part.is_empty() {
        grouped(whole)
    } else {
        format!("{}.{part}", grouped(whole))
    }
}

/// A hash by its ends.
pub(crate) fn short(hash: B256) -> String {
    word(hash.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes that were undone are no reason to leave the name out.
    #[test]
    fn a_diff_with_writes_says_the_name_that_a_node_resolved() {
        let at = |number| BlockLine {
            number,
            hash: B256::ZERO,
            finalized: true,
            standing: Standing::Checked,
        };
        let found = RangeDiff {
            account: Address::ZERO,
            name: Some("alice.eth".into()),
            after: at(1),
            to: at(2),
            names: Default::default(),
            facts: Vec::new(),
            by: Vec::new(),
            writes: 2,
            restored: 1,
            upgrades: Vec::new(),
            contradictions: Vec::new(),
            source_problem: None,
            since: None,
        };
        let limits = Limits {
            cap: None,
            only: None,
        };
        let lines = range(Chain::Hoodi, &found, limits);
        assert!(lines[0].plain().contains("2 writes"), "{lines:?}");
        assert_eq!(lines[1].plain(), resolved("alice.eth"));
    }

    #[test]
    fn a_scaled_amount_keeps_every_digit() {
        let of = |amount: u128, decimals| scaled(U256::from(amount), decimals);
        assert_eq!(of(6_001_001_215_597, 9), "6,001.001215597");
        assert_eq!(of(1_500_000, 6), "1.5");
        assert_eq!(of(1, 6), "0.000001");
        assert_eq!(of(0, 18), "0");
        assert_eq!(of(1_234, 0), "1,234");
        assert_eq!(of(7, 255).len(), 257);
    }
}
