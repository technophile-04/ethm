//! An argument as a person writes it.
//!
//! A number can be decimal or hex, or have a unit: `1e18`, `10ether`,
//! `5gwei`. A tuple is `(a,b)` and an array `[a,b]`. Where an address belongs
//! there can be a name, and whoever asks says what it stands for.

use alloy_dyn_abi::{DynSolType, DynSolValue};
use alloy_primitives::{Address, I256, Sign, U256};

/// What a name in the place of an address stands for, or why it is none.
pub type Names<'a> = &'a mut dyn FnMut(&str) -> Result<Address, String>;

/// Why text is not a value of a type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Wrong {
    /// It has another form, or does not fit.
    Form,
    /// A name in it stands for nothing.
    Name(String),
}

/// Reads one argument.
pub(crate) fn read(ty: &DynSolType, text: &str, names: Names<'_>) -> Result<DynSolValue, Wrong> {
    let text = text.trim();
    match ty {
        DynSolType::Address => address(text, names).map(DynSolValue::Address),
        DynSolType::Uint(bits) => match number(text) {
            Some((Sign::Positive, value)) if value.bit_len() <= *bits => {
                Ok(DynSolValue::Uint(value, *bits))
            }
            _ => Err(Wrong::Form),
        },
        DynSolType::Int(bits) => number(text)
            .and_then(|(sign, value)| I256::checked_from_sign_and_abs(sign, value))
            .filter(|value| value.bits() as usize <= *bits)
            .map(|value| DynSolValue::Int(value, *bits))
            .ok_or(Wrong::Form),
        DynSolType::Array(inner) => Ok(DynSolValue::Array(each(
            inside(text, '[', ']')?,
            names,
            |_| Some(&**inner),
        )?)),
        DynSolType::FixedArray(inner, count) => {
            let items = inside(text, '[', ']')?;
            if items.len() != *count {
                return Err(Wrong::Form);
            }
            Ok(DynSolValue::FixedArray(each(items, names, |_| {
                Some(&**inner)
            })?))
        }
        DynSolType::Tuple(types) => {
            let items = inside(text, '(', ')')?;
            if items.len() != types.len() {
                return Err(Wrong::Form);
            }
            Ok(DynSolValue::Tuple(each(items, names, |at| types.get(at))?))
        }
        DynSolType::String => Ok(DynSolValue::String(unquoted(text).into())),
        other => other.coerce_str(text).map_err(|_| Wrong::Form),
    }
}

fn each<'t>(
    items: Vec<&str>,
    names: Names<'_>,
    ty: impl Fn(usize) -> Option<&'t DynSolType>,
) -> Result<Vec<DynSolValue>, Wrong> {
    let items = items.into_iter().enumerate();
    items
        .map(|(at, item)| read(ty(at).ok_or(Wrong::Form)?, item, &mut *names))
        .collect()
}

fn address(text: &str, names: Names<'_>) -> Result<Address, Wrong> {
    if text.starts_with("0x") || text.starts_with("0X") {
        return text.parse().map_err(|_| Wrong::Form);
    }
    if text.is_empty() {
        return Err(Wrong::Form);
    }
    names(unquoted(text)).map_err(Wrong::Name)
}

/// A whole number, with its sign.
fn number(text: &str) -> Option<(Sign, U256)> {
    let (sign, text) = match text.strip_prefix('-') {
        Some(rest) => (Sign::Negative, rest),
        None => (Sign::Positive, text),
    };
    if let Some(digits) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return Some((
            sign,
            U256::from_str_radix(digits, 16)
                .ok()
                .filter(|_| !digits.is_empty())?,
        ));
    }
    let units = [("ether", 18), ("gwei", 9), ("wei", 0)];
    let of_unit = units
        .into_iter()
        .find_map(|(unit, zeros)| Some((text.strip_suffix(unit)?.trim_end(), zeros)));
    let (digits, zeros) = match of_unit {
        Some(found) => found,
        None => match text.split_once(['e', 'E']) {
            Some((digits, zeros)) => (digits, zeros.parse().ok()?),
            None => (text, 0),
        },
    };
    let (whole, part) = digits.split_once('.').unwrap_or((digits, ""));
    let is_digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    let is_number = is_digits(whole)
        && is_digits(part)
        && !whole.is_empty()
        && (digits.contains('.') != part.is_empty());
    // A part of the smallest unit is no number of them.
    let more = usize::checked_sub(zeros, part.len()).filter(|_| is_number && zeros <= 77)?;
    let all = format!("{whole}{part}{}", "0".repeat(more));
    Some((sign, U256::from_str_radix(&all, 10).ok()?))
}

/// The items between two brackets.
fn inside(text: &str, open: char, close: char) -> Result<Vec<&str>, Wrong> {
    let inner = text
        .strip_prefix(open)
        .and_then(|rest| rest.strip_suffix(close))
        .ok_or(Wrong::Form)?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    split(inner, |letter| letter == ',').ok_or(Wrong::Form)
}

/// Splits text where `at` says, but not inside brackets or quotes. None when
/// a bracket or a quote is left open.
pub fn split(text: &str, at: impl Fn(char) -> bool) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let (mut start, mut depth, mut quoted) = (0, 0usize, false);
    for (position, letter) in text.char_indices() {
        match letter {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.checked_sub(1)?,
            _ if depth == 0 && at(letter) => {
                parts.push(&text[start..position]);
                start = position + letter.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    (depth == 0 && !quoted).then_some(parts)
}

fn unquoted(text: &str) -> &str {
    let inner = text
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'));
    inner.unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WETH: Address = Address::repeat_byte(0xee);

    fn shown(ty: &str, text: &str) -> Option<String> {
        let mut names = |name: &str| match name {
            "WETH" | "vitalik.eth" => Ok(WETH),
            _ => Err(format!("{name} is nobody")),
        };
        let value = read(&ty.parse().unwrap(), text, &mut names).ok()?;
        Some(format!("{value:?}"))
    }

    #[test]
    fn a_number_can_have_a_unit() {
        let one = |text: &str| number(text).map(|(sign, value)| (sign, value.to_string()));
        for (text, value) in [
            ("7", "7"),
            ("0x1f", "31"),
            ("1e18", "1000000000000000000"),
            ("1.5e3", "1500"),
            ("10ether", "10000000000000000000"),
            ("0.5 ether", "500000000000000000"),
            ("5gwei", "5000000000"),
            ("3wei", "3"),
        ] {
            assert_eq!(one(text), Some((Sign::Positive, value.into())), "{text}");
        }
        assert_eq!(one("-2e2"), Some((Sign::Negative, "200".into())));
        for bad in [
            "",
            "0x",
            "1.5",
            "1.23e1",
            "0.1wei",
            "1e",
            "e18",
            "ether",
            "1.",
            ".5ether",
            "1,000",
            "--1",
            "1e78",
            "1e999999999999",
            "0.0000000001gwei",
        ] {
            assert_eq!(one(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_number_fits_its_type() {
        for (ty, text, fits) in [
            ("uint8", "255", true),
            ("uint8", "256", false),
            ("uint256", "-1", false),
            ("int8", "-128", true),
            ("int8", "-129", false),
            ("int8", "127", true),
            ("int8", "128", false),
            ("int24", "-887272", true),
        ] {
            assert_eq!(shown(ty, text).is_some(), fits, "{ty} {text}");
        }
    }

    #[test]
    fn tuples_and_arrays_hold_whatever_stands_alone() {
        let quote = shown(
            "(address,address,uint256,uint24,uint160)",
            "(WETH, vitalik.eth, 10ether, 500, 0)",
        );
        let quote = quote.unwrap();
        assert!(
            quote.contains("10000000000000000000") && quote.contains("500"),
            "{quote}"
        );
        for (ty, text, fits) in [
            ("uint8[]", "[]", true),
            ("uint8[]", "[1,2,3]", true),
            ("uint8[2]", "[1]", false),
            ("(uint8,bool)[]", "[(1,true),(2,false)]", true),
            ("(uint8,bool)", "(1)", false),
            ("(uint8,bool)", "[1,true]", false),
            ("uint8[]", "[1,2", false),
            ("(uint8,uint8)", "(1,2))", false),
            ("bytes4", "0xaabbccdd", true),
            ("bytes4", "0xaabbcc", false),
        ] {
            assert_eq!(shown(ty, text).is_some(), fits, "{ty} {text}");
        }
        // A comma in quotes is part of the text.
        let texts = shown("(string,string)", r#"("a, b",c)"#).unwrap();
        assert!(
            texts.contains("\"a, b\"") && texts.contains("\"c\""),
            "{texts}"
        );
    }

    #[test]
    fn a_name_that_stands_for_nothing_says_so() {
        let ty = "address[]".parse().unwrap();
        let mut nobody = |name: &str| Err(format!("{name} is nobody"));
        assert_eq!(
            read(&ty, "[bob]", &mut nobody),
            Err(Wrong::Name("bob is nobody".into()))
        );
        // Hex that is too short is a mistake and never looked up.
        assert_eq!(read(&ty, "[0x12]", &mut nobody), Err(Wrong::Form));
    }
}
