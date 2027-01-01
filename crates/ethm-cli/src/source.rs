//! A part of a source: as rows of text and as an object.
//!
//! Its author chose every path, name and line, so nothing of it is printed as
//! it is before it was looked at here.

use std::collections::BTreeMap;

use ethm_query::{SourceLines, SourcePart};
use serde_json::{Value, json};

use crate::{
    cards::word_of,
    line::Line,
    text::plural,
    words::{grouped, label, quoted},
};

/// The groups of an ABI, by what an item is and whether it only reads.
const GROUPS: [&str; 4] = ["read", "write", "events", "errors"];
/// What the lines of a card that are not the ABI take, about.
const AROUND: usize = 480;
/// The shortest list of a group.
const SHORTEST: usize = 40;
/// The most of a path that is printed.
const LONGEST_PATH: usize = 72;

/// What a command asks for beside the part itself.
#[derive(Clone, Copy, Default)]
pub(crate) struct Form<'a> {
    /// The first and the last line of a file to give.
    pub(crate) lines: Option<(usize, usize)>,
    /// The directory that the files were written to.
    pub(crate) saved: Option<&'a str>,
}

/// A part of a source as text.
pub(crate) struct Rows {
    /// Lines that are there in any room.
    pub(crate) titles: Vec<String>,
    /// Lines that are printed as far as there is room.
    pub(crate) rows: Vec<String>,
    /// What one of them is.
    pub(crate) what: &'static str,
    /// The number of the first row, when they are the lines of a file.
    pub(crate) first: Option<usize>,
}

/// How to ask for the lines of a file after those that were printed.
pub(crate) fn rest_of_file(first: usize, shown: usize) -> String {
    let next = first + shown;
    format!("--lines {next}-{} for the next, or --all", next + 40)
}

impl Rows {
    pub(crate) fn of(part: &SourcePart, form: Form<'_>, cap: Option<usize>) -> Self {
        let rows = |titles: Vec<String>, rows: Vec<String>, what| Self {
            titles,
            rows,
            what,
            first: None,
        };
        match part {
            SourcePart::Files(files) => match form.saved {
                Some(directory) => {
                    let size: usize = files.iter().map(|it| it.1).sum();
                    let title = format!(
                        "wrote    {} · {} in {}",
                        plural(files.len() as u64, "file"),
                        bytes(size),
                        file_path(directory)
                    );
                    rows(vec![title], tree(files), "line")
                }
                None => {
                    let line = |(path, size): &(String, usize)| {
                        format!("  {}  {size} bytes", file_path(path))
                    };
                    rows(Vec::new(), files.iter().map(line).collect(), "file")
                }
            },
            SourcePart::Whole(files) => Self::of(&listed(files), form, cap),
            SourcePart::File { path, text } => {
                let all = file_lines(text);
                let (from, to) = part_of(form.lines, all.len());
                let title = format!("{} · lines {from}-{to} of {}", file_path(path), all.len());
                let shown = all.get(from - 1..to).unwrap_or_default();
                Self {
                    first: Some(from),
                    ..rows(
                        vec![title],
                        shown.iter().map(|it| quote(it)).collect(),
                        "line",
                    )
                }
            }
            SourcePart::Functions { found, .. } => {
                let has_body = found.iter().any(|it| it.has_body);
                let all = found.iter().flat_map(|it| function(it, has_body));
                rows(Vec::new(), all.collect(), "line")
            }
            SourcePart::Abi(abi) => match cap {
                Some(cap) => rows(summary(abi, cap.saturating_sub(AROUND)), Vec::new(), "line"),
                None => rows(Vec::new(), summary_in_full(abi), "line"),
            },
            SourcePart::Layout(layout) => {
                let title = "slot, byte offset, name, type · --json gives the EIP-8317 file";
                let entries = layout["storage"].as_array().into_iter().flatten();
                let line = |entry: &Value| {
                    let slot = entry["slot"].as_str().map(word_of);
                    format!(
                        "  slot {} +{}  {}  {}",
                        slot.unwrap_or_else(|| "derived".into()),
                        entry["offset"].as_u64().unwrap_or(0),
                        label(entry["label"].as_str().unwrap_or("")),
                        file_path(entry["type"].as_str().unwrap_or("")),
                    )
                };
                rows(vec![title.into()], entries.map(line).collect(), "variable")
            }
        }
    }
}

/// All files of a source by their paths and sizes, which is what is said of
/// them. Their text is only for a disk.
pub(crate) fn listed(files: &BTreeMap<String, String>) -> SourcePart {
    let sizes = files.iter().map(|(path, text)| (path.clone(), text.len()));
    SourcePart::Files(sizes.collect())
}

/// The part as an object. All text in it is from outside.
pub(crate) fn object(part: &SourcePart, form: Form<'_>) -> Value {
    match part {
        SourcePart::Files(files) => json!({ "files": files
            .iter()
            .map(|(path, size)| json!({ "path": path, "bytes": size }))
            .collect::<Vec<_>>() }),
        SourcePart::Whole(files) => object(&listed(files), form),
        SourcePart::File { path, text } => {
            let all = text.lines().count();
            let (from, to) = part_of(form.lines, all);
            let part: String = text
                .split_inclusive('\n')
                .skip(from - 1)
                .take((to + 1).saturating_sub(from))
                .collect();
            json!({ "path": path, "text": part, "lines": [from, to], "of": all })
        }
        SourcePart::Functions { name, found } => json!({
            "function": name,
            "found": found.iter().map(|it| json!({
                "path": it.path,
                "lines": [it.first, last_of(it)],
                "text": it.text,
                "has_body": it.has_body,
            })).collect::<Vec<_>>(),
        }),
        SourcePart::Abi(abi) => json!({ "abi": abi }),
        SourcePart::Layout(layout) => json!({ "layout": layout }),
    }
}

/// The name of a function of an ABI to look at next: one that writes, or else
/// one that reads. None when none has a name that a command line takes.
pub(crate) fn telling_function(part: &SourcePart) -> Option<&str> {
    let SourcePart::Abi(abi) = part else {
        return None;
    };
    let named = |group: &str| {
        let items = abi.as_array().into_iter().flatten();
        let mut items = items.filter(|it| group_of(it) == Some(group));
        items.find_map(|it| {
            let name = it["name"].as_str()?;
            let is_word = |it: u8| it.is_ascii_alphanumeric() || it == b'_';
            let is_word = !name.is_empty() && name.len() <= 40 && name.bytes().all(is_word);
            is_word.then_some(name)
        })
    };
    named("write").or_else(|| named("read"))
}

fn last_of(it: &SourceLines) -> usize {
    it.first + it.text.lines().count().saturating_sub(1)
}

/// The author can write a line that looks like one of ours, and none of ours
/// starts like this.
fn quote(line: &str) -> String {
    format!("| {line}")
}

/// A function with the place that it is at. Of one that is only declared that
/// is enough, when another one has a body.
fn function(it: &SourceLines, has_body: bool) -> Vec<String> {
    let title = format!(
        "{} · lines {}-{}",
        file_path(&it.path),
        it.first,
        last_of(it)
    );
    if has_body && !it.has_body {
        return vec![format!("{title} · only declared")];
    }
    let text = file_lines(&it.text);
    let text = text.iter().map(|it| quote(it));
    [title].into_iter().chain(text).collect()
}

fn group_of(item: &Value) -> Option<&'static str> {
    Some(match item["type"].as_str()? {
        "function" => match item["stateMutability"].as_str() {
            Some("view" | "pure") => "read",
            _ => "write",
        },
        "event" => "events",
        "error" => "errors",
        _ => return None,
    })
}

/// The signatures of each group of an ABI, in its order.
fn grouped_signatures(abi: &Value) -> Vec<(&'static str, Vec<String>)> {
    let items: Vec<&Value> = abi.as_array().into_iter().flatten().collect();
    let of = |group| {
        let items = items.iter().filter(move |it| group_of(it) == Some(group));
        (group, items.filter_map(|it| signature(it)).collect())
    };
    GROUPS.into_iter().map(of).collect()
}

/// One line for each group, in about `room` characters.
fn summary(abi: &Value, room: usize) -> Vec<String> {
    let groups = grouped_signatures(abi);
    let wanted = |all: &Vec<String>| all.iter().map(|it| it.len() + 4).sum::<usize>();
    // What a short group does not need is for the others.
    let mut by_need: Vec<usize> = groups.iter().map(|it| wanted(&it.1)).collect();
    by_need.sort_unstable();
    let (mut left, mut share) = (room, 0);
    for (at, need) in by_need.iter().enumerate() {
        share = left / (by_need.len() - at);
        if *need > share {
            break;
        }
        (left, share) = (left - need, *need);
    }
    let share = share.max(SHORTEST);
    let line = |(group, all): (&'static str, Vec<String>)| {
        let mut line = format!("{group:<7}{:>3}", grouped(&all.len().to_string()));
        let start = line.len();
        for (at, signature) in all.iter().enumerate() {
            let between = if at == 0 { "  " } else { " · " };
            if at > 0 && line.len() - start + between.len() + signature.len() > share {
                line += &format!(" · … {} more", all.len() - at);
                break;
            }
            line += between;
            line += signature;
        }
        line
    };
    groups.into_iter().map(line).collect()
}

fn summary_in_full(abi: &Value) -> Vec<String> {
    let groups = grouped_signatures(abi).into_iter();
    groups
        .flat_map(|(group, all)| {
            let title = format!("{group:<7}{:>3}", grouped(&all.len().to_string()));
            let all = all.into_iter().map(|it| format!("  {it}"));
            [title].into_iter().chain(all)
        })
        .collect()
}

/// The signature of one ABI item, and for one that reads what it returns, in
/// the form that `ethm call` takes.
fn signature(item: &Value) -> Option<String> {
    let types = |list: &Value| -> String {
        let all = list.as_array().into_iter().flatten().map(type_of);
        all.collect::<Vec<_>>().join(",")
    };
    let name = label(item["name"].as_str()?);
    let returns = match group_of(item) {
        Some("read") => format!("({})", types(&item["outputs"])),
        _ => String::new(),
    };
    Some(format!("{name}({}){returns}", types(&item["inputs"])))
}

/// A type, and a struct by the name that its author gave it.
fn type_of(input: &Value) -> String {
    let ty = input["type"].as_str().unwrap_or("?");
    let is_plain = |it: &str| {
        it.len() <= 40
            && it
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"[]_".contains(&byte))
    };
    let of_struct = ty.strip_prefix("tuple").and_then(|_| {
        let name = input["internalType"].as_str()?.strip_prefix("struct ")?;
        name.rsplit('.').next()
    });
    let name = of_struct.unwrap_or(ty);
    if is_plain(name) {
        name.into()
    } else {
        quoted(name)
    }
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
fn part_of(lines: Option<(usize, usize)>, all: usize) -> (usize, usize) {
    let (from, to) = lines.unwrap_or((1, all));
    (from.max(1), to.min(all))
}

/// A path or a type name: printed bare when it is made of what those are
/// made of. Of a long path the end says which file it is.
fn file_path(path: &str) -> String {
    if path.len() > LONGEST_PATH
        && let Some(tail) = path.get(path.len() - LONGEST_PATH..)
        && let Some((_, tail)) = tail.split_once('/')
    {
        return format!("…/{}", file_path(tail));
    }
    let plain = !path.is_empty()
        && path.len() <= 100
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-@+$()[], ".contains(&byte));
    if plain { path.into() } else { quoted(path) }
}

pub(crate) fn bytes(size: usize) -> String {
    #[allow(clippy::cast_precision_loss, reason = "a source is some megabytes")]
    let kilobytes = size as f64 / 1024.0;
    format!("{kilobytes:.1} KB")
}

/// The files by their directories.
fn tree(files: &[(String, usize)]) -> Vec<String> {
    let mut by_directory: BTreeMap<&str, Vec<(&str, usize)>> = BTreeMap::new();
    for (path, size) in files {
        let (directory, name) = path.rsplit_once('/').unwrap_or((".", path));
        by_directory
            .entry(directory)
            .or_default()
            .push((name, *size));
    }
    let lines = |(directory, files): (&str, Vec<(&str, usize)>)| {
        let title = format!("  {}/", file_path(directory));
        let file =
            |(name, size): (&str, usize)| format!("    {}  {}", file_path(name), bytes(size));
        [title]
            .into_iter()
            .chain(files.into_iter().map(file))
            .collect::<Vec<_>>()
    };
    by_directory.into_iter().flat_map(lines).collect()
}

/// The titles and the rows as lines.
pub(crate) fn lines(all: Vec<String>) -> Vec<Line> {
    all.into_iter().map(Line::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abi_is_counted_by_what_its_items_do() {
        let abi = json!([
            { "type": "constructor", "inputs": [] },
            { "type": "function", "name": "total", "stateMutability": "view", "inputs": [], "outputs": [{ "type": "uint256" }] },
            { "type": "function", "name": "swap", "stateMutability": "nonpayable", "outputs": [], "inputs": [
                { "type": "tuple", "internalType": "struct IPool.Key", "components": [] },
                { "type": "tuple[]", "internalType": "struct Leg[]", "components": [] },
                { "type": "bytes" },
            ] },
            { "type": "event", "name": "Added", "inputs": [{ "type": "address" }] },
            { "type": "error", "name": "Evil\nread  9", "inputs": [] },
        ]);
        assert_eq!(
            summary(&abi, 400),
            [
                "read     1  total()(uint256)",
                "write    1  swap(Key,Leg[],bytes)",
                "events   1  Added(address)",
                "errors   1  \"Evil\\u{a}read  9\"()",
            ]
        );
        assert_eq!(telling_function(&SourcePart::Abi(abi)), Some("swap"));
        let many: Vec<Value> = (0..200)
            .map(|at| json!({ "type": "error", "name": format!("E{at}"), "inputs": [] }))
            .collect();
        let many = summary(&json!(many), 300);
        assert!(many.concat().len() < 400, "{many:?}");
        assert!(many[3].ends_with(" more"), "{many:?}");
    }
}
