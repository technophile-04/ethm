//! The text of what is not a list of writes: an account, the proof behind a
//! handle, source, and the daemon.

use alloy_primitives::{B256, U256, hex};
use ethm_core::{Coverage, Fact, FactKind, KeyOrigin, json};
use ethm_daemon::{
    BlockLine, Card, Inspected, LayoutLine, LiveValue, SlotCheck, SlotVerdict, SourceAnswer,
    SourceLine, SourcePart, Standing, Status, Thing, Token,
};
use ethm_eip8317::{Contradiction, HashOrder, KeyEnc, SlotPath, Step, ValueKind};
use ethm_registry::LayoutGrade;
use ethm_state::{CodeIdentity, Delegate, HeadTrust, Network, ProxyPattern, SourceMatch};
use serde_json::Value;

use crate::{
    line::{Line, Page, Style},
    scope::Span,
    text::{self, ether, plural, short, standing},
    words::{address, escaped, grades, grouped, label, path, quoted, raw, typed, word},
};

/// How the last line of a card says to get the values a cap cut.
const VALUES: &str = "add --all to list them";

fn at_block(block: BlockLine) -> String {
    format!(" at block {}", grouped(&block.number.to_string()))
}

/// The name of the code an account runs, when its source matches exactly.
/// A name from a partial match could be another contract's.
fn name(source: Option<&SourceLine>) -> Option<String> {
    source
        .filter(|source| source.matched == SourceMatch::Exact && !source.name.is_empty())
        .map(|source| label(&source.name))
}

fn matched(source: &SourceLine) -> &'static str {
    match source.matched {
        SourceMatch::Exact => "exact match",
        SourceMatch::Partial => "partial match, so its names may be another version's",
    }
}

/// The code an account runs, on one line.
fn code(network: Network, identity: &CodeIdentity, proxy: Option<&SourceLine>) -> Line {
    let line = Line::from("code    ");
    let own = |line: Line| {
        let name = name(proxy)
            .map(|name| format!("{name} "))
            .unwrap_or_default();
        line.text(format!(" · proxy {name}{}", short(identity.code_hash)))
    };
    match identity.delegate {
        Delegate::None => line.text(short(identity.code_hash)),
        Delegate::To(target) => {
            let line = line.text(format!("{} → ", target.pattern.name())).account(
                network,
                target.address,
                true,
            );
            let line = line.text(format!("  {}", short(target.code_hash)));
            // A key's account and a minimal proxy have no code of their own
            // to speak of.
            match target.pattern {
                ProxyPattern::Delegation | ProxyPattern::Minimal => line,
                _ => own(line),
            }
        }
        Delegate::Unresolved { pattern, ask } => own(line
            .text(format!("{} → unknown: ", pattern.name()))
            .account(network, ask, true)
            .text(" names it, and nothing proven says what it answers")),
    }
}

fn layout(layout: Option<&LayoutLine>, source: bool) -> String {
    let grade = match layout.map(|layout| layout.grade) {
        Some(LayoutGrade::Build) => "the compiler's own for this code",
        Some(LayoutGrade::PartialSource) => "from a partial match, so no name has a grade",
        Some(LayoutGrade::Getter) => "from public getters, so it has their slots alone",
        Some(LayoutGrade::Tested) => "it agrees with every live write that was seen",
        Some(LayoutGrade::Unvouched) => {
            "from a registry with no root given, so no name has a grade"
        }
        Some(LayoutGrade::Given) => "given with --layout",
        None if source => return "layout  none: the compiler gave none this build can read".into(),
        None => return "layout  none: nothing describes this code, so its writes stay dark".into(),
    };
    let id = layout.map(|layout| short(layout.id)).unwrap_or_default();
    format!("layout  {id} · {grade}")
}

fn value(value: &LiveValue, bytes: &[u8]) -> String {
    let shown = if value.valid {
        typed(bytes, value.kind, value.bits)
    } else {
        format!("{} (not a value of its type)", raw(bytes))
    };
    match &value.enum_name {
        Some(name) if value.valid => format!("{shown} ({})", label(name)),
        _ => shown,
    }
}

pub(crate) fn value_name(value: &LiveValue) -> String {
    let labels: Vec<String> = value.label.iter().map(|part| label(part)).collect();
    labels.join(".")
}

/// The decimals of a value that is the supply of a token. It is printed in
/// whole tokens. The slot has the integer, and `--json` gives that.
fn supply(value: &LiveValue, token: Option<&Token>) -> Option<u8> {
    let unsigned = value.valid && value.kind == ValueKind::Uint;
    token
        .filter(|token| unsigned && token.decimals > 0 && token.supply == Some(value.place()))
        .map(|token| token.decimals)
}

fn value_line(value: &LiveValue, checked: bool, token: Option<&Token>) -> Line {
    let decimals = supply(value, token);
    let shown = |bytes: &[u8]| match decimals {
        Some(decimals) => text::scaled(U256::from_be_slice(bytes), decimals),
        None => self::value(value, bytes),
    };
    let unit = decimals
        .map(|decimals| format!(" at {}", plural(decimals.into(), "decimal")))
        .unwrap_or_default();
    let mark = if value.grades.is_empty() { "?" } else { "" };
    let before = value
        .old
        .as_ref()
        .map(|old| format!("{} → ", shown(old)))
        .unwrap_or_default();
    let grade: Vec<&str> = checked
        .then_some("chain")
        .into_iter()
        .chain(json::name_grades(value.grades))
        .collect();
    Line::from(format!(
        "  {}{mark}  {before}{}{unit}  ",
        value_name(value),
        shown(&value.value)
    ))
    .styled(Style::Faint, grade.join(" "))
}

/// One `--check-slot`, and whether it holds.
pub(crate) fn slot_check(check: &SlotCheck) -> String {
    let (slot, name) = (word(check.slot), label(&check.expected));
    match &check.verdict {
        SlotVerdict::Match => format!("slot {slot} is {name}: matches the deployed layout"),
        SlotVerdict::Contradicted => format!(
            "slot {slot} is {name} in the layout, and what the contract holds there shows that wrong"
        ),
        SlotVerdict::NoLayout => {
            format!("slot {slot} is {name}: cannot tell, nothing describes the deployed code")
        }
        SlotVerdict::Mismatch { found, actual } => {
            let found = match found.split_first() {
                None => "nothing".into(),
                Some((first, rest)) => {
                    let first: Vec<String> = first.split('.').map(label).collect();
                    let more = match rest.len() {
                        0 => String::new(),
                        more => format!(" and {more} more"),
                    };
                    first.join(".") + &more
                }
            };
            let actual = match actual {
                Some(actual) => format!("{name} is at slot {}", word(*actual)),
                None => format!("no entry is called {name}"),
            };
            format!(
                "slot {slot} is not {name}: the deployed layout has {found} there, and {actual}"
            )
        }
    }
}

/// Renders the daemon's answer to `show` for an account.
pub(crate) fn card(network: Network, card: &Card, cap: Option<usize>) -> Vec<Line> {
    // Every value here is proven against the header's state root, which a
    // header from before the fork has too.
    let checked = card.block.standing != Standing::UntrustedHeader;
    let mut header = Line::new()
        .styled(Style::Strong, network.name())
        .text(" ")
        .account(network, card.account, true);
    if let Some(name) = name(card.source.as_ref()) {
        header = header.styled(Style::Strong, format!(" {name}"));
    }
    header = header
        .text(at_block(card.block))
        .text(" · ")
        .then(standing(card.block))
        .then(text::since(card.since));
    let news = !card.values.is_empty() || !card.upgrades.is_empty() || card.ran_before.is_some();
    let compared = card.since.is_some_and(|since| since.block.is_some());
    if compared && !news && card.slot_checks.is_empty() && card.contradictions.is_empty() {
        let same = format!(
            " · nothing changed in {}",
            plural(card.unchanged as u64, "value")
        );
        return vec![header.text(same)];
    }

    let mut page = Page::new(cap);
    page.push(header);
    // What the command was asked for, and what is wrong, are always printed.
    if let Some(name) = &card.name {
        page.push(format!(
            "name    {} · resolved by the node, not checked",
            label_of_name(name)
        ));
    }
    for check in &card.slot_checks {
        let text = slot_check(check);
        page.push(match check.verdict {
            SlotVerdict::Match => Line::from(text),
            _ => Line::new().styled(Style::Bad, format!("!! {text}")),
        });
    }
    if !card.identity.has_code() {
        page.push(format!("code    none · balance {}", ether(card.balance)));
        return page.lines;
    }
    for found in &card.upgrades {
        page.push(text::upgrade(network, found, true, false));
    }
    if let Some((block, before)) = card.ran_before
        && card.upgrades.is_empty()
    {
        page.push(Line::new().styled(
            Style::Bad,
            format!(
                "!! runs other code than at this session's last look, block {}: {} then",
                grouped(&block.to_string()),
                short(before)
            ),
        ));
    }
    for (_, found) in &card.contradictions {
        page.push(Line::new().styled(Style::Bad, format!("!! {}", text::wrong_entry(found))));
    }
    if !compared {
        page.push(code(network, &card.identity, card.proxy_source.as_ref()));
        page.push(match &card.source {
            Some(source) => {
                let name = match source.name.as_str() {
                    "" => "no name".into(),
                    name => label(name),
                };
                format!(
                    "source  {name} · {} · {}",
                    matched(source),
                    label_of_name(&source.compiler)
                )
            }
            None => "source  no verified source for the code it runs".into(),
        });
        page.push(layout(card.layout.as_ref(), card.source.is_some()));
    }
    if let Some(token) = &card.token
        && !compared
    {
        let symbol = match &token.symbol {
            Some(symbol) => format!("calls itself {} · ", quoted(symbol)),
            None => String::new(),
        };
        let grade = if token.checked { "view chain" } else { "view" };
        page.push(
            Line::from(format!(
                "token   {symbol}{}  ",
                plural(token.decimals.into(), "decimal")
            ))
            .styled(Style::Faint, grade),
        );
    }
    if let Some(version) = &card.version
        && !compared
    {
        let grade = if version.checked {
            "view chain"
        } else {
            "view"
        };
        page.push(
            Line::from(format!("version {}  ", said(&version.text))).styled(Style::Faint, grade),
        );
    }
    if let Some(recent) = card.recent
        && !compared
    {
        let coverage = Coverage {
            writes: recent.writes,
            named: recent.named,
            located: recent.located,
            dark: recent.dark,
        };
        let blocks = plural(recent.to - recent.from + 1, "block");
        let counts = match recent.writes {
            0 => "no writes".into(),
            _ => text::counts(coverage),
        };
        page.push(format!("recent  last {blocks}: {counts}"));
    }
    if let Some(problem) = &card.recent_problem
        && !compared
    {
        let problem: String = escaped(problem).chars().take(160).collect();
        page.push(Line::from("recent  not known: ").styled(Style::Warn, problem));
    }
    if card.balance != U256::ZERO && !compared {
        page.push(format!("balance {}", ether(card.balance)));
    }
    for note in text::notes(0, card.source_problem.as_deref()) {
        page.push(note);
    }

    // The values, as many as fit.
    if !card.values.is_empty() {
        let title = if compared { "changed" } else { "values" };
        page.push(title);
        page.room = page.room.map(|room| room.saturating_sub(70));
        let mut cut = 0u64;
        for value in &card.values {
            if !page.offer(vec![value_line(value, checked, card.token.as_ref())]) {
                cut += 1;
            }
        }
        if cut > 0 {
            page.push(Line::new().styled(
                Style::Faint,
                format!("… not shown: {} · {VALUES}", plural(cut, "value")),
            ));
        }
    }
    page.lines
}

/// Text a contract gives for a short word, such as `5.1.0`. An author can put
/// a page there.
fn said(text: &str) -> String {
    const MOST: usize = 40;
    let cut: String = text.chars().take(MOST).collect();
    let more = if cut.len() < text.len() { "…" } else { "" };
    label_of_name(&cut) + more
}

/// A name with dots in it, such as an ENS name or a compiler version, or a
/// whole hash.
fn label_of_name(name: &str) -> String {
    let plain = name.len() <= 66
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_+".contains(&byte));
    if plain { name.into() } else { quoted(name) }
}

fn whole(value: U256) -> String {
    B256::from(value).to_string()
}

/// The path of a slot, one hash or sum at a time, with every input whole. A
/// reader can do each step again with any keccak256.
fn proof(place: &SlotPath, slot: U256) -> Vec<Line> {
    let mut at = place.root().eval();
    let mut lines = vec![Line::from(format!(
        "  start       {} = {}",
        path(&SlotPath::at(place.root().clone())),
        whole(at)
    ))];
    for step in place.steps() {
        let base = whole(at);
        let next = step.apply(at);
        let how = match step {
            Step::Key { key, enc, order } => {
                let key = match enc {
                    KeyEnc::Word | KeyEnc::Raw => hex::encode_prefixed(key),
                    KeyEnc::Hashed => format!("keccak256({})", hex::encode_prefixed(key)),
                };
                let (first, second) = match order {
                    HashOrder::KeySlot => (key, base),
                    HashOrder::SlotKey => (base, key),
                };
                format!("  keccak256   {first}\n            . {second}")
            }
            Step::Deref => format!("  keccak256   {base}"),
            Step::Add(offset) => format!("  add         {offset}"),
        };
        lines.extend(how.lines().map(Line::from));
        lines.push(format!("            = {}", whole(next)).into());
        at = next;
    }
    lines.push(if at == slot {
        "  that is the slot written, so the place is proven".into()
    } else {
        Line::new().styled(Style::Bad, "  !! that is not the slot written")
    });
    lines
}

fn ran(network: Network, identity: &CodeIdentity) -> Vec<Line> {
    let mut lines = vec![Line::from(format!("code        {}", identity.code_hash))];
    match identity.delegate {
        Delegate::None => {}
        Delegate::To(target) => {
            lines.push(
                Line::from(format!("runs        {:#x}", target.address))
                    .handle(Thing::Account(target.address))
                    .text(format!(", found by {}", target.pattern.name())),
            );
            lines.push(format!("its code    {}", target.code_hash).into());
        }
        Delegate::Unresolved { pattern, ask } => lines.push(
            Line::from(format!("runs        unknown: {} asks ", pattern.name()))
                .account(network, ask, true),
        ),
    }
    lines
}

fn block_of(network: Network, block: BlockLine) -> Line {
    Line::from(format!(
        "{} block {} {} · ",
        network.name(),
        grouped(&block.number.to_string()),
        block.hash
    ))
    .then(standing(block))
}

/// The evidence of a layout, from its envelope file.
fn evidence(envelope: &[u8]) -> Vec<Line> {
    let Ok(envelope) = serde_json::from_slice::<Value>(envelope) else {
        return Vec::new();
    };
    let text = |value: &Value| value.as_str().map(label_of_name).unwrap_or_default();
    let mut lines = Vec::new();
    if envelope["build"].is_object() {
        lines.push(
            format!(
                "evidence    build: source from {}, {} match for code {}",
                text(&envelope["build"]["source"]),
                text(&envelope["build"]["match"]),
                text(&envelope["code_hash"]),
            )
            .into(),
        );
    }
    if let Some(live) = envelope["live"].as_object() {
        lines.push(
            format!(
                "evidence    live: {} writes seen, {} contradictions",
                live["writes"], live["contradictions"]
            )
            .into(),
        );
    }
    lines
}

/// What a block shows wrong about the layouts it was read with.
fn wrong(all: &[(B256, Contradiction)]) -> Vec<Part> {
    let span = Span::Range(&[]);
    all.iter()
        .map(|(_, found)| {
            let text = format!("!! {}", text::contradiction(span, found));
            part("contradictions", 0, Line::new().styled(Style::Bad, text))
        })
        .collect()
}

/// Some lines of an answer that are printed together or not at all.
struct Part {
    /// What they are about, for the line that says what was left out.
    name: &'static str,
    /// Which parts take the room first: those of 0, then of 1, and so on.
    rank: u8,
    lines: Vec<Line>,
}

fn part(name: &'static str, rank: u8, line: impl Into<Line>) -> Part {
    let lines = vec![line.into()];
    Part { name, rank, lines }
}

/// The parts that fit, in the order they are given, and a last line that names
/// the others.
fn fitting(parts: &[Part], cap: Option<usize>) -> Vec<Line> {
    let fits = |lines: &[Line]| Page::new(cap).fits(lines);
    let mut reserved = 0;
    loop {
        let (mut lines, cut) = chosen(parts, cap, reserved);
        if cut.is_empty() {
            return lines;
        }
        // How long the last line is depends on what is left out for it.
        let names = not_shown(&cut.join(", "));
        let needed = names.width() + 1;
        lines.push(names);
        if fits(&lines) {
            return lines;
        }
        if needed <= reserved {
            // The first line leaves no room for the names.
            lines.pop();
            lines.push(not_shown(&plural(cut.len() as u64, "part")));
            return lines;
        }
        reserved = needed;
    }
}

/// The lines of the parts that fit when `reserved` characters are kept free,
/// and the names of the others.
fn chosen(parts: &[Part], cap: Option<usize>, reserved: usize) -> (Vec<Line>, Vec<&'static str>) {
    let mut page = Page::new(cap.map(|cap| cap.saturating_sub(reserved)));
    let mut order: Vec<usize> = (0..parts.len()).collect();
    order.sort_by_key(|at| parts[*at].rank);
    let mut fits = vec![true; parts.len()];
    for at in order {
        let lines = parts[at].lines.clone();
        // The first line says what the answer is about.
        if at == 0 {
            lines.into_iter().for_each(|line| page.push(line));
        } else {
            fits[at] = page.offer(lines);
        }
    }
    let mut lines = Vec::new();
    let mut cut = Vec::new();
    for (part, fits) in parts.iter().zip(fits) {
        if fits {
            lines.extend(part.lines.clone());
        } else if !cut.contains(&part.name) {
            cut.push(part.name);
        }
    }
    (lines, cut)
}

/// The line that says what was left out.
fn not_shown(what: &str) -> Line {
    let text = format!("… not shown: {what} · {}", text::RERUN);
    Line::new().styled(Style::Faint, text)
}

/// Renders the daemon's answer to `inspect`. No hash in it is shortened: a
/// reader is here to check. What does not fit is left out whole, and the way
/// from a key to the slot goes before what can be read elsewhere.
pub(crate) fn inspected(
    network: Network,
    handle: &str,
    found: &Inspected,
    cap: Option<usize>,
) -> Vec<Line> {
    let header = |block: &BlockLine| {
        let handle = Line::new().styled(Style::Strong, handle).text(" · ");
        part("block", 0, handle.then(block_of(network, *block)))
    };
    let mut parts = Vec::new();
    match found {
        Inspected::Write {
            block,
            transaction,
            fact,
            identity,
            evidence: envelope,
            contradictions,
        } => {
            parts.push(header(block));
            parts.extend(wrong(contradictions));
            let account = Line::from(format!("account     {:#x}", fact.account))
                .handle(Thing::Account(fact.account));
            let by = match transaction {
                Some(hash) => Line::from(format!("written by  tx {} {hash}", fact.at.idx - 1))
                    .handle(Thing::Transaction(*hash)),
                None if fact.at.idx == 0 => {
                    "written by  the block itself, before its first transaction".into()
                }
                None => "written by  the block itself, after its last transaction".into(),
            };
            parts.extend([
                part("fact_id", 4, format!("fact_id     {}", fact.id())),
                part("account", 0, account),
                part("written by", 1, by),
            ]);
            parts.extend(write(fact));
            parts.push(Part {
                name: "code",
                rank: 2,
                lines: match identity {
                    Some(identity) => ran(network, identity),
                    None => {
                        vec!["code        not known: the node does not serve the state then".into()]
                    }
                },
            });
            if let Some(envelope) = envelope {
                parts.push(Part {
                    name: "evidence",
                    rank: 4,
                    lines: evidence(envelope),
                });
            }
        }
        Inspected::Account {
            block,
            identity,
            source,
            layout,
        } => {
            let source = match source {
                Some(source) => format!(
                    "source      {} · {} · {}",
                    label_of_name(&source.name),
                    matched(source),
                    label_of_name(&source.compiler)
                ),
                None => "source      none verified".into(),
            };
            parts.extend([
                header(block),
                part("account", 0, format!("account     {:#x}", identity.account)),
                Part {
                    name: "code",
                    rank: 0,
                    lines: ran(network, identity),
                },
                part("source", 0, source),
            ]);
            if let Some(layout) = layout {
                parts.push(part("layout", 1, format!("layout      {}", layout.id)));
            }
        }
        Inspected::Transaction {
            block,
            hash,
            index,
            to,
            input,
            logs,
            coverage,
            contradictions,
            unread,
            source_problem,
        } => {
            let to = match to {
                Some(to) => Line::from(format!("to          {to:#x}")).handle(Thing::Account(*to)),
                None => "to          nobody: it creates a contract".into(),
            };
            parts.push(header(block));
            parts.extend(wrong(contradictions));
            let size = plural(input.len() as u64, "byte");
            parts.extend([
                part("hash", 0, format!("transaction {hash}, index {index}")),
                part("to", 0, to),
                part(
                    "calldata",
                    1,
                    format!("calldata    {size}: {}", hex::encode_prefixed(input)),
                ),
                part("logs", 0, format!("logs        {logs}")),
                part(
                    "writes",
                    0,
                    format!("writes      {}", text::counts(*coverage)),
                ),
            ]);
            let notes = text::notes(unread.len(), source_problem.as_deref());
            parts.extend(notes.into_iter().map(|note| part("notes", 0, note)));
        }
    }
    fitting(&parts, cap)
}

/// The value, the place and the name of one write, each with its grade.
fn write(fact: &Fact) -> Vec<Part> {
    let mut parts = vec![part("grades", 0, format!("grades      {}", grades(fact)))];
    let naming = match &fact.kind {
        FactKind::Storage(storage) => storage.naming.as_ref(),
        _ => None,
    };
    // The value of a name says the same, in fewer characters.
    let rank = if naming.is_some() { 3 } else { 0 };
    let old = fact.old.map_or("not known".into(), whole);
    parts.push(part("old", rank, format!("old         {old}")));
    parts.push(part(
        "new",
        rank,
        format!("new         {}", whole(fact.new)),
    ));
    let FactKind::Storage(storage) = &fact.kind else {
        return parts;
    };
    parts.push(part(
        "slot",
        0,
        format!("slot        {}", whole(storage.slot)),
    ));
    if let Some(naming) = naming {
        for (position, value) in naming.values.iter().enumerate() {
            let end = u32::from(value.lo) + u32::from(value.bits) - 1;
            let line = format!(
                "value       {} = {} · bits {}-{end}",
                crate::words::name(storage, position),
                crate::words::shown(value, &value.new),
                value.lo,
            );
            parts.push(part("value", 1, line));
        }
        parts.push(part(
            "layout",
            3,
            format!("layout      {}", naming.layout.0),
        ));
    }
    let place = match &storage.path {
        Some(place) if place.has_hash_step() => {
            let mut lines = vec![format!("place       {}", path(place)).into()];
            lines.extend(proof(place, storage.slot));
            lines
        }
        Some(place) => vec![
            format!(
                "place       {}: a fixed slot, with no hash to check",
                path(place)
            )
            .into(),
        ],
        None => vec![
            "place       not found: no key in this block's data hashes to it, so the write is dark"
                .into(),
        ],
    };
    parts.push(Part {
        name: "place",
        rank: 0,
        lines: place,
    });
    let keys = match storage.key_origin {
        KeyOrigin::Committed => {
            "keys        found in this block's calldata, logs or values, which the header commits to"
        }
        KeyOrigin::Supplied => "keys        supplied by a hint; the hash above checks them",
        KeyOrigin::None => return parts,
    };
    parts.push(part("keys", 2, keys));
    parts
}

/// The signature of one ABI item.
fn signature(item: &Value) -> Option<String> {
    let kind = item["type"].as_str()?;
    if !["function", "event", "error"].contains(&kind) {
        return None;
    }
    let types = |list: &Value| -> String {
        let types: Vec<String> = list
            .as_array()
            .into_iter()
            .flatten()
            .map(|input| {
                let ty = input["type"].as_str().unwrap_or("?");
                let plain = ty
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"[]".contains(&byte));
                if plain && ty.len() <= 40 {
                    ty.into()
                } else {
                    quoted(ty)
                }
            })
            .collect();
        types.join(",")
    };
    let name = label(item["name"].as_str()?);
    let returns = types(&item["outputs"]);
    let returns = if returns.is_empty() {
        String::new()
    } else {
        format!(" → {returns}")
    };
    let mutability = match item["stateMutability"].as_str() {
        Some("view" | "pure") => " view",
        Some("payable") => " payable",
        _ => "",
    };
    Some(format!(
        "  {kind} {name}({}){returns}{mutability}",
        types(&item["inputs"])
    ))
}

/// Text of a file, one line at a time. A tab stays readable, and everything
/// else that is not printable ASCII is escaped.
fn file_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| {
            let mut out = String::new();
            for character in line.chars() {
                match character {
                    '\t' => out += "    ",
                    ' '..='~' => out.push(character),
                    other => out += &format!("\\u{{{:x}}}", other as u32),
                }
            }
            out
        })
        .collect()
}

/// The first and the last line to give of a file with `all` lines.
pub(crate) fn part_of(lines: Option<(usize, usize)>, all: usize) -> (usize, usize) {
    let (from, to) = lines.unwrap_or((1, all));
    (from.max(1), to.min(all))
}

/// Renders the daemon's answer to `source`. `lines` are the first and the
/// last line of a file to print.
pub(crate) fn source(
    network: Network,
    answer: &SourceAnswer,
    cap: Option<usize>,
    lines: Option<(usize, usize)>,
) -> Vec<Line> {
    let (address, code_hash) = answer
        .identity
        .running()
        .unwrap_or((answer.identity.account, answer.identity.code_hash));
    let mut header = Line::new()
        .styled(Style::Strong, network.name())
        .text(" ")
        .account(network, answer.identity.account, true);
    if address != answer.identity.account {
        header = header.text(" runs ").account(network, address, true);
    }
    header = header
        .text(at_block(answer.block))
        .text(format!(" · code {}", short(code_hash)));
    if let Some(block) = answer.unchanged_since {
        let block = grouped(&block.to_string());
        return vec![header.text(format!(" · the same code as at block {block}"))];
    }
    header = header
        .text(format!(
            " · {} · {} · ",
            label_of_name(&answer.source.name),
            matched(&answer.source)
        ))
        .then(standing(answer.block))
        .then(text::since(answer.since));

    let mut page = Page::new(cap);
    page.push(header);
    let (all, more, first): (Vec<String>, &str, usize) = match &answer.part {
        SourcePart::Files(files) => {
            page.push(format!(
                "{} · compiled with {}",
                plural(files.len() as u64, "file"),
                label_of_name(&answer.source.compiler)
            ));
            let lines = files
                .iter()
                .map(|(path, size)| format!("  {}  {size} bytes", file_path(path)));
            (lines.collect(), "file", 1)
        }
        SourcePart::File { path, text } => {
            let all = file_lines(text);
            let (from, to) = part_of(lines, all.len());
            page.push(format!(
                "{} · lines {from}-{to} of {}",
                file_path(path),
                all.len()
            ));
            // The author can write a line that looks like one of ours, and
            // none of ours starts like this.
            let shown = all.get(from - 1..to).unwrap_or_default();
            let shown = shown.iter().map(|line| format!("| {line}")).collect();
            (shown, "line", from)
        }
        SourcePart::Abi(abi) => {
            let items = abi.as_array().into_iter().flatten();
            (items.filter_map(signature).collect(), "item", 1)
        }
        SourcePart::Layout(layout) => {
            let entries = layout["storage"].as_array().into_iter().flatten();
            let line = |entry: &Value| {
                let slot = entry["slot"].as_str().map(label_of_name);
                format!(
                    "  slot {} +{}  {}  {}",
                    slot.unwrap_or_else(|| "derived".into()),
                    entry["offset"].as_u64().unwrap_or(0),
                    label(entry["label"].as_str().unwrap_or("")),
                    file_path(entry["type"].as_str().unwrap_or("")),
                )
            };
            page.push("slot, byte offset, name, type · --json gives the EIP-8317 file");
            (entries.map(line).collect(), "entry", 1)
        }
    };
    page.room = page.room.map(|room| room.saturating_sub(90));
    let mut shown = 0;
    for line in &all {
        if !page.offer(vec![Line::from(line.as_str())]) {
            break;
        }
        shown += 1;
    }
    if shown < all.len() {
        let left = all.len() - shown;
        let hint = if more == "line" {
            let next = first + shown;
            format!("--lines {next}-{} for the next, or --all", next + 40)
        } else {
            text::RERUN.into()
        };
        let what = if more == "entry" && left != 1 {
            format!("{left} entries")
        } else {
            plural(left as u64, more)
        };
        page.push(Line::new().styled(Style::Faint, format!("… not shown: {what} · {hint}")));
    }
    page.lines
}

/// A path or a type name: printed bare when it is made of what those are
/// made of.
fn file_path(path: &str) -> String {
    let plain = !path.is_empty()
        && path.len() <= 100
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-@+$()[], ".contains(&byte));
    if plain { path.into() } else { quoted(path) }
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h{}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// Renders the daemon's answer to `daemon status`.
pub(crate) fn status(status: &Status) -> Vec<Line> {
    let idle = match status.idle_ms {
        0 => "never stops by itself".into(),
        idle => format!("stops after {} idle", duration(idle / 1000)),
    };
    let mut lines = vec![
        Line::new()
            .styled(Style::Strong, "daemon running")
            .text(format!(
                " · pid {} · up {} · protocol {} · build {} · {idle}",
                status.pid,
                duration(status.uptime),
                status.protocol,
                escaped(&status.build)
            )),
    ];
    if status.sessions.is_empty() {
        lines.push("sessions  none".into());
    }
    for session in &status.sessions {
        lines.push(
            format!(
                "session   {}  {}",
                label_of_name(&session.name),
                plural(session.handles as u64, "handle")
            )
            .into(),
        );
    }
    if status.networks.is_empty() {
        lines.push("networks  none read yet".into());
    }
    for network in &status.networks {
        lines.push(
            format!(
                "network   {}  from {} · {} KB kept",
                network.network.name(),
                escaped(&network.backend),
                network.store / 1024
            )
            .into(),
        );
        lines.push(match &network.head {
            Ok(head) => Line::from(format!(
                "  head    {} {} · ",
                grouped(&head.number.to_string()),
                short(head.hash)
            ))
            .then(standing(*head)),
            Err(problem) => Line::from("  head    ").styled(Style::Bad, escaped(problem)),
        });
        lines.push(match &network.trust {
            HeadTrust::Unchecked => "  trust   none: headers are what the node says".into(),
            HeadTrust::Recorded => "  trust   the recording's own HEAD file".into(),
            HeadTrust::SyncCommittee { checkpoint, slot } => format!(
                "  trust   sync committee, signed to slot {} · started from {}",
                grouped(&slot.to_string()),
                escaped(checkpoint)
            )
            .into(),
        });
        if let Some(problem) = &network.problem {
            lines.push(Line::from("  problem ").styled(Style::Bad, escaped(problem)));
        }
    }
    for registry in &status.registries {
        let line = Line::from(format!("layouts   {} · ", escaped(&registry.name)));
        lines.push(match &registry.snapshot {
            Ok(id) => line.text(format!(
                "registry snapshot {} {}",
                grouped(&id.number.to_string()),
                short(id.id)
            )),
            Err(problem) => line.styled(Style::Bad, escaped(problem)),
        });
        if !registry.vouched {
            lines.push(
                "  no root given, so none of its names has a grade and its proxy rules are not used: add --registry-root"
                    .into(),
            );
        }
    }
    lines
}

/// An account as an error message names it.
pub(crate) fn named(card: &Card) -> String {
    address(card.account)
}

#[cfg(test)]
mod tests {
    use ethm_daemon::ValuePlace;
    use ethm_eip8317::NameGrades;

    use super::*;

    #[test]
    fn only_the_supply_itself_is_in_whole_tokens() {
        let amount = |value: u128| value.to_be_bytes().into();
        let mut value = LiveValue {
            slot: U256::from(2),
            label: vec!["_totalSupply".into()],
            kind: ValueKind::Uint,
            lo: 0,
            bits: 128,
            value: amount(2_500),
            old: Some(amount(1_500)),
            valid: true,
            enum_name: None,
            grades: NameGrades::default(),
        };
        let token = Token {
            decimals: 3,
            symbol: None,
            supply: Some(value.place()),
            checked: true,
        };
        let line = |value: &LiveValue| {
            let line = value_line(value, true, Some(&token));
            crate::line::write(&[line], &[], false)
        };
        // The unit is said once, for both amounts.
        assert_eq!(
            line(&value),
            "  _totalSupply?  1.5 → 2.5 at 3 decimals  chain\n"
        );

        // Another width or place is another value.
        let place = value.place();
        for other in [
            ValuePlace { bits: 256, ..place },
            ValuePlace { lo: 128, ..place },
            ValuePlace {
                slot: U256::from(3),
                ..place
            },
        ] {
            (value.slot, value.lo, value.bits) = (other.slot, other.lo, other.bits);
            let text = line(&value);
            assert!(text.contains("1,500 → 2,500  "), "{other:?}: {text}");
        }
    }
}
