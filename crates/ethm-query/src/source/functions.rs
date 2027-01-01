//! Where the functions of a source are.
//!
//! This is no parser: it knows comments, strings and brackets, and that is
//! enough to find a declaration by its name and the end of its body. What it
//! takes for a function is printed with its path and its lines, as they are.

use std::collections::BTreeMap;

use super::SourceLines;

/// Every function, modifier and public variable with this name. Those with a
/// body go before those that are only declared, and those in a file that has
/// the contract before the others.
pub(super) fn called(
    files: &BTreeMap<String, String>,
    contract: &str,
    name: &str,
) -> Vec<SourceLines> {
    let mut found = Vec::new();
    for (path, text) in files {
        let is_vyper = path.ends_with(".vy") || path.ends_with(".vyi");
        let plain = without_words(text, is_vyper);
        let is_of_contract = is_vyper || declares(&plain, contract);
        let places = match is_vyper {
            true => in_vyper(&plain, name),
            false => in_solidity(&plain, name),
        };
        let starts = line_starts(text);
        for place in places {
            let first = above(text, &plain, &starts, line_of(&starts, place.from));
            let last = line_of(&starts, place.to);
            let to = starts.get(last + 1).copied().unwrap_or(text.len());
            let lines = SourceLines {
                path: path.clone(),
                first: first + 1,
                text: text[starts[first]..to].to_owned(),
                has_body: place.has_body,
            };
            found.push((!place.has_body, !is_of_contract, lines));
        }
    }
    // Files come by their path, and places in the order of the file.
    found.sort_by_key(|it| (it.0, it.1));
    found.into_iter().map(|(.., lines)| lines).collect()
}

/// A declaration, by the bytes of its first and its last character.
struct Place {
    from: usize,
    to: usize,
    has_body: bool,
}

/// The text with a space for every byte of a comment or a string, so that
/// places in it are places in the text.
fn without_words(text: &str, is_vyper: bool) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut plain = bytes.to_vec();
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        let ends = |start: usize, end: &[u8]| {
            let after = rest.get(start..).unwrap_or_default();
            let found = after.windows(end.len()).position(|it| it == end);
            found.map_or(rest.len(), |it| start + it + end.len())
        };
        let to_end_of_line = || rest.iter().position(|it| *it == b'\n');
        let length = match (is_vyper, rest) {
            (false, [b'/', b'/', ..]) | (true, [b'#', ..]) => {
                to_end_of_line().unwrap_or(rest.len())
            }
            (false, [b'/', b'*', ..]) => ends(2, b"*/"),
            (true, [b'"', b'"', b'"', ..]) => ends(3, b"\"\"\""),
            (_, [quote @ (b'"' | b'\''), ..]) => string(rest, *quote),
            _ => 0,
        };
        for byte in &mut plain[at..at + length] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        at += length.max(1);
    }
    plain
}

/// How long the string is that starts here. One that is not closed ends with
/// its line.
fn string(rest: &[u8], quote: u8) -> usize {
    let mut at = 1;
    while let Some(byte) = rest.get(at) {
        match byte {
            b'\\' => at += 1,
            b'\n' => return at,
            byte if *byte == quote => return at + 1,
            _ => {}
        }
        at += 1;
    }
    rest.len()
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// The words of a text with their places.
fn words(plain: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        at += plain[at..].iter().position(|it| is_word(*it))?;
        let rest = &plain[at..];
        let length = rest.iter().position(|it| !is_word(*it));
        let word = (at, &rest[..length.unwrap_or(rest.len())]);
        at += word.1.len();
        Some(word)
    })
}

/// The next byte that is no space.
fn next(plain: &[u8], from: usize) -> Option<(usize, u8)> {
    let at = plain[from..]
        .iter()
        .position(|it| !it.is_ascii_whitespace())?;
    Some((from + at, plain[from + at]))
}

/// Whether a file has the contract with this name.
fn declares(plain: &[u8], contract: &str) -> bool {
    let mut before: &[u8] = b"";
    words(plain).any(|(_, word)| {
        let is_it = matches!(before, b"contract" | b"library") && word == contract.as_bytes();
        before = word;
        is_it
    })
}

fn in_solidity(plain: &[u8], name: &str) -> Vec<Place> {
    let mut found = Vec::new();
    let mut before: (usize, &[u8]) = (0, b"");
    for (at, word) in words(plain) {
        let (start, keyword) = std::mem::replace(&mut before, (at, word));
        if word != name.as_bytes() {
            continue;
        }
        let follows = next(plain, at + word.len()).map(|(_, byte)| byte);
        let is_special = matches!(word, b"constructor" | b"receive" | b"fallback");
        let from = match (keyword, follows) {
            (b"function" | b"modifier", _) => start,
            (_, Some(b'(')) if is_special => at,
            (_, Some(b';' | b'=')) => match public_variable(plain, at) {
                Some(from) => from,
                None => continue,
            },
            _ => continue,
        };
        let is_variable = from != start && !is_special;
        if let Some((to, has_block)) = end(plain, at, is_variable) {
            found.push(Place {
                from,
                to,
                has_body: has_block || is_variable,
            });
        }
    }
    found
}

/// Where the declaration of a variable starts, when it is a public one: the
/// compiler makes a function of it.
fn public_variable(plain: &[u8], name: usize) -> Option<usize> {
    let start = plain[..name]
        .iter()
        .rposition(|it| matches!(it, b';' | b'{' | b'}'))
        .map_or(0, |it| it + 1);
    let declaration = &plain[start..name];
    let is_public = words(declaration).any(|(_, word)| word == b"public");
    let (from, _) = next(plain, start)?;
    is_public.then_some(from)
}

/// The last byte of a declaration, and whether it has a block. That of a
/// variable has none, and a value can have brackets.
fn end(plain: &[u8], from: usize, is_variable: bool) -> Option<(usize, bool)> {
    let mut depth = 0_usize;
    for (at, byte) in plain.iter().enumerate().skip(from) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 && *byte == b'}' && !is_variable {
                    return Some((at, true));
                }
            }
            b';' if depth == 0 => return Some((at, false)),
            _ => {}
        }
    }
    None
}

fn in_vyper(plain: &[u8], name: &str) -> Vec<Place> {
    let mut found = Vec::new();
    let mut from = 0;
    let lines: Vec<(usize, &[u8])> = plain
        .split_inclusive(|it| *it == b'\n')
        .map(|line| {
            let at = from;
            from += line.len();
            (at, line)
        })
        .collect();
    for (number, (at, line)) in lines.iter().enumerate() {
        let after = |before: &[u8]| {
            let rest = line.strip_prefix(before)?.strip_prefix(name.as_bytes())?;
            next(rest, 0).map(|(_, byte)| byte)
        };
        let is_variable =
            after(b"") == Some(b':') && line.windows(7).any(|it| it == b"public(".as_slice());
        if !is_variable && after(b"def ") != Some(b'(') {
            continue;
        }
        let is_decorator = |it: &&(usize, &[u8])| it.1.starts_with(b"@");
        let decorators = lines[..number].iter().rev().take_while(is_decorator);
        let from = decorators.last().map_or(*at, |it| it.0);
        // Its body is indented, and so can its arguments be. What closes those
        // need not be.
        let is_inside = |it: &&(usize, &[u8])| {
            let first = it.1.first().copied().unwrap_or(b'\n');
            first.is_ascii_whitespace() || first == b')'
        };
        let body = lines[number + 1..].iter().take_while(is_inside);
        let has_text = |it: &&(usize, &[u8])| next(it.1, 0).is_some();
        let last = match is_variable {
            true => None,
            false => body.filter(has_text).last(),
        };
        let (at, line) = last.unwrap_or(&lines[number]);
        found.push(Place {
            from,
            to: at + line.trim_ascii_end().len().saturating_sub(1),
            has_body: true,
        });
    }
    found
}

/// Where each line starts.
fn line_starts(text: &str) -> Vec<usize> {
    let breaks = text.match_indices('\n').map(|(at, _)| at + 1);
    [0].into_iter().chain(breaks).collect()
}

fn line_of(starts: &[usize], at: usize) -> usize {
    starts.partition_point(|start| *start <= at) - 1
}

/// The first line of what is written right above a declaration about it.
fn above(text: &str, plain: &[u8], starts: &[usize], line: usize) -> usize {
    let is_comment = |line: usize| {
        let all = starts[line]..starts[line + 1];
        next(&plain[all.clone()], 0).is_none() && !text[all].trim().is_empty()
    };
    let lines = (0..line).rev().take_while(|it| is_comment(*it));
    lines.last().unwrap_or(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VAULT: &str = r#"// SPDX-License-Identifier: MIT
contract Vault {
    uint256 public total;
    mapping(address => uint256) public balanceOf; // function add() {}
    string constant NOTE = "function add() { } \" {";
    address owner = msg.sender;

    /// Adds some.
    /// @param amount How much.
    function add(uint256 amount)
        external
        returns (uint256)
    {
        if (amount > 0) { total += amount; }
        return total;
    }

    /* The same twice. */
    function add(uint256 a, uint256 b) external { total += a + b; }

    function addAll() external {}
    receive() external payable {}
    modifier mine() { _; }
}
"#;

    fn found(path: &str, text: &str, name: &str) -> Vec<(usize, String)> {
        let files = BTreeMap::from([(path.to_owned(), text.to_owned())]);
        let all = called(&files, "Vault", name).into_iter();
        all.map(|it| (it.first, it.text)).collect()
    }

    #[test]
    fn every_overload_is_found_with_what_is_written_above_it() {
        let all = found("Vault.sol", VAULT, "add");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].0, 8);
        assert!(all[0].1.starts_with("    /// Adds some.\n"));
        assert!(all[0].1.ends_with("        return total;\n    }\n"));
        assert_eq!(all[1].0, 18);
        assert_eq!(all[1].1.lines().count(), 2);
    }

    /// The compiler makes a function of it, and an ABI does not say which.
    #[test]
    fn a_public_variable_is_a_function() {
        let one = |name: &str| found("Vault.sol", VAULT, name);
        assert_eq!(one("total"), [(3, "    uint256 public total;\n".into())]);
        assert_eq!(one("balanceOf")[0].0, 4);
        assert!(one("owner").is_empty());
        assert!(one("NOTE").is_empty());
        assert_eq!(one("receive")[0].0, 22);
        assert_eq!(one("mine")[0].0, 23);
    }

    #[test]
    fn what_is_only_declared_comes_last() {
        let files = [
            (
                "a/IVault.sol",
                "interface IVault {\n function add(uint256) external;\n}",
            ),
            ("b/Lib.sol", "library Lib { function add() internal {} }"),
            ("c/Vault.sol", VAULT),
        ];
        let files = files.map(|(path, text)| (path.to_owned(), text.to_owned()));
        let all = called(&files.into(), "Vault", "add");
        let all: Vec<_> = all.iter().map(|it| (&*it.path, it.has_body)).collect();
        assert_eq!(
            all,
            [
                ("c/Vault.sol", true),
                ("c/Vault.sol", true),
                ("b/Lib.sol", true),
                ("a/IVault.sol", false)
            ]
        );
    }

    #[test]
    fn vyper_ends_a_function_by_its_indent() {
        let text = "total: public(uint256)\n\n# Adds some.\n@external\n@nonpayable\ndef add(\n    amount: uint256,\n) -> uint256:\n    \"\"\"\n    def add(no)\n    \"\"\"\n    self.total += amount\n\n    return self.total\n\n@external\ndef added(): pass\n";
        let all = found("Vault.vy", text, "add");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, 3);
        assert!(all[0].1.ends_with("    return self.total\n"));
        assert_eq!(found("Vault.vy", text, "total")[0].0, 1);
    }

    /// Anybody can write a source, so none may stop the program.
    #[test]
    fn text_that_is_no_source_is_read_to_its_end() {
        for text in [
            "function add(",
            "function add() {",
            "/* function add",
            "\"",
            "}}}",
            "é add;",
            "function add() }",
            "/*/",
            "'\\",
        ] {
            for path in ["a.sol", "a.vy"] {
                found(path, text, "add");
            }
        }
    }
}
