//! The default text output and its budget.
//!
//! This module owns what a line looks like, the order of lines, what is cut
//! when the answer does not fit, and how text that came from outside is made
//! safe to print. It decides nothing about trust: every grade it prints was
//! set by `ethm-core`.

use std::collections::BTreeMap;

use alloy_primitives::{Address, I256, U256, hex};
use ethm_core::{Class, CrossCheck, Fact, NamedValue, Subject, Verdict};
use ethm_eip8317::{KeyEnc, Root, SlotPath, Step, ValueKind};

use crate::Scope;

/// The default cap on printed characters. An answer here is mostly hex and
/// digits, which a tokenizer splits finely: measured on the stored snapshots,
/// 1,000 characters stays under 400 tokens and 1,100 does not.
pub(crate) const MAX_CHARS: usize = 1_000;
/// The most characters of outside text printed in one place.
const QUOTE_CHARS: usize = 64;
/// How the last line says to get what a cap cut.
const RERUN: &str = "add --all to list them";
/// Dark contracts listed one per line when the answer is capped. The rest
/// are counted in the last line.
const DARK_LINES: usize = 4;

/// Text that did not come from this program: a layout's label, a namespace
/// id, a string read from storage. It is printed inside quotes, with every
/// character that is not printable ASCII escaped, and cut at 64 characters,
/// so it cannot draw on a terminal or pass for a line of output.
pub(crate) fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars().take(QUOTE_CHARS) {
        match character {
            '"' | '\\' => {
                out.push('\\');
                out.push(character);
            }
            ' '..='~' => out.push(character),
            other => out += &format!("\\u{{{:x}}}", other as u32),
        }
    }
    out.push('"');
    if text.chars().count() > QUOTE_CHARS {
        out.push('…');
    }
    out
}

/// A label as a layout wrote it. An identifier is printed bare, anything
/// else quoted.
fn label(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_$".contains(character));
    if plain { text.into() } else { quoted(text) }
}

/// A decimal number with a comma every three digits.
pub(crate) fn grouped(digits: &str) -> String {
    let mut out = String::new();
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn ends(hex: &str) -> String {
    format!("0x{}…{}", &hex[..4], &hex[hex.len() - 4..])
}

pub(crate) fn address(address: Address) -> String {
    ends(&hex::encode(address))
}

/// An unsigned integer: every digit while that stays readable, and its size
/// otherwise. JSON output has the exact value.
fn number(value: U256) -> String {
    let digits = value.to_string();
    if value == U256::MAX {
        "2^256-1".into()
    } else if digits.len() > 30 {
        format!("{}.{}e{}", &digits[..1], &digits[1..4], digits.len() - 1)
    } else {
        grouped(&digits)
    }
}

/// A 32-byte word nobody has typed: a small number in decimal, anything
/// else by its first and last hex digits.
fn word(value: U256) -> String {
    if value >> 128 == U256::ZERO {
        number(value)
    } else if value >> 160 == U256::ZERO {
        ends(&hex::encode(&value.to_be_bytes::<32>()[12..]))
    } else {
        ends(&hex::encode(value.to_be_bytes::<32>()))
    }
}

fn typed(value: &[u8], kind: ValueKind, bits: u16) -> String {
    let number = U256::from_be_slice(value);
    match kind {
        ValueKind::Uint | ValueKind::Length => self::number(number),
        ValueKind::Int => {
            let width = usize::from(bits.clamp(1, 256));
            let negative = number.bit(width - 1);
            let extended = if negative && width < 256 {
                number | (U256::MAX << width)
            } else {
                number
            };
            let signed = I256::from_raw(extended);
            let digits = grouped(&signed.unsigned_abs().to_string());
            if signed.is_negative() {
                format!("-{digits}")
            } else {
                digits
            }
        }
        ValueKind::Address => {
            let mut padded = [0u8; 20];
            let tail = &value[value.len().saturating_sub(20)..];
            padded[20 - tail.len()..].copy_from_slice(tail);
            address(Address::from(padded))
        }
        ValueKind::Bool => (!number.is_zero()).to_string(),
        ValueKind::Bytes if value.len() <= 8 => format!("0x{}", hex::encode(value)),
        ValueKind::Bytes => ends(&hex::encode(value)),
        ValueKind::String => quoted(&String::from_utf8_lossy(value)),
    }
}

fn key(step_key: &[u8], enc: KeyEnc, kind: Option<ValueKind>) -> String {
    match (enc, kind) {
        (KeyEnc::Word, Some(kind)) => typed(step_key, kind, 256),
        (KeyEnc::Word, None) => word(U256::from_be_slice(step_key)),
        (_, Some(ValueKind::String)) => quoted(&String::from_utf8_lossy(step_key)),
        _ if step_key.len() <= 8 => format!("0x{}", hex::encode(step_key)),
        _ => ends(&hex::encode(step_key)),
    }
}

/// A path as text: `slot 9[0x9aae…fc51]`, `erc1967.implementation`,
/// `slot 8[0xa3f5…fd74].items+355,047`.
pub(crate) fn path(path: &SlotPath) -> String {
    let mut out = match path.root() {
        Root::Slot(slot) => format!("slot {}", word(*slot)),
        Root::Erc1967(role) => format!(
            "erc1967.{}",
            ["implementation", "admin", "beacon"]
                .get(usize::from(*role))
                .unwrap_or(&"unknown")
        ),
        Root::Erc7201(id) => format!("erc7201({})", quoted(id)),
        Root::Keccak(id) => format!("keccak({})", quoted(id)),
    };
    for step in path.steps() {
        match step {
            Step::Key {
                key: bytes, enc, ..
            } => out += &format!("[{}]", key(bytes, *enc, None)),
            Step::Deref => out += ".items",
            Step::Add(offset) => out += &format!("+{}", word(*offset)),
        }
    }
    out
}

/// The name a layout gives one value: the entry, its keys from the path,
/// its indices, then the members down to the value.
fn name(fact: &Fact, value: &NamedValue) -> String {
    let Some(naming) = &fact.naming else {
        return String::new();
    };
    let mut labels = value.label.iter();
    let mut out = labels.next().map(|first| label(first)).unwrap_or_default();
    let keys = fact
        .path
        .iter()
        .flat_map(|path| path.steps())
        .filter_map(|step| match step {
            Step::Key { key, enc, .. } => Some((key, *enc)),
            _ => None,
        });
    for (position, (bytes, enc)) in keys.enumerate() {
        out += &format!("[{}]", key(bytes, enc, naming.keys.get(position).copied()));
    }
    for index in &naming.indices {
        out += &format!("[{}]", grouped(&index.to_string()));
    }
    for member in labels {
        out += &format!(".{}", label(member));
    }
    out
}

/// The span of a mask's set bits, lowest first: `160-183`.
fn bit_range(mask: U256) -> String {
    if mask.is_zero() {
        return "none".into();
    }
    format!("{}-{}", mask.trailing_zeros(), 255 - mask.leading_zeros())
}

fn moved(old: Option<String>, new: String) -> String {
    match old {
        Some(old) => format!("{old} → {new}"),
        None => format!("→ {new}"),
    }
}

fn grades(fact: &Fact) -> String {
    let tokens: Vec<&str> = fact
        .tokens()
        .into_iter()
        .map(|token| token.token())
        .collect();
    tokens.join(" ")
}

fn when(scope: &Scope, idx: u32) -> String {
    let transactions = scope.block.transactions.len() as u32;
    match idx {
        0 => "pre".into(),
        idx if idx > transactions => "post".into(),
        idx => format!("tx {}", idx - 1),
    }
}

/// The lines of one storage write: one per value a layout names in it, or
/// one for the whole slot.
fn write_lines(scope: &Scope, fact: &Fact, slot: U256) -> Vec<String> {
    let at = when(scope, fact.at.idx);
    let trust = grades(fact);
    // A name with no grade is a layout's claim that nothing has proven yet,
    // and the mark says so.
    let mark = if fact.class() == Some(Class::Named) {
        ""
    } else {
        "?"
    };
    let mut lines = Vec::new();
    for value in fact.naming.iter().flat_map(|naming| &naming.values) {
        if value.changed == Some(false) {
            continue;
        }
        let show = |bytes: &[u8]| typed(bytes, value.kind, value.bits);
        let invalid = if value.valid {
            ""
        } else {
            " (not a value of its type)"
        };
        lines.push(format!(
            "  {at}  {}{mark}  {}{invalid}  {trust}",
            name(fact, value),
            moved(value.old.as_ref().map(|old| show(old)), show(&value.new)),
        ));
    }
    if lines.is_empty() {
        let place = match &fact.path {
            Some(found) => path(found),
            None => format!("slot {}", word(slot)),
        };
        lines.push(format!(
            "  {at}  {place}  {}  {trust}",
            moved(fact.old.map(word), word(fact.new)),
        ));
    }
    lines
}

fn check_line(scope: &Scope, check: &CrossCheck) -> String {
    let subject = match check.log {
        Some(_) => format!("log {} by", check.event.name()),
        None => format!("write to the {} slot of", check.event.name()),
    };
    format!(
        "{}  {subject} {}  {}",
        when(scope, check.idx),
        address(check.account),
        check.verdict.word()
    )
}

fn share(part: usize, whole: usize) -> String {
    format!(
        "{part} ({}%)",
        (100 * part + whole / 2).checked_div(whole).unwrap_or(0)
    )
}

/// Lines under a cap. A line that does not fit is counted, never dropped in
/// silence.
struct Page {
    out: String,
    room: Option<usize>,
}

impl Page {
    fn fits(&self, lines: &[String]) -> bool {
        let needed: usize = lines.iter().map(|line| line.chars().count() + 1).sum();
        self.room.is_none_or(|room| needed <= room)
    }

    fn push(&mut self, line: &str) {
        // A line with no grade to print ends in its separator.
        let line = line.trim_end();
        if let Some(room) = &mut self.room {
            *room = room.saturating_sub(line.chars().count() + 1);
        }
        self.out += line;
        self.out.push('\n');
    }
}

/// Renders one block or one transaction of it. `cap` is the most characters
/// to print, `None` for everything.
pub(crate) fn diff(scope: &Scope, cap: Option<usize>) -> String {
    let input = &scope.block.input;
    let writes: Vec<(&Fact, U256)> = scope
        .facts()
        .filter_map(|fact| match fact.subject {
            Subject::Storage(slot) => Some((fact, slot)),
            _ => None,
        })
        .collect();
    let count = |class: Class| {
        writes
            .iter()
            .filter(|(fact, _)| fact.class() == Some(class))
            .count()
    };
    let (named, located, dark) = (
        count(Class::Named),
        count(Class::Located),
        count(Class::Dark),
    );

    // 1. The scope and its trust.
    let mut header = format!(
        "{} block {}",
        scope.block.network,
        grouped(&input.number().to_string())
    );
    if let Some(tx) = scope.tx {
        header += &format!(" tx {tx}");
    }
    header += &format!(
        " · {} writes · named {} located {} dark {} · ",
        writes.len(),
        share(named, writes.len()),
        share(located, writes.len()),
        share(dark, writes.len()),
    );
    header += if scope.block.committed() {
        "checked"
    } else {
        "UNVERIFIED: this pre-fork header commits to no Change List, so no value has the chain grade"
    };

    let checks: Vec<&CrossCheck> = scope
        .stream
        .header
        .checks
        .iter()
        .filter(|check| scope.holds(check.idx))
        .collect();
    let mut matched: BTreeMap<&str, usize> = BTreeMap::new();
    for check in checks
        .iter()
        .filter(|check| check.verdict == Verdict::Matched)
    {
        *matched.entry(check.event.name()).or_default() += 1;
    }
    let logs = (!matched.is_empty()).then(|| {
        let parts: Vec<String> = matched
            .iter()
            .map(|(event, count)| format!("{count} {event}"))
            .collect();
        format!("logs  {} matched their writes", parts.join(", "))
    });

    // The last line and the log line are always printed, so their room is
    // taken first. The last line is sized for its longest form.
    let reserve = 120 + RERUN.len() + logs.as_ref().map_or(0, |line| line.chars().count() + 1);
    let mut page = Page {
        out: String::new(),
        room: cap.map(|cap| cap.saturating_sub(header.chars().count() + 1 + reserve)),
    };
    page.push(&header);
    let mut cut_lines = 0usize;
    let mut offer = |page: &mut Page, lines: &[String]| -> bool {
        if page.fits(lines) {
            lines.iter().for_each(|line| page.push(line));
            true
        } else {
            cut_lines += lines.len();
            false
        }
    };

    // 2. What went wrong: a layout a write shows wrong, a log with no write.
    for (_, contradiction) in &scope.stream.contradictions {
        if scope.holds(contradiction.idx) {
            offer(
                &mut page,
                &[format!(
                    "!! {}  {}  layout entry {} contradicted: {} in slot {}, bits {}",
                    when(scope, contradiction.idx),
                    address(contradiction.account),
                    label(&contradiction.entry),
                    contradiction.kind.name(),
                    word(contradiction.slot),
                    bit_range(contradiction.mask),
                )],
            );
        }
    }
    for check in checks
        .iter()
        .filter(|check| check.verdict != Verdict::Matched)
    {
        offer(&mut page, &[format!("!! {}", check_line(scope, check))]);
    }

    // 3. Code changes.
    for fact in scope.facts().filter(|fact| fact.subject == Subject::Code) {
        offer(
            &mut page,
            &[format!(
                "{}  {}  code changed  {}",
                when(scope, fact.at.idx),
                address(fact.account),
                grades(fact)
            )],
        );
    }

    // 4. Dark writes, one line per contract.
    let mut per_account: BTreeMap<Address, Vec<&(&Fact, U256)>> = BTreeMap::new();
    for write in &writes {
        per_account.entry(write.0.account).or_default().push(write);
    }
    let mut dark_accounts: Vec<(Address, usize)> = per_account
        .iter()
        .map(|(account, writes)| {
            let dark = writes
                .iter()
                .filter(|(fact, _)| fact.class() == Some(Class::Dark))
                .count();
            (*account, dark)
        })
        .filter(|(_, dark)| *dark > 0)
        .collect();
    dark_accounts.sort_by_key(|(account, dark)| (usize::MAX - dark, *account));
    let value_grade = if scope.block.committed() {
        "chain dark"
    } else {
        "dark"
    };
    let (mut dark_cut, mut dark_cut_accounts) = (0usize, 0usize);
    for (position, (account, dark)) in dark_accounts.iter().enumerate() {
        let line = format!(
            "dark  {}  {dark} write{}  {value_grade}",
            address(*account),
            if *dark == 1 { "" } else { "s" }
        );
        let listed =
            (cap.is_none() || position < DARK_LINES) && page.fits(std::slice::from_ref(&line));
        if listed {
            page.push(&line);
        } else {
            dark_cut += dark;
            dark_cut_accounts += 1;
        }
    }

    // 5. Each contract's writes: the ones with a proven name first, then the
    //    ones with a place. With no cap, its dark writes too.
    let mut accounts: Vec<(&Address, &Vec<&(&Fact, U256)>)> = per_account.iter().collect();
    accounts.sort_by_key(|(account, writes)| {
        let named = writes
            .iter()
            .any(|(fact, _)| fact.class() == Some(Class::Named));
        let asked = writes.iter().any(|(fact, _)| fact.naming.is_some());
        (!named, !asked, usize::MAX - writes.len(), **account)
    });
    let (mut named_cut, mut located_cut) = (0usize, 0usize);
    for (account, writes) in accounts {
        let mut titled = false;
        for class in [Class::Named, Class::Located, Class::Dark] {
            for (fact, slot) in writes
                .iter()
                .filter(|(fact, _)| fact.class() == Some(class))
            {
                if class == Class::Dark && cap.is_some() {
                    continue;
                }
                let mut lines = write_lines(scope, fact, *slot);
                if !titled {
                    let total = writes.len();
                    lines.insert(
                        0,
                        format!(
                            "{}  {total} write{}",
                            address(*account),
                            if total == 1 { "" } else { "s" }
                        ),
                    );
                }
                if page.fits(&lines) {
                    lines.iter().for_each(|line| page.push(line));
                    titled = true;
                } else {
                    match class {
                        Class::Named => named_cut += 1,
                        Class::Located => located_cut += 1,
                        Class::Dark => {}
                    }
                }
            }
        }
    }

    // 6. Every log check, when nothing is capped.
    if cap.is_none() {
        for check in checks
            .iter()
            .filter(|check| check.verdict == Verdict::Matched)
        {
            page.push(&check_line(scope, check));
        }
    }

    let mut out = page.out;
    if let Some(logs) = logs {
        out += &logs;
        out.push('\n');
    }
    if cut_lines + named_cut + located_cut + dark_cut > 0 {
        let mut parts = Vec::new();
        if cut_lines > 0 {
            parts.push(format!(
                "{cut_lines} contradictions, failed checks or code changes"
            ));
        }
        if named_cut > 0 {
            parts.push(format!("{named_cut} named"));
        }
        if located_cut > 0 {
            parts.push(format!("{located_cut} located"));
        }
        if dark_cut > 0 {
            parts.push(format!("{dark_cut} dark in {dark_cut_accounts} contracts"));
        }
        out += &format!("… not shown: {} · {RERUN}\n", parts.join(", "));
    }
    out
}
