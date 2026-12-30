//! The default text output and its budget.
//!
//! This module owns what a line looks like, the order of lines, what is cut
//! when the answer does not fit, and how text that came from outside is made
//! safe to print. It decides nothing about trust: every grade it prints was
//! set by `ethm-core`.

use std::collections::BTreeMap;

use alloy_primitives::{Address, I256, U256, hex};
use ethm_core::{
    AssignError, Class, CrossCheck, Fact, FactKind, KeyOrigin, StorageFact, TrustGrade, Verdict,
};
use ethm_eip8317::{
    Contradiction, EnvelopeError, KeyEnc, LayoutError, NamedValue, Root, SlotPath, Step, ValueKind,
};

use crate::Scope;

/// The default cap on printed characters. An answer here is mostly hex and
/// digits, which a tokenizer splits finely: measured on the stored snapshots,
/// 1,000 characters stays under 400 tokens and 1,100 does not.
pub(crate) const MAX_CHARS: usize = 1_000;
/// The most characters of outside text printed in one place.
const QUOTE_CHARS: usize = 64;
/// The most characters of one error message.
const MESSAGE_CHARS: usize = 400;
/// The mark of text that was cut.
const CUT: char = '…';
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
        out.push(CUT);
    }
    out
}

/// A whole message made safe to print on one line: every character that is
/// not printable ASCII is escaped, and the message is cut at 400 characters.
///
/// Every error message goes through this once, where a failure is made. A
/// message is built from file names, parser errors and pieces of files, and
/// any of them may hold bytes an outsider chose. The pieces known to be
/// outside text are also [`quoted`], which this leaves as it is.
pub(crate) fn escaped(text: &str) -> String {
    let mut out = String::new();
    for character in text.chars().take(MESSAGE_CHARS) {
        match character {
            ' '..='~' | CUT => out.push(character),
            other => out += &format!("\\u{{{:x}}}", other as u32),
        }
    }
    if text.chars().count() > MESSAGE_CHARS {
        out.push(CUT);
    }
    out
}

/// A label as a layout wrote it. A short identifier is printed bare,
/// anything else quoted, so a label of any length is cut like other outside
/// text.
fn label(text: &str) -> String {
    let plain = !text.is_empty()
        && text.len() <= QUOTE_CHARS
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_$".contains(character));
    if plain { text.into() } else { quoted(text) }
}

/// What a JSON parser said, with every name it puts between backticks quoted.
/// Such a name may be a member of the file.
fn parser_error(problem: &str) -> String {
    problem
        .split('`')
        .enumerate()
        .map(|(position, piece)| match position % 2 {
            0 => piece.into(),
            _ => quoted(piece),
        })
        .collect()
}

/// Why a Layout File was refused. The labels and type names in it are the
/// file's own text.
pub(crate) fn layout_error(error: &LayoutError) -> String {
    match error {
        LayoutError::Json(problem) => {
            format!("not an EIP-8317 file: {}", parser_error(problem))
        }
        LayoutError::MemberTwice(name) => format!(
            "not an EIP-8317 file: member {} is given twice",
            quoted(name)
        ),
        LayoutError::Compiler(problem) => format!("compiler: {problem}"),
        LayoutError::Context(problem) => format!("context: {problem}"),
        LayoutError::Type { name, problem } => format!("type {}: {problem}", quoted(name)),
        LayoutError::Entry { label, problem } => format!("entry {}: {problem}", quoted(label)),
        LayoutError::Overlap {
            first,
            second,
            slot,
        } => format!(
            "entries {} and {} both cover slot {slot}",
            quoted(first),
            quoted(second)
        ),
    }
}

/// Why an envelope was refused.
pub(crate) fn envelope_error(error: &EnvelopeError) -> String {
    match error {
        EnvelopeError::DerivedEntry(entry) => format!(
            "entry {} has a baseSlotDerivation, so no compiler emitted it: list it under build.hand_written",
            quoted(entry)
        ),
        EnvelopeError::Json(problem) => {
            format!("not a layout envelope: {}", parser_error(problem))
        }
        EnvelopeError::OtherLayout { .. } => error.to_string(),
    }
}

/// Why a layout was not assigned to an account.
pub(crate) fn assign_error(error: &AssignError) -> String {
    match error {
        AssignError::Envelope(envelope) => envelope_error(envelope),
        AssignError::EnvelopeTwice(_) => error.to_string(),
    }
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

/// Bytes as the hex they are: all of it when short, its ends otherwise.
fn raw(value: &[u8]) -> String {
    if value.len() <= 8 {
        format!("0x{}", hex::encode(value))
    } else {
        ends(&hex::encode(value))
    }
}

/// A two's complement integer of `bits` bits, read from big-endian bytes.
pub(crate) fn signed(value: &[u8], bits: u16) -> I256 {
    let number = U256::from_be_slice(value);
    let width = usize::from(bits.clamp(1, 256));
    let negative = number.bit(width - 1);
    I256::from_raw(if negative && width < 256 {
        number | (U256::MAX << width)
    } else {
        number
    })
}

fn typed(value: &[u8], kind: ValueKind, bits: u16) -> String {
    let number = U256::from_be_slice(value);
    match kind {
        ValueKind::Uint | ValueKind::Length => self::number(number),
        ValueKind::Int => {
            let signed = signed(value, bits);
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
        ValueKind::Bytes => raw(value),
        ValueKind::String => quoted(&String::from_utf8_lossy(value)),
    }
}

/// The bytes of one named value as text. Bytes that are not a value of the
/// type are printed as the hex they are: reading a `bool` of 2 as `true`
/// would give a wrong slot a right-looking value.
fn shown(value: &NamedValue, bytes: &[u8]) -> String {
    if value.valid {
        typed(bytes, value.kind, value.bits)
    } else {
        raw(bytes)
    }
}

fn key(step_key: &[u8], enc: KeyEnc, kind: Option<ValueKind>) -> String {
    match (enc, kind) {
        (KeyEnc::Word, Some(kind)) => typed(step_key, kind, 256),
        (KeyEnc::Word, None) => word(U256::from_be_slice(step_key)),
        (_, Some(ValueKind::String)) => quoted(&String::from_utf8_lossy(step_key)),
        _ => raw(step_key),
    }
}

/// A path as text: `slot 9[0x9aae…fc51]`, `erc1967.implementation`,
/// `slot 8[0xa3f5…fd74].items+355,047`.
pub(crate) fn path(path: &SlotPath) -> String {
    let mut out = match path.root() {
        Root::Slot(slot) => format!("slot {}", word(*slot)),
        Root::Erc1967(role) => format!("erc1967.{}", role.name()),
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

/// The name a layout gives the value at `position` in a slot: the entry, its
/// keys from the path, the value's own indices, then the members down to it.
fn name(storage: &StorageFact, position: usize) -> String {
    let Some(naming) = &storage.naming else {
        return String::new();
    };
    let Some(value) = naming.values.get(position) else {
        return String::new();
    };
    let mut labels = value.label.iter();
    let mut out = labels.next().map(|first| label(first)).unwrap_or_default();
    let keys = storage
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
    for index in naming.indices_of(position) {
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

/// The grade tokens of a line. A place whose keys an outside hint supplied
/// still prints `hash`, because the hash was checked, and `(hint)` right
/// after it says where the keys came from.
fn grades(fact: &Fact) -> String {
    let supplied = fact
        .storage()
        .is_some_and(|storage| storage.key_origin == KeyOrigin::Supplied);
    let tokens: Vec<String> = fact
        .tokens()
        .into_iter()
        .map(|token| match token {
            TrustGrade::Hash if supplied => format!("{} (hint)", token.token()),
            _ => token.token().into(),
        })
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
fn write_lines(scope: &Scope, fact: &Fact, storage: &StorageFact) -> Vec<String> {
    let at = when(scope, fact.at.idx);
    let trust = grades(fact);
    // A name with no grade is the claim of a layout nothing has proven yet,
    // and the mark says so. A name the block shows wrong is not here at all:
    // `ethm-core` takes a contradicted entry out of its Facts, so such a
    // write has no naming and prints below as a place and a raw value.
    let mark = if fact.class() == Some(Class::Named) {
        ""
    } else {
        "?"
    };
    let mut lines = Vec::new();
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
        lines.push(format!(
            "  {at}  {}{mark}  {}{invalid}  {trust}",
            name(storage, position),
            moved(
                value.old.as_ref().map(|old| shown(value, old)),
                shown(value, &value.new)
            ),
        ));
    }
    if lines.is_empty() {
        let place = match &storage.path {
            Some(found) => path(found),
            None => format!("slot {}", word(storage.slot)),
        };
        lines.push(format!(
            "  {at}  {place}  {}  {trust}",
            moved(fact.old.map(word), word(fact.new)),
        ));
    }
    lines
}

/// Where a write showed a layout wrong: the transaction, the account, the
/// entry, and the slot and bits a layout author needs to fix the file.
pub(crate) fn contradiction(scope: &Scope, found: &Contradiction) -> String {
    format!(
        "{}  {}  layout entry {} contradicted: {} in slot {}, bits {}",
        when(scope, found.idx),
        address(found.account),
        label(&found.entry),
        found.kind.name(),
        word(found.slot),
        bit_range(found.mask),
    )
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
    let writes: Vec<(&Fact, &StorageFact)> = scope
        .facts()
        .filter_map(|fact| Some((fact, fact.storage()?)))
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
        scope.block.network.name(),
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
    for (_, found) in &scope.contradictions {
        offer(&mut page, &[format!("!! {}", contradiction(scope, found))]);
    }
    for check in checks
        .iter()
        .filter(|check| check.verdict != Verdict::Matched)
    {
        offer(&mut page, &[format!("!! {}", check_line(scope, check))]);
    }

    // 3. Code changes.
    for fact in scope.facts().filter(|fact| fact.kind == FactKind::Code) {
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
    let mut per_account: BTreeMap<Address, Vec<&(&Fact, &StorageFact)>> = BTreeMap::new();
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
    let mut accounts: Vec<(&Address, &Vec<&(&Fact, &StorageFact)>)> = per_account.iter().collect();
    accounts.sort_by_key(|(account, writes)| {
        let named = writes
            .iter()
            .any(|(fact, _)| fact.class() == Some(Class::Named));
        let asked = writes.iter().any(|(_, storage)| storage.naming.is_some());
        (!named, !asked, usize::MAX - writes.len(), **account)
    });
    let (mut named_cut, mut located_cut) = (0usize, 0usize);
    for (account, writes) in accounts {
        let mut titled = false;
        for class in [Class::Named, Class::Located, Class::Dark] {
            for (fact, storage) in writes
                .iter()
                .filter(|(fact, _)| fact.class() == Some(class))
            {
                if class == Class::Dark && cap.is_some() {
                    continue;
                }
                let mut lines = write_lines(scope, fact, storage);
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

#[cfg(test)]
mod tests {
    use alloy_primitives::{B256, Bytes};
    use ethm_core::{Coord, Naming, ValueGrade};
    use ethm_eip8317::{HashOrder, LayoutId, NameGrades};

    use super::*;

    fn value(label: &str, kind: ValueKind, bits: u16, new: &[u8], valid: bool) -> NamedValue {
        NamedValue {
            label: vec![label.into()],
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

    /// A located write at `slot 3[7]`, with the names `naming` gives it.
    fn write(key_origin: KeyOrigin, naming: Option<Naming>) -> Fact {
        let path = SlotPath::slot(U256::from(3)).word_key(U256::from(7), HashOrder::KeySlot);
        Fact {
            at: Coord {
                chain_id: 1,
                block_number: 1,
                block_hash: B256::ZERO,
                idx: 1,
            },
            account: Address::repeat_byte(0xaa),
            new: U256::from(2),
            old: None,
            value: ValueGrade::Chain,
            kind: FactKind::Storage(StorageFact {
                slot: path.eval(),
                path: Some(path),
                key_origin,
                naming,
                unexplained: U256::ZERO,
            }),
        }
    }

    fn naming(values: Vec<NamedValue>, indices: Vec<U256>) -> Naming {
        Naming {
            layout: LayoutId(B256::ZERO),
            grades: NameGrades::none(),
            keys: Vec::new(),
            indices,
            values,
        }
    }

    /// A place whose keys came from a hint says so, right after the grade
    /// the hint did earn. A place the block's own data gave does not.
    #[test]
    fn a_supplied_key_is_marked_as_a_hint() {
        assert_eq!(
            grades(&write(KeyOrigin::Supplied, None)),
            "chain hash (hint)"
        );
        assert_eq!(grades(&write(KeyOrigin::Committed, None)), "chain hash");
    }

    /// A `bool` slot that holds 2 is not `true`. Bytes that are not a value
    /// of their type are printed as the bytes they are.
    #[test]
    fn bytes_that_are_not_a_value_of_the_type_print_as_hex() {
        let two = value("paused", ValueKind::Bool, 8, &[2], false);
        assert_eq!(shown(&two, &two.new), "0x02");
        assert!(!shown(&two, &two.new).contains("true"));
        let one = value("paused", ValueKind::Bool, 8, &[1], true);
        assert_eq!(shown(&one, &one.new), "true");

        // The same for text that is not UTF-8 and for a number: the bytes,
        // never a reading of them.
        let text = value("name", ValueKind::String, 16, &[0xff, 0xfe], false);
        assert_eq!(shown(&text, &text.new), "0xfffe");
        let number = value("count", ValueKind::Uint, 16, &[0x01, 0x00], false);
        assert_eq!(shown(&number, &number.new), "0x0100");
    }

    /// Four elements of a packed array in one slot are four names.
    #[test]
    fn each_packed_array_element_prints_its_own_index() {
        let values = (0..4)
            .map(|n| value("arr", ValueKind::Uint, 64, &[n], true))
            .collect();
        let fact = write(
            KeyOrigin::Committed,
            Some(naming(values, vec![U256::from(4)])),
        );
        let names: Vec<String> = (0..4)
            .map(|position| name(fact.storage().unwrap(), position))
            .collect();
        assert_eq!(names, ["arr[7][4]", "arr[7][5]", "arr[7][6]", "arr[7][7]"]);
    }

    /// A label is cut like any other outside text, whatever it is made of.
    #[test]
    fn a_long_label_is_cut_even_when_it_is_an_identifier() {
        assert_eq!(label("_balances"), "_balances");
        assert_eq!(label(&"a".repeat(64)), "a".repeat(64));
        let long = label(&"a".repeat(300));
        assert_eq!(long, format!("\"{}\"…", "a".repeat(64)));
        assert_eq!(long.chars().count(), 67);
    }

    #[test]
    fn an_escaped_message_is_one_line_of_printable_text() {
        let message = escaped("a\u{1b}[31m\nerror: forged\r\u{7}é");
        assert_eq!(
            message,
            "a\\u{1b}[31m\\u{a}error: forged\\u{d}\\u{7}\\u{e9}"
        );
        // Text that was quoted already is left as it is.
        let quoted = quoted(&"\u{1b}".repeat(70));
        assert_eq!(escaped(&quoted), quoted);
        // And a message of any length is cut.
        assert_eq!(escaped(&"x".repeat(5_000)).chars().count(), 401);
    }

    #[test]
    fn a_signed_value_is_read_at_its_own_width() {
        assert_eq!(signed(&[0xff, 0xff, 0xfb], 24).to_string(), "-5");
        assert_eq!(signed(&[0x00, 0x00, 0x05], 24).to_string(), "5");
        assert_eq!(signed(&[0xff; 32], 256).to_string(), "-1");
    }
}
