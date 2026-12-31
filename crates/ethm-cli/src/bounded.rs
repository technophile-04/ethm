//! An answer cut to a size, for a reader that pays for each character.
//!
//! What goes first is detail, and what stays longest is what a reader must
//! not miss: counts, then what is wrong, then how much there is of it. Every
//! cut is said where it was made. A list `x` that lost elements has their
//! number beside it, in `x_left_out`, and the answer says so: `truncated` is
//! true, or `left_out` has words where an answer has that member.

use serde_json::{Value, json};

/// Lists that say something is wrong or has changed. They are cut last, and
/// never to nothing.
const WARNINGS: [&str; 4] = ["contradictions", "upgrades", "checks", "slot_checks"];
/// What describes the code of an account. It goes last of all that is no
/// warning, the first of these first: `source` and `inspect` have it again.
const DESCRIPTIONS: [&str; 4] = ["proxy_source", "source", "layout", "code"];
/// What says how much there is, and of what kind an answer is.
/// Each of `blocks` has counts of its own.
const COUNTS: [&str; 6] = [
    "kind",
    "coverage",
    "check_counts",
    "folded",
    "block",
    "blocks",
];
/// What an answer says that has hardly room to say it.
const ASK: &str = "ask with all";
/// The characters of `null` and of `"_left_out":1,`.
const MARK: usize = 20;
/// A part of an answer is worth cutting when it has more characters.
const LONG: usize = 200;

/// `answer` in at most `room` characters. What it is an answer of and its
/// counts are there where they fit in that, and in any room there is that
/// something is not. A command in `next` has its handles in `refs`, and
/// the handles that `text` shows go last of all. A Fact is there whole or not
/// at all, and a long string is there whole or null.
pub(crate) fn bounded(mut answer: Value, room: usize, text: &str) -> Value {
    let is_over = |answer: &Value| answer.to_string().len() > room;
    if !is_over(&answer) {
        return answer;
    }
    match answer.get_mut("left_out") {
        Some(left_out) => *left_out = json!("parts of data: ask with all for the whole of it"),
        None => answer["truncated"] = json!(true),
    }
    drop_matched(&mut answer["data"]);
    while is_over(&answer) && cut(&mut answer["data"], false) {}
    while is_over(&answer) && fold(&mut answer["data"], true) {}
    while is_over(&answer) && cut(&mut answer["data"], true) {}
    while is_over(&answer) && fold(&mut answer["data"], false) {}
    // What an answer says beside its data. The notes on its trust go before
    // the handles, which a later call can use.
    if let Some(trust) = answer.get_mut("trust") {
        let over = trust.to_string().len();
        let rest = room.saturating_sub(answer.to_string().len() - over);
        drop_last(&mut answer["trust"], "notes", rest);
    }
    for name in DESCRIPTIONS {
        let is_there = answer["data"].get(name).is_some_and(Value::is_object);
        if is_there && is_over(&answer) {
            answer["data"][name] = Value::Null;
            leave_out(&mut answer["data"], name, 1);
        }
    }
    // A next command goes with its handles, and no sooner than the handles
    // that none of them has.
    while is_over(&answer) {
        let shown = [&handles_of_next(&answer)[..], &handles(text)].concat();
        if !pop_ref(&mut answer, &shown) && !pop_next(&mut answer) {
            break;
        }
    }
    // Then a part of the data at a time, the longest first. How much there is
    // of what is wrong or dark stays in any room.
    while is_over(&answer) && blank(&mut answer["data"]) {}
    while is_over(&answer) && pop_ref(&mut answer, &[]) {}
    for squeeze in [drop_blank, drop_origin, drop_uncounted, drop_all] {
        if is_over(&answer) {
            squeeze(&mut answer);
        }
    }
    answer
}

/// Takes out the members of the data that are gone, and those that say so of
/// each. One number says how many went.
fn drop_blank(answer: &mut Value) {
    drop_members(&mut answer["data"], |name, value, has_mark| {
        (value.is_null() || value == &json!([])) && has_mark || name.ends_with("_left_out")
    });
}

/// Takes out which node said it, and all but the number of its block.
fn drop_origin(answer: &mut Value) {
    if let Some(at) = answer.get_mut("at").and_then(Value::as_object_mut) {
        at.retain(|name, _| name == "block");
    }
    if let Some(trust) = answer.get_mut("trust").and_then(Value::as_object_mut) {
        trust.retain(|name, _| name == "values" || name == "names");
    }
    answer["left_out"] = json!(ASK);
}

/// Leaves only the counts of the data.
fn drop_uncounted(answer: &mut Value) {
    drop_members(&mut answer["data"], |name, _, _| !COUNTS.contains(&name));
}

/// Leaves only that there is an answer, and more of it than this.
fn drop_all(answer: &mut Value) {
    let is_ok = answer.get("ok").cloned().unwrap_or(json!(true));
    *answer = json!({ "ok": is_ok, "left_out": ASK });
}

/// Takes the members out that `goes` says yes to, by name, value and whether a
/// count beside it says that something is gone. `members_left_out` says how
/// many went, without the counts. What is wrong is never one of them.
fn drop_members(data: &mut Value, goes: impl Fn(&str, &Value, bool) -> bool) {
    let Some(members) = data.as_object_mut() else {
        return;
    };
    let marks: Vec<String> = members.keys().cloned().collect();
    let has_mark = |name: &str| marks.contains(&format!("{name}_left_out"));
    let mut gone = 0;
    members.retain(|name, value| {
        let warns = WARNINGS.contains(&name.strip_suffix("_left_out").unwrap_or(name));
        let is_gone = !warns && goes(name, value, has_mark(name));
        gone += usize::from(is_gone && !name.ends_with("_left_out"));
        !is_gone
    });
    leave_out(data, "members", gone);
}

/// The text of an answer without the handles that its object lost when it was
/// cut from `whole`, and without the next commands that need one.
pub(crate) fn without_lost(text: &str, whole: &Value, cut: &Value) -> String {
    let is_gone = |handle: &String| {
        let has_it = |answer: &Value| answer["refs"].get(handle).is_some();
        has_it(whole) && !has_it(cut)
    };
    let gone: Vec<String> = handles(text).into_iter().filter(is_gone).collect();
    if gone.is_empty() {
        return text.into();
    }
    let mut kept = String::new();
    for line in text.lines() {
        if let Some(commands) = line.strip_prefix("next ") {
            let has_all = |it: &&str| !handles(it).iter().any(|it| gone.contains(it));
            let commands: Vec<&str> = commands.trim().split(" · ").filter(has_all).collect();
            if !commands.is_empty() {
                kept += &format!("next     {}\n", commands.join(" · "));
            }
            continue;
        }
        let words = line.split(' ');
        let words = words.filter(|word| !handles(word).iter().any(|it| gone.contains(it)));
        kept += &words.collect::<Vec<_>>().join(" ");
        kept.push('\n');
    }
    kept
}

/// The handles in some text, such as `@c1`.
fn handles(text: &str) -> Vec<String> {
    let after = text.split('@').skip(1).filter_map(|after| {
        let name = after.split(|it: char| !it.is_ascii_alphanumeric()).next()?;
        let digits = name.trim_start_matches(|it: char| it.is_ascii_alphabetic());
        let is_handle = digits.len() < name.len() && digits.parse::<u64>().is_ok();
        is_handle.then(|| format!("@{name}"))
    });
    after.collect()
}

/// The handles in the commands that go on from an answer.
fn handles_of_next(answer: &Value) -> Vec<String> {
    let next = answer.get("next").and_then(Value::as_array);
    let commands = next.into_iter().flatten().filter_map(Value::as_str);
    commands.flat_map(handles).collect()
}

/// Takes the last handle out of `refs` that is not one of these.
fn pop_ref(answer: &mut Value, but: &[String]) -> bool {
    let Some(refs) = answer.get_mut("refs").and_then(Value::as_object_mut) else {
        return false;
    };
    let number = |key: &str| {
        key.trim_start_matches(|it: char| !it.is_ascii_digit())
            .len()
    };
    let last = refs.keys().filter(|key| !but.contains(key));
    let last = last
        .max_by_key(|key| (number(key), (*key).clone()))
        .cloned();
    let is_gone = last.is_some_and(|last| refs.remove(&last).is_some());
    leave_out(answer, "refs", usize::from(is_gone));
    is_gone
}

fn pop_next(answer: &mut Value) -> bool {
    let next = answer.get_mut("next").and_then(Value::as_array_mut);
    next.is_some_and(|next| next.pop().is_some())
}

/// Takes the longest member out of an object whose lists were all cut before.
/// Its counts stay.
fn blank(data: &mut Value) -> bool {
    let Some(members) = data.as_object() else {
        return false;
    };
    // The number beside it takes some room too.
    let gains = |(name, value): &(&String, &Value)| {
        let is_list = value.is_array() && !are_folded(name, value);
        let is_count = name.ends_with("_left_out") || (COUNTS.contains(&name.as_str()) && !is_list);
        let size = value.to_string().len();
        (!is_count && size > name.len() + MARK).then(|| (size, (*name).clone()))
    };
    let Some((_, name)) = members.iter().filter_map(|it| gains(&it)).max() else {
        return false;
    };
    let number = data[&name].as_array().map_or(1, Vec::len);
    data[&name] = Value::Null;
    leave_out(data, &name, number);
    true
}

/// Takes the last ones out of a list of `holder` until all of it is in `room`.
fn drop_last(holder: &mut Value, list: &str, room: usize) {
    while holder.to_string().len() > room {
        let is_gone = match holder.get_mut(list) {
            Some(Value::Array(items)) => items.pop().is_some(),
            _ => false,
        };
        if !is_gone {
            return;
        }
        leave_out(holder, list, 1);
    }
}

/// The elements a list has here and those it lost.
fn count(holder: &Value, list: &str) -> u64 {
    let here = holder[list].as_array().map_or(0, Vec::len) as u64;
    here + holder[format!("{list}_left_out")].as_u64().unwrap_or(0)
}

fn leave_out(holder: &mut Value, list: &str, number: usize) {
    if number > 0 {
        let member = format!("{list}_left_out");
        let before = holder[&member].as_u64().unwrap_or(0);
        holder[member] = json!(before + number as u64);
    }
}

/// Takes out the standard events that agree with their writes. The ones that
/// do not are the reason to look, and `check_counts` has both.
fn drop_matched(data: &mut Value) {
    // Indexing would write a `checks` where there is none.
    let Some(checks) = data.get_mut("checks").and_then(Value::as_array_mut) else {
        return;
    };
    let all = checks.len();
    checks.retain(|check| check["verdict"] != "matched");
    let gone = all - checks.len();
    leave_out(data, "checks", gone);
}

/// Cuts the part that takes the most room to half. `false` when nothing is
/// left to cut.
fn cut(data: &mut Value, with_warnings: bool) -> bool {
    let Some(at) = longest(data, "", "", with_warnings) else {
        return false;
    };
    let Some(part) = data.pointer_mut(&at) else {
        return false;
    };
    let gone = match part {
        Value::Array(items) => {
            let before = items.len();
            items.truncate(before / 2);
            before - items.len()
        }
        Value::Object(entries) => {
            let kept = entries.len() / 2;
            let gone = entries.len() - kept;
            *entries = std::mem::take(entries).into_iter().take(kept).collect();
            gone
        }
        text => {
            *text = Value::Null;
            0
        }
    };
    if let Some((holder, name)) = at.rsplit_once('/')
        && let Some(holder) = data.pointer_mut(holder)
        && holder.is_object()
    {
        leave_out(holder, &name.replace("~1", "/").replace("~0", "~"), gone);
    }
    true
}

/// Where the part to cut is, as a JSON Pointer: on the way down through the
/// largest parts, the first list that no single element accounts for. `name`
/// is the member that holds `value`.
fn longest(value: &Value, at: &str, name: &str, with_warnings: bool) -> Option<String> {
    let size = |value: &Value| value.to_string().len();
    let whole = size(value);
    if whole <= LONG {
        return None;
    }
    let (is_list, parts): (bool, Vec<(String, &Value)>) = match value {
        Value::Array(items) => {
            let parts = items.iter().enumerate();
            let parts = parts.map(|(position, item)| (position.to_string(), item));
            (true, parts.collect())
        }
        Value::Object(entries) => {
            // One with an entry for each account is a list by another name.
            let is_list = entries
                .keys()
                .next()
                .is_some_and(|key| key.starts_with("0x"));
            let parts = entries.iter().map(|(key, value)| (key.clone(), value));
            (is_list, parts.collect())
        }
        Value::String(_) => return Some(at.into()),
        _ => return None,
    };
    if WARNINGS.contains(&name) {
        return (with_warnings && parts.len() > 1).then(|| at.into());
    }
    let is_list = is_list && !are_folded(name, value);
    let mut parts: Vec<_> = parts
        .into_iter()
        .map(|(key, part)| (size(part), key, part))
        .collect();
    parts.sort_by_key(|(size, ..)| std::cmp::Reverse(*size));
    let is_even = parts.first().is_none_or(|(size, ..)| size * 2 <= whole);
    if is_list && (name == "facts" || is_even) {
        return Some(at.into());
    }
    parts
        .into_iter()
        .find_map(|(_, key, part)| {
            let member = key.replace('~', "~0").replace('/', "~1");
            longest(part, &format!("{at}/{member}"), &key, with_warnings)
        })
        .or_else(|| is_list.then(|| at.into()))
}

/// Whether a member holds blocks that each have counts of their own. They are
/// folded and not cut, so that no Dark Write goes without a word. Blocks that
/// a node told of have none, and are a list as any other.
fn are_folded(name: &str, value: &Value) -> bool {
    name == "blocks"
        && value
            .get(0)
            .is_some_and(|block| block.get("coverage").is_some())
}

/// Takes half of the blocks out of a `tail`, the last ones, and adds what
/// they had to the counts in `folded`. With `only_quiet`, a block with
/// something wrong or upgraded in it stays.
fn fold(data: &mut Value, only_quiet: bool) -> bool {
    let warns = |block: &Value| {
        block["failed_checks"].as_u64() != Some(0)
            || count(block, "upgrades") > 0
            || count(block, "contradictions") > 0
    };
    let blocks = data.get_mut("blocks");
    let blocks = blocks.filter(|blocks| are_folded("blocks", blocks));
    let Some(blocks) = blocks.and_then(Value::as_array_mut) else {
        return false;
    };
    let can_go: Vec<usize> = (1..blocks.len())
        .filter(|position| !(only_quiet && warns(&blocks[*position])))
        .collect();
    if can_go.is_empty() {
        return false;
    }
    let going = &can_go[can_go.len() / 2..];
    let gone: Vec<Value> = going
        .iter()
        .rev()
        .map(|position| blocks.remove(*position))
        .collect();

    let folded = &mut data["folded"];
    let add = |sum: &mut Value, more: u64| *sum = json!(sum.as_u64().unwrap_or(0) + more);
    for block in gone {
        let number = block["number"].as_u64().unwrap_or(0);
        let ends = [
            folded["first"]
                .as_u64()
                .map_or(number, |first| first.min(number)),
            folded["last"]
                .as_u64()
                .map_or(number, |last| last.max(number)),
        ];
        folded["first"] = json!(ends[0]);
        folded["last"] = json!(ends[1]);
        add(&mut folded["blocks"], 1);
        for class in ["writes", "named", "located", "dark"] {
            let writes = block["coverage"][class].as_u64().unwrap_or(0);
            add(&mut folded["coverage"][class], writes);
        }
        let failed = block["failed_checks"].as_u64().unwrap_or(0);
        add(&mut folded["failed_checks"], failed);
        for list in ["upgrades", "contradictions"] {
            add(&mut folded[list], count(&block, list));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ethm_core::{HintSet, LayoutSet, Prestate, decode};

    use super::*;
    use crate::{block, json, scope::Scope};

    /// What a tool with the default cap may give.
    const ROOM: usize = 4_000;

    fn fact() -> Value {
        json!({ "id": "f".repeat(300), "path": vec!["a step"; 50] })
    }

    fn answer(data: Value) -> Value {
        json!({ "data": data, "truncated": false })
    }

    /// An answer of the told path has a member of its own for what is not
    /// there.
    #[test]
    fn an_answer_says_that_it_was_cut_where_it_says_such_things() {
        let whole = json!({ "data": { "calls": vec!["a call"; 200] }, "left_out": null });
        let cut = bounded(whole, 1_000, "");
        assert!(cut["left_out"].is_string() && cut.get("truncated").is_none());
        assert_eq!(count(&cut["data"], "calls"), 200);
    }

    /// A null alone would say that nobody has the source.
    #[test]
    fn a_description_that_is_gone_is_said_to_be_gone() {
        let whole = answer(json!({
            "source": { "name": "S".repeat(100), "files": 3 },
            "code": { "hash": "0x01" },
            "layout": null,
            "upgrades": [{ "before": "b".repeat(150), "after": "a".repeat(150) }],
        }));
        let room = whole.to_string().len() - 50;
        let cut = bounded(whole, room, "");
        assert!(cut.to_string().len() <= room, "{cut}");
        assert_eq!(cut["data"]["source"], Value::Null);
        assert_eq!(cut["data"]["source_left_out"], 1);
        assert_eq!(cut["data"]["code"]["hash"], "0x01");
        assert!(cut["data"].get("layout_left_out").is_none());
        assert_eq!(count(&cut["data"], "upgrades"), 1);
    }

    /// The notes and the handles are no part of the data, and can take more
    /// room than all of it.
    #[test]
    fn what_stands_beside_the_data_is_held_to_the_room_too() {
        let notes = vec![json!({ "text": "n".repeat(300), "untrusted": true }); 6];
        let refs: serde_json::Map<String, Value> = (1..=60)
            .map(|number| (format!("@c{number}"), json!(format!("0x{number:040x}"))))
            .collect();
        let whole = json!({
            "trust": { "values": "rpc", "notes": notes },
            "data": { "calls": vec!["a call"; 200] },
            "refs": refs,
            "left_out": null,
        });
        for room in [500, 1_000, 2_000, ROOM] {
            let cut = bounded(whole.clone(), room, "");
            let size = cut.to_string().len();
            assert!(size <= room, "{size} of {room}: {cut}");
            assert_eq!(cut["trust"]["values"], "rpc");
            assert_eq!(count(&cut["trust"], "notes"), 6);
            let refs = cut["refs"].as_object().unwrap();
            let gone = cut["refs_left_out"].as_u64().unwrap_or(0);
            assert_eq!(refs.len() as u64 + gone, 60);
            assert!(refs.is_empty() || refs.contains_key("@c1"), "{cut}");
        }
    }

    /// A command whose handle names nothing is no use to anybody.
    #[test]
    fn a_next_command_goes_with_its_handles() {
        let refs: serde_json::Map<String, Value> = (1..=12)
            .map(|number| (format!("@c{number}"), json!(format!("0x{number:040x}"))))
            .collect();
        let whole = json!({
            "data": {
                "kind": "transaction",
                "coverage": { "writes": 20, "dark": 3 },
                "contradictions": ["a", "b"],
                "from": { "address": "0x".to_owned() + &"1".repeat(40), "name": null },
                "call": { "data": "d".repeat(150), "function": null },
                "hash": "0x".to_owned() + &"2".repeat(64),
            },
            "refs": refs,
            "next": ["ethm show @c12 --writes", "ethm inspect @c11"],
            "left_out": null,
        });
        let mut had_next = [false; 3];
        for room in (330..1_500).step_by(10) {
            let cut = bounded(whole.clone(), room, "");
            assert!(cut.to_string().len() <= room, "{room}: {cut}");
            let next = cut["next"].as_array().unwrap();
            had_next[next.len()] = true;
            for handle in next.iter().zip(["@c12", "@c11"]) {
                assert!(cut["refs"][handle.1].is_string(), "{room}: {cut}");
            }
            assert_eq!(cut["data"]["coverage"]["dark"], 3);
            assert_eq!(cut["data"]["kind"], "transaction");
            assert_eq!(count(&cut["data"], "contradictions"), 2);
        }
        assert_eq!(had_next, [true; 3]);
    }

    /// The members around the data alone are more than a small room has.
    #[test]
    fn no_room_is_too_small() {
        let hash = "0x".to_owned() + &"2".repeat(64);
        let whole = json!({
            "ok": true,
            "ethm": "0.0.0",
            "verb": "logs",
            "at": { "block": "26751240", "hash": hash, "time": null, "final": true },
            "trust": { "values": "rpc", "names": "abi", "node": "https://a.node", "notes": [] },
            "data": {
                "kind": "logs",
                "contradictions": ["a", "b"],
                "groups": vec![json!({ "key": hash }); 9],
                "net": { "accounts": vec![&hash; 9] },
                "blocks": { "from": "1", "to": "2" },
                "count": 9,
            },
            "refs": { "@c1": hash },
            "next": ["ethm show @c1"],
            "left_out": null,
        });
        let mut had = [0; 2];
        for room in 45..1_500 {
            let cut = bounded(whole.clone(), room, "");
            assert!(cut.to_string().len() <= room, "{room}: {cut}");
            assert!(cut["left_out"].is_string() && cut["ok"] == true, "{cut}");
            if cut["data"].is_object() {
                assert_eq!(cut["data"]["kind"], "logs", "{room}: {cut}");
                assert_eq!(count(&cut["data"], "contradictions"), 2, "{cut}");
                assert_eq!(cut["trust"]["values"], "rpc");
                had[0] += 1;
            }
            had[1] += usize::from(cut["data"]["members_left_out"].is_number());
        }
        assert!(had[0] > 1_000 && had[1] > 0, "{had:?}");
    }

    /// The two forms of an answer have the same handles.
    #[test]
    fn a_text_loses_the_handles_that_its_object_lost() {
        let text = "mainnet Pool 0x01…02 @c1 at block 5\n@v2 f()  1 @c12, 2\n\
                    next     ethm show @c1 · ethm why @v2\n";
        assert_eq!(handles(text), ["@c1", "@v2", "@c12", "@c1", "@v2"]);
        assert!(handles("a@b.c @ @1 @c").is_empty());
        let refs = |refs: Value| json!({ "refs": refs });
        let all = refs(json!({ "@c1": "", "@v2": "", "@c12": "" }));
        assert_eq!(without_lost(text, &all, &all), text);
        // One that the whole object did not have is no loss.
        let none = refs(json!({}));
        assert_eq!(without_lost(text, &none, &none), text);
        let one = without_lost(text, &all, &refs(json!({ "@c1": "" })));
        let of_one = "mainnet Pool 0x01…02 @c1 at block 5\nf()  1 2\nnext     ethm show @c1\n";
        assert_eq!(one, of_one);
        assert!(!without_lost(text, &all, &refs(json!({}))).contains(['@', '·']));
    }

    #[test]
    fn a_small_answer_is_untouched() {
        let small = answer(json!({ "facts": [1, 2], "checks": [{ "verdict": "matched" }] }));
        assert_eq!(bounded(small.clone(), 1_000, ""), small);
    }

    /// 686 writes, and 126 events that matched them, which alone are eight
    /// times the room.
    #[test]
    fn a_real_block_fits_with_its_counts() {
        let file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/blocks/sepolia-12443005-geth.json");
        let Ok(block) = block::load(&file) else {
            panic!("the fixture does not load");
        };
        let layouts = LayoutSet::empty();
        let stream = decode(
            &block.input,
            &layouts,
            &HintSet::default(),
            &Prestate::empty(),
        );
        let scope = Scope::recorded(&block, &layouts, &stream, None);
        let whole = json::recorded(&scope, stream.hash(), None);
        assert!(whole["data"]["checks"].to_string().len() > 6 * ROOM);

        let mut cut = bounded(whole.clone(), ROOM, "");
        let size = cut.to_string().len();
        assert!(size <= ROOM, "{size}");
        assert_eq!(cut["truncated"], true);
        for same in ["coverage", "check_counts", "stream_hash", "block"] {
            assert_eq!(cut["data"][same], whole["data"][same], "{same}");
        }
        assert_eq!(cut["data"]["coverage"]["writes"], 686);
        assert_eq!(cut["data"]["check_counts"]["matched"], 126);
        for list in ["facts", "checks"] {
            assert_eq!(count(&cut["data"], list), count(&whole["data"], list));
        }
        let facts = cut["data"]["facts"].as_array().unwrap();
        assert!(!facts.is_empty());
        assert_eq!(
            facts[..],
            whole["data"]["facts"].as_array().unwrap()[..facts.len()]
        );

        // One event with no write stays when all that matched are gone.
        let mut wrong = whole;
        wrong["data"]["checks"][77]["verdict"] = json!("log_without_write");
        cut = bounded(wrong.clone(), ROOM, "");
        assert!(cut.to_string().len() <= ROOM);
        assert_eq!(cut["data"]["checks"], json!([wrong["data"]["checks"][77]]));
    }

    /// As many blocks as a `tail` gives, each full. The one with an upgrade
    /// and the one with a failed check stay, and no write goes uncounted.
    #[test]
    fn blocks_are_folded_into_counts_and_never_dropped() {
        let hash = "0x".to_owned() + &"ab".repeat(32);
        let blocks: Vec<Value> = (100..132)
            .map(|number| {
                json!({
                    "number": number,
                    "hash": hash,
                    "transactions": vec![hash.clone(); 40],
                    "coverage": { "writes": 20, "named": 5, "located": 5, "dark": 10 },
                    "facts": vec![fact(); 20],
                    "failed_checks": u32::from(number == 120) * 3,
                    "upgrades": if number == 110 { vec!["an upgrade"] } else { vec![] },
                    "contradictions": [],
                })
            })
            .collect();
        let cut = bounded(answer(json!({ "blocks": blocks })), ROOM, "");
        assert!(cut.to_string().len() <= ROOM, "{cut}");
        let left = cut["data"]["blocks"].as_array().unwrap();
        let numbers: Vec<u64> = left
            .iter()
            .map(|one| one["number"].as_u64().unwrap())
            .collect();
        assert!(
            numbers.contains(&110) && numbers.contains(&120),
            "{numbers:?}"
        );
        let folded = &cut["data"]["folded"];
        assert_eq!(folded["blocks"].as_u64().unwrap() as usize + left.len(), 32);
        assert_eq!(folded["last"], 131);
        let writes: u64 = left
            .iter()
            .map(|one| one["coverage"]["writes"].as_u64().unwrap())
            .sum();
        assert_eq!(
            folded["coverage"]["writes"].as_u64().unwrap() + writes,
            32 * 20
        );
        for block in left {
            assert_eq!(count(block, "facts"), 20);
        }
    }

    /// Nothing but warnings, and too many: some are there, and how many
    /// there were.
    #[test]
    fn warnings_go_last_and_are_counted() {
        let warnings = vec![json!({ "kind": "x".repeat(90) }); 400];
        let cut = bounded(
            answer(json!({
                "facts": vec![fact(); 5],
                "contradictions": warnings,
                "names": { "0x01": "a".repeat(150), "0x02": "b".repeat(150) },
            })),
            ROOM,
            "",
        );
        assert!(cut.to_string().len() <= ROOM);
        assert_eq!(cut["data"]["facts"], json!([]));
        assert!(!cut["data"]["contradictions"].as_array().unwrap().is_empty());
        assert_eq!(count(&cut["data"], "contradictions"), 400);

        // Every block has one, so blocks with warnings are folded too.
        let block = |number: u64| {
            json!({
                "number": number, "failed_checks": 1, "coverage": { "writes": 1 },
                "upgrades": vec!["u".repeat(150); 4], "contradictions": [], "facts": [],
            })
        };
        let blocks: Vec<Value> = (0..32).map(block).collect();
        let cut = bounded(answer(json!({ "blocks": blocks })), 1_500, "");
        assert!(cut.to_string().len() <= 1_500, "{cut}");
        let left = cut["data"]["blocks"].as_array().unwrap();
        let upgrades: u64 = left.iter().map(|one| count(one, "upgrades")).sum();
        assert_eq!(
            cut["data"]["folded"]["upgrades"].as_u64().unwrap() + upgrades,
            128
        );
    }

    /// A type name of a Layout File is a member too, and may have any
    /// character in it.
    #[test]
    fn a_member_with_a_slash_or_a_tilde_is_found() {
        let cut = bounded(
            answer(json!({ "types": { "t_struct(a/b~1)": { "members": vec!["m"; 900] } } })),
            1_000,
            "",
        );
        assert!(cut.to_string().len() <= 1_000, "{cut}");
        assert_eq!(
            count(&cut["data"]["types"]["t_struct(a/b~1)"], "members"),
            900
        );
        let cut = bounded(answer(json!({ "a/b~1": vec!["m"; 900] })), 1_000, "");
        assert_eq!(count(&cut["data"], "a/b~1"), 900);
        // What an answer did not have it does not get.
        let members: Vec<&String> = cut["data"].as_object().unwrap().keys().collect();
        assert_eq!(members, ["a/b~1", "a/b~1_left_out"]);
    }
}
