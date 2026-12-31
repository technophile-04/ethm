//! How one value is written: numbers, addresses, slots, names and grades,
//! and how text that came from outside is made safe to print.

use alloy_primitives::{Address, U256, hex};
use ethm_core::{AssignError, Fact, KeyOrigin, StorageFact, TrustGrade, json};
use ethm_eip8317::{
    EnvelopeError, KeyEnc, LayoutError, NamedValue, Root, SlotPath, Step, ValueKind,
};

use crate::text::MAX_CHARS;

/// The most characters of outside text printed in one place.
pub(crate) const QUOTE_CHARS: usize = 64;
/// The most characters of one error message.
const MESSAGE_CHARS: usize = 400;
/// The mark of text that was cut.
const CUT: char = '…';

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
pub(crate) fn label(text: &str) -> String {
    let plain = !text.is_empty()
        && text.len() <= QUOTE_CHARS
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_$".contains(character));
    if plain { text.into() } else { quoted(text) }
}

/// What a JSON parser said, with every name it puts between backticks quoted.
/// Such a name may be a member of the file.
pub(crate) fn parser_error(problem: &str) -> String {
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

/// How much of a value is printed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Room {
    /// Its ends, for a line that has other things in it.
    Ends,
    /// All of it, unless it is long.
    Whole,
}

impl Room {
    /// Who asks for more than a card wants to copy what is printed.
    pub(crate) fn of(cap: Option<usize>) -> Self {
        match cap {
            Some(cap) if cap <= MAX_CHARS => Self::Ends,
            _ => Self::Whole,
        }
    }
}

/// The longest bytes that are printed whole.
pub(crate) const WHOLE_BYTES: usize = 32;

pub(crate) fn ends(hex: &str) -> String {
    format!("0x{}…{}", &hex[..4], &hex[hex.len() - 4..])
}

pub(crate) fn address(address: Address) -> String {
    ends(&hex::encode(address))
}

pub(crate) fn address_in(account: Address, room: Room) -> String {
    match room {
        Room::Ends => address(account),
        Room::Whole => account.to_checksum(None),
    }
}

/// A name with dots in it, such as an ENS name or a compiler version. Like a
/// [`label`] it is bare only when it is short and nothing in it can pass for
/// something else.
pub(crate) fn label_of_name(name: &str) -> String {
    let plain = name.len() <= QUOTE_CHARS
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_+".contains(&byte));
    if plain { name.into() } else { quoted(name) }
}

/// An unsigned integer: every digit while that stays readable, and its size
/// otherwise. JSON output has the exact value.
pub(crate) fn number(value: U256) -> String {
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
pub(crate) fn word(value: U256) -> String {
    if value >> 128 == U256::ZERO {
        number(value)
    } else if value >> 160 == U256::ZERO {
        ends(&hex::encode(&value.to_be_bytes::<32>()[12..]))
    } else {
        ends(&hex::encode(value.to_be_bytes::<32>()))
    }
}

/// The same with every digit where there is room.
pub(crate) fn word_in(value: U256, room: Room) -> String {
    match room {
        Room::Whole if value.bit_len() > 160 => raw_in(&value.to_be_bytes::<32>(), room),
        Room::Whole if value.bit_len() > 128 => Address::from_word(value.into()).to_checksum(None),
        _ => word(value),
    }
}

/// Bytes as the hex they are: all of it when short, its ends otherwise.
pub(crate) fn raw(value: &[u8]) -> String {
    if value.len() <= 8 {
        format!("0x{}", hex::encode(value))
    } else {
        ends(&hex::encode(value))
    }
}

pub(crate) fn typed(value: &[u8], kind: ValueKind, bits: u16, room: Room) -> String {
    let number = U256::from_be_slice(value);
    match kind {
        ValueKind::Uint | ValueKind::Length => match room {
            Room::Ends => self::number(number),
            Room::Whole => grouped(&number.to_string()),
        },
        ValueKind::Int => {
            let signed = json::signed(value, bits);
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
            address_in(Address::from(padded), room)
        }
        ValueKind::Bool => (!number.is_zero()).to_string(),
        ValueKind::Bytes => raw_in(value, room),
        ValueKind::String => quoted(&String::from_utf8_lossy(value)),
    }
}

/// The bytes of one named value as text. Bytes that are not a value of the
/// type are printed as the hex they are: reading a `bool` of 2 as `true`
/// would give a wrong slot a right-looking value.
pub(crate) fn shown(value: &NamedValue, bytes: &[u8], room: Room) -> String {
    if value.valid {
        typed(bytes, value.kind, value.bits, room)
    } else {
        raw_in(bytes, room)
    }
}

/// The same, all of it where there is room.
pub(crate) fn raw_in(value: &[u8], room: Room) -> String {
    match room {
        Room::Whole if value.len() <= WHOLE_BYTES => format!("0x{}", hex::encode(value)),
        _ => raw(value),
    }
}

fn key(step_key: &[u8], enc: KeyEnc, kind: Option<ValueKind>, room: Room) -> String {
    match (enc, kind) {
        (KeyEnc::Word, Some(kind)) => typed(step_key, kind, 256, room),
        (KeyEnc::Word, None) => word_in(U256::from_be_slice(step_key), room),
        (_, Some(ValueKind::String)) => quoted(&String::from_utf8_lossy(step_key)),
        _ => raw_in(step_key, room),
    }
}

/// A path as text: `slot 9[0x9aae…fc51]`, `erc1967.implementation`,
/// `slot 8[0xa3f5…fd74].items+355,047`.
pub(crate) fn path(path: &SlotPath, room: Room) -> String {
    let mut out = match path.root() {
        Root::Slot(slot) => format!("slot {}", word_in(*slot, room)),
        Root::Erc1967(role) => format!("erc1967.{}", role.name()),
        Root::Erc7201(id) => format!("erc7201({})", quoted(id)),
        Root::Keccak(id) => format!("keccak({})", quoted(id)),
    };
    for step in path.steps() {
        match step {
            Step::Key {
                key: bytes, enc, ..
            } => out += &format!("[{}]", key(bytes, *enc, None, room)),
            Step::Deref => out += ".items",
            Step::Add(offset) => out += &format!("+{}", word(*offset)),
        }
    }
    out
}

/// The name a layout gives the value at `position` in a slot: the entry, its
/// keys from the path, the value's own indices, then the members down to it.
pub(crate) fn name(storage: &StorageFact, position: usize, room: Room) -> String {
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
        out += &format!(
            "[{}]",
            key(bytes, enc, naming.keys.get(position).copied(), room)
        );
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
pub(crate) fn bit_range(mask: U256) -> String {
    if mask.is_zero() {
        return "none".into();
    }
    format!("{}-{}", mask.trailing_zeros(), 255 - mask.leading_zeros())
}

pub(crate) fn moved(old: Option<String>, new: String) -> String {
    match old {
        Some(old) => format!("{old} → {new}"),
        None => format!("→ {new}"),
    }
}

/// The grade tokens of a line. A place whose keys an outside hint supplied
/// still prints `hash`, because the hash was checked, and `(hint)` right
/// after it says where the keys came from.
pub(crate) fn grades(fact: &Fact) -> String {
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

#[cfg(test)]
mod tests {
    use alloy_primitives::{B256, Bytes};
    use ethm_core::{Coord, FactKind, Naming, ValueGrade};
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
        assert_eq!(shown(&two, &two.new, Room::Ends), "0x02");
        assert!(!shown(&two, &two.new, Room::Ends).contains("true"));
        let one = value("paused", ValueKind::Bool, 8, &[1], true);
        assert_eq!(shown(&one, &one.new, Room::Ends), "true");

        // The same for text that is not UTF-8 and for a number: the bytes,
        // never a reading of them.
        let text = value("name", ValueKind::String, 16, &[0xff, 0xfe], false);
        assert_eq!(shown(&text, &text.new, Room::Ends), "0xfffe");
        let number = value("count", ValueKind::Uint, 16, &[0x01, 0x00], false);
        assert_eq!(shown(&number, &number.new, Room::Ends), "0x0100");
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
            .map(|position| name(fact.storage().unwrap(), position, Room::Ends))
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
}
