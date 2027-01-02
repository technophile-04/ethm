//! What the tools are, and how a call becomes a command.
//!
//! A tool is a row in a table. The arguments of a call are written as the
//! words of a command line and read by the grammar in `args`, so a tool takes
//! what its command takes and refuses what it refuses. An option is always
//! one word, `--name=value`, and a target always stands after `--`: no value
//! can turn into an option. An argument that is in no row does not exist, and
//! no row has one that reads a file or names a node.

use std::{
    collections::BTreeSet,
    hash::{BuildHasher, RandomState},
};

use clap::Parser;
use serde_json::{Map, Value, json};

use super::Fault;
use crate::{
    args::{Cli, Command, Globals, Reading, ToolSet},
    ask::{self, Ask, Kept},
    bounded::{bounded, without_lost},
    failure::Failure,
    json as object, skills, words,
};

/// The most commands of one batch.
const STEPS: usize = 8;
/// The room for the text of a whole batch, in answers.
const BATCH_ANSWERS: usize = 4;
/// The room for the text of one `inspect`, in answers. Its command has no
/// cap, and a host has to know how much can come.
const INSPECT_ANSWERS: usize = 4;
/// The room of the object beside a text, in characters for each character
/// the text may have. It holds the facts the text shows, and it is what a
/// host may put before its model too.
const OBJECT: usize = 4;

/// The `session` of a call that wants one nobody has used.
const NEW: &str = "new";

/// What a value is in JSON, and how it is written in a command.
#[derive(Clone, Copy)]
enum Kind {
    Text,
    Texts,
    Count,
    Switch,
    OneOf(&'static [&'static str]),
}

/// One argument of a tool. Its name with `-` for `_` is the option of the
/// command, unless it has a place.
struct Arg {
    name: &'static str,
    kind: Kind,
    is_placed: bool,
    about: &'static str,
}

const fn placed(name: &'static str, kind: Kind, about: &'static str) -> Arg {
    Arg {
        name,
        kind,
        is_placed: true,
        about,
    }
}

const fn option(name: &'static str, kind: Kind, about: &'static str) -> Arg {
    Arg {
        name,
        kind,
        is_placed: false,
        about,
    }
}

const NETWORK: Arg = option("network", Kind::OneOf(&["mainnet", "sepolia", "hoodi"]), "");
/// For what a node tells of any chain.
const CHAIN: Arg = option("network", Kind::Text, "base or chain id");
const SESSION: Arg = option("session", Kind::Text, "");
const BLOCK: Arg = option("block", Kind::Text, "number, hash or latest-10");
const LAST: Arg = option("last", Kind::Text, "blocks or 10m");
const ALL: Arg = option("all", Kind::Switch, "");
const WRITES: Arg = option("writes", Kind::Switch, "proven writes");
const DELTA: Arg = option("delta", Kind::Switch, "only what is new");
const STRICT: Arg = option(
    "strict",
    Kind::OneOf(&["dark", "unnamed", "unverified"]),
    "",
);

/// A command as a tool.
struct Tool {
    command: &'static str,
    about: &'static str,
    args: &'static [Arg],
    /// How many of the first arguments have to be there.
    needs: usize,
}

const CORE: [Tool; 9] = [
    Tool {
        command: "show",
        about: "What is this? With writes, what a transaction or block wrote.",
        args: &[
            placed(
                "target",
                Kind::Text,
                "address, ENS name, label, tx, block or @handle",
            ),
            WRITES,
            option("check_slot", Kind::Texts, "SLOT=NAME"),
            option("history", Kind::Count, "wallet txs"),
            CHAIN,
            SESSION,
            BLOCK,
            STRICT,
            ALL,
        ],
        needs: 1,
    },
    Tool {
        command: "call",
        about: "Decoded outputs, or why it reverted.",
        args: &[
            placed("target", Kind::Text, "contract, label or @v1"),
            placed("function", Kind::Text, "name or name(types)(returns)"),
            placed("args", Kind::Texts, "10ether, [1,2], USDC"),
            option("calls", Kind::Texts, "or one batch: \"USDC decimals\""),
            option("from", Kind::Text, ""),
            option("unit", Kind::Texts, "OUTPUT=TOKEN"),
            CHAIN,
            SESSION,
            BLOCK,
            STRICT,
            ALL,
        ],
        needs: 0,
    },
    Tool {
        command: "sim",
        about: "What would a transaction do? Moves, approvals, writes or the revert. Never sent.",
        args: &[
            placed("target", Kind::Text, "contract, label or @v1"),
            placed("function", Kind::Text, ""),
            placed("args", Kind::Texts, ""),
            option("from", Kind::Text, ""),
            option("value", Kind::Text, "0.1ether"),
            option("to", Kind::Text, "for data"),
            option("data", Kind::Text, ""),
            option("tx", Kind::Text, "signed hex"),
            option(
                "override",
                Kind::Texts,
                "balance:ADDR=1ether, slot:ADDR:SLOT=1, USDC.balanceOf(ADDR)=1e6",
            ),
            option("writes", Kind::Switch, "list each"),
            CHAIN,
            SESSION,
            BLOCK,
            STRICT,
            ALL,
        ],
        needs: 0,
    },
    Tool {
        command: "logs",
        about: "What did contracts emit?",
        args: &[
            placed("what", Kind::Texts, "contracts, then event"),
            LAST,
            option("from", Kind::Text, "block or -50"),
            option("to", Kind::Text, ""),
            option("where", Kind::Texts, "FIELD=VALUE"),
            option("involving", Kind::Text, "account"),
            option("group", Kind::Texts, "fields or contract"),
            option("net", Kind::Switch, "by account"),
            option("tx", Kind::Switch, ""),
            option("top", Kind::Count, ""),
            option("by", Kind::Text, "field or count"),
            CHAIN,
            SESSION,
            BLOCK,
            STRICT,
            ALL,
        ],
        needs: 0,
    },
    Tool {
        command: "diff",
        about: "What changed in a contract between two blocks?",
        args: &[
            placed("target", Kind::Text, "contract or @handle"),
            placed("range", Kind::Text, "AFTER..TO"),
            LAST,
            WRITES,
            DELTA,
            CHAIN,
            SESSION,
            STRICT,
            ALL,
        ],
        needs: 1,
    },
    Tool {
        command: "why",
        about: "What moved a view, why a tx reverted, or who made a write.",
        args: &[
            placed("target", Kind::Text, "contract, tx, @v1 or @w1"),
            placed("function", Kind::Text, "name or name(types)(returns)"),
            placed("args", Kind::Texts, ""),
            LAST,
            CHAIN,
            SESSION,
            BLOCK,
            STRICT,
            ALL,
        ],
        needs: 1,
    },
    Tool {
        command: "inspect",
        about: "Proven values of a contract, or all of a handle.",
        args: &[
            placed("target", Kind::Text, "contract, tx or @handle"),
            DELTA,
            CHAIN,
            SESSION,
            BLOCK,
            STRICT,
            ALL,
        ],
        needs: 1,
    },
    Tool {
        command: "source",
        about: "Files of the code a contract runs, or a part.",
        args: &[
            placed("contract", Kind::Text, "contract or @handle"),
            option("fn", Kind::Text, "function name"),
            option("file", Kind::Text, "path or its end"),
            option("lines", Kind::Text, "FROM-TO of file"),
            option("abi", Kind::Switch, ""),
            option("layout", Kind::Switch, ""),
            CHAIN,
            SESSION,
            BLOCK,
            STRICT,
            ALL,
        ],
        needs: 1,
    },
    Tool {
        command: "tail",
        about: "What happened since this session's last tail?",
        args: &[
            placed("contracts", Kind::Texts, "all if empty"),
            LAST,
            option("from", Kind::Text, "block"),
            WRITES,
            option("only", Kind::OneOf(&["named", "located", "dark"]), ""),
            CHAIN,
            SESSION,
            BLOCK,
            STRICT,
            ALL,
        ],
        needs: 0,
    },
];

const BATCH: &str = "ethm_batch";
const STATUS: &str = "ethm_status";
const SKILL: &str = "ethm_skill";

/// The hints that a host would not take for granted. Those about what a tool
/// destroys are for tools that write, and any tool may ask others unless it
/// says that it does not.
fn annotations(asks_a_chain: bool) -> Value {
    match asks_a_chain {
        true => json!({ "readOnlyHint": true }),
        false => json!({ "readOnlyHint": true, "openWorldHint": false }),
    }
}

impl Arg {
    fn schema(&self) -> Value {
        let mut schema = match self.kind {
            Kind::Text => json!({ "type": "string" }),
            Kind::Texts => json!({ "type": "array", "items": { "type": "string" } }),
            // One below zero is refused by the call.
            Kind::Count => json!({ "type": "integer" }),
            Kind::Switch => json!({ "type": "boolean" }),
            // The words say that it is a string.
            Kind::OneOf(words) => json!({ "enum": words }),
        };
        if !self.about.is_empty() {
            schema["description"] = json!(self.about);
        }
        schema
    }

    /// The value as words of a command: one for each, and none for a switch
    /// that is off.
    fn words(&self, value: &Value) -> Result<Vec<String>, Failure> {
        let wrong = |what: &str| Failure::usage(format!("`{}` is {what}", self.name));
        // A model writes a block as a number too. One that JSON cannot hold
        // whole is refused: it would be another number.
        let text = |value: &Value| match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) if !number.is_f64() => Some(number.to_string()),
            _ => None,
        };
        let values = match (self.kind, value) {
            (Kind::Switch, Value::Bool(false)) => return Ok(Vec::new()),
            (Kind::Switch, Value::Bool(true)) => return Ok(vec![self.flag()]),
            (Kind::Switch, _) => return Err(wrong("true or false")),
            (Kind::Texts, Value::Array(values)) => values
                .iter()
                .map(text)
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| wrong("a list of strings; write a large number as one"))?,
            (Kind::Texts, _) => return Err(wrong("a list of strings")),
            (Kind::Count, value) => match value.as_u64() {
                Some(count) => vec![count.to_string()],
                None => return Err(wrong("a whole number")),
            },
            (Kind::Text | Kind::OneOf(_), value) => {
                vec![text(value).ok_or_else(|| wrong("a string"))?]
            }
        };
        Ok(if self.is_placed {
            values
        } else {
            let flag = self.flag();
            values
                .iter()
                .map(|value| format!("{flag}={value}"))
                .collect()
        })
    }

    fn flag(&self) -> String {
        format!("--{}", self.name.replace('_', "-"))
    }
}

impl Tool {
    fn name(&self) -> String {
        format!("ethm_{}", self.command)
    }

    /// The tool for a list. It has no schema of its answer, and that is meant:
    /// a host puts the list before its model, 18 tokens for each tool would
    /// take the room of what the arguments are, and the skill says what is in
    /// every answer. It has no title either: `ethm_show` is what a person calls
    /// it, and "Show" says less.
    fn definition(&self) -> Value {
        let required = |names: &[&str]| json!(names);
        let args: Map<String, Value> = self
            .args
            .iter()
            .map(|arg| (arg.name.into(), arg.schema()))
            .collect();
        let needed: Vec<&str> = self.args[..self.needs].iter().map(|arg| arg.name).collect();
        let mut input = json!({
            "type": "object",
            "properties": args,
            "additionalProperties": false,
        });
        if !needed.is_empty() {
            input["required"] = required(&needed);
        }
        json!({
            "name": self.name(),
            "description": self.about,
            "inputSchema": input,
            "annotations": annotations(true),
        })
    }

    /// The command line of a call, read by the grammar of the commands.
    fn parse(&self, given: &Map<String, Value>) -> Result<Cli, Failure> {
        if let Some(name) = given
            .keys()
            .find(|name| self.args.iter().all(|arg| arg.name != name.as_str()))
        {
            return Err(Failure::usage(format!(
                "{} has no argument {}",
                self.name(),
                words::quoted(name)
            )));
        }
        let (mut options, mut places) = (Vec::new(), Vec::new());
        let mut left_out = None;
        for (position, arg) in self.args.iter().enumerate() {
            let value = given.get(arg.name).filter(|value| !value.is_null());
            let words = value.map(|value| arg.words(value)).transpose()?;
            let words = words.unwrap_or_default();
            if words.is_empty() {
                if position < self.needs {
                    return Err(Failure::usage(format!("`{}` is missing", arg.name)));
                }
                if arg.is_placed {
                    left_out = left_out.or(Some(arg.name));
                }
            } else if !arg.is_placed {
                options.extend(words);
            } else if let Some(before) = left_out {
                // The places are counted, so this value would be read as the
                // one that is not there.
                return Err(Failure::usage(format!(
                    "`{}` needs `{before}` too",
                    arg.name
                )));
            } else {
                places.extend(words);
            }
        }
        let start = ["ethm", self.command].map(String::from);
        let line = start.into_iter().chain(options).chain(["--".into()]);
        Cli::try_parse_from(line.chain(places)).map_err(|error| {
            let text = error.to_string();
            let first = text.split("\n\n").next().unwrap_or_default();
            let first = first.strip_prefix("error: ").unwrap_or(first);
            let words: Vec<&str> = first.split_whitespace().collect();
            Failure::usage(words.join(" "))
        })
    }

    /// What a call asks, with the options it runs with. Nothing is asked yet.
    fn read(&self, given: &Map<String, Value>, server: &Globals) -> Result<Question, Failure> {
        let cli = self.parse(given)?;
        if cli
            .globals
            .chain
            .as_ref()
            .is_some_and(|it| it.several().is_some())
        {
            return Err(Failure::usage(
                "`network` is one chain here: call the tool once for each".into(),
            ));
        }
        let globals = server.for_call(cli.globals)?;
        match cli.command {
            // A command reads the file of its user. A call has none.
            Command::Read(Reading::Sim { overrides, .. })
                if overrides.iter().any(|it| ask::code_in_a_file(it).is_some()) =>
            {
                Err(Failure::usage(
                    "code is written as hex here: code:<address>=0x…".into(),
                ))
            }
            Command::Read(reading) => Ok((reading, globals)),
            _ => Err(Failure::usage("no such tool".into())),
        }
    }
}

type Question = (Reading, Globals);

fn answer((reading, mut globals): Question) -> (Kept, Result<(), Failure>) {
    let room = globals.most_chars() * OBJECT;
    if matches!(reading, Reading::Inspect { .. }) && !globals.all {
        let whole = globals.usual_chars * INSPECT_ANSWERS;
        globals.max_chars.get_or_insert(whole);
    }
    let (mut kept, ended) = Ask::keep(&globals, reading);
    if ended.is_ok() {
        kept.object = object::neutral(kept.object);
        if !globals.all {
            let cut = bounded(kept.object.clone(), room, &kept.text);
            kept.text = without_lost(&kept.text, &kept.object, &cut);
            kept.object = cut;
        }
    }
    if !globals.all {
        // What is wrong with an answer is said in the same room.
        let most = globals.most_chars();
        let taken = ended.as_ref().err().map(|it| wrong(it.clone(), most));
        let taken = taken.map_or(0, |it| it.chars().count());
        kept.text = fitted(&kept.text, most.saturating_sub(taken));
    }
    (kept, ended)
}

/// The first lines of an answer that take no more than `room` characters, with
/// a word for the rest. The very first line says how far to trust the others,
/// so what there is of it is there.
fn fitted(text: &str, room: usize) -> String {
    const REST: &str = "… not shown: the rest of the answer\n";
    const CUT: &str = "…\n";
    let count = |text: &str| text.chars().count();
    if count(text) <= room {
        return text.into();
    }
    let lines = first_of(text.split_inclusive('\n'), room.saturating_sub(count(REST)));
    if !lines.is_empty() {
        return lines + REST;
    }
    if room < count(CUT) {
        return String::new();
    }
    first_of(text.split_inclusive([' ', '\n']), room - count(CUT)) + CUT
}

/// The first pieces of a text, as far as `left` characters go.
fn first_of<'a>(pieces: impl Iterator<Item = &'a str>, mut left: usize) -> String {
    let fits = |piece: &&str| {
        let rest = left.checked_sub(piece.chars().count());
        left = rest.unwrap_or(0);
        rest.is_some()
    };
    pieces.take_while(fits).collect()
}

/// No answer, and why.
fn none(failure: Failure) -> (Kept, Result<(), Failure>) {
    (Kept::default(), Err(failure))
}

fn find(name: &str) -> Option<&'static Tool> {
    let command = name.strip_prefix("ethm_")?;
    CORE.iter().find(|tool| tool.command == command)
}

/// Leaves out what an earlier tool of the list said of an argument with the
/// same name. All of them are read together, so `block` is explained once and
/// the words of `strict` are listed once. A call is held to them as before.
fn say_once(tools: &mut [Value]) {
    let mut said = BTreeSet::new();
    for tool in tools {
        let args = tool["inputSchema"]["properties"].as_object_mut();
        for (name, schema) in args.into_iter().flatten() {
            let is_new = said.insert((name.clone(), schema.to_string()));
            let Some(schema) = schema.as_object_mut().filter(|_| !is_new) else {
                continue;
            };
            schema.remove("description");
            if schema.remove("enum").is_some() {
                schema.insert("type".into(), json!("string"));
            }
        }
    }
}

/// The answer to `tools/list`.
pub(super) fn list(set: ToolSet) -> Vec<Value> {
    let mut tools: Vec<Value> = CORE.iter().map(Tool::definition).collect();
    say_once(&mut tools);
    if set == ToolSet::Core {
        return tools;
    }
    let names: Vec<String> = CORE.iter().map(Tool::name).collect();
    let topics: Vec<&str> = skills::TOPICS.iter().map(|topic| topic.name).collect();
    tools.push(json!({
        "name": BATCH,
        "title": "Ask several things in order",
        "description": format!("Up to {STEPS} calls in one session, in order. A later step can use the handles of an earlier one: in a new session the first contract is @c1 and the first write @w1. Stops at the first step that fails."),
        "inputSchema": {
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": STEPS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "tool": { "type": "string", "enum": names },
                            "arguments": { "type": "object" },
                        },
                        "required": ["tool"],
                        "additionalProperties": false,
                    },
                },
                "network": NETWORK.schema(),
                "session": { "type": "string", "description": "new: one that nobody has used; the answer names it" },
            },
            "required": ["steps"],
            "additionalProperties": false,
        },
        "outputSchema": {
            "type": "object",
            "properties": {
                "steps": { "type": "array", "items": {
                    "type": "object",
                    "properties": {
                        "tool": { "type": "string" },
                        "answer": { "type": "object" },
                    },
                    "required": ["tool", "answer"],
                } },
                "session": { "type": "string" },
            },
            "required": ["steps"],
        },
        "annotations": annotations(true),
    }));
    tools.push(json!({
        "name": STATUS,
        "title": "Show the state of the daemon",
        "description": "The process that answers: its version, sessions, networks, head and trust. Starts nothing.",
        "inputSchema": { "type": "object", "additionalProperties": false },
        "outputSchema": {
            "type": "object",
            "properties": { "data": {
                "type": "object",
                "properties": { "running": { "type": "boolean" } },
                "required": ["running"],
            } },
            "required": ["data"],
        },
        // It asks each node in use for its head.
        "annotations": annotations(true),
    }));
    tools.push(json!({
        "name": SKILL,
        "title": "Read how to use ethm",
        "description": "One topic of the manual of this version. Start with core.",
        "inputSchema": {
            "type": "object",
            "properties": { "topic": { "type": "string", "enum": topics } },
            "required": ["topic"],
            "additionalProperties": false,
        },
        "annotations": annotations(false),
    }));
    tools
}

/// The answer to `tools/call`. A tool that is not there is a fault of the
/// message. Everything after that is an answer of the tool, which its caller
/// can read and do better.
pub(super) fn call(set: ToolSet, globals: &Globals, params: &Value) -> Result<Value, Fault> {
    let name = params["name"]
        .as_str()
        .ok_or_else(|| Fault::params("tools/call needs the name of a tool"))?;
    let nothing = Map::new();
    let given = match params.get("arguments") {
        None | Some(Value::Null) => &nothing,
        Some(Value::Object(given)) => given,
        Some(_) => return Err(Fault::params("arguments is an object")),
    };
    let (given, minted) = match name {
        // These two make no handles.
        STATUS | SKILL => (given.clone(), None),
        _ => in_new_session(given),
    };
    let given = &given;
    let named = minted
        .as_ref()
        .map(|name| format!("session {name}: give it to a later call to use these handles\n"));
    // A host puts every part of an answer before its model.
    let taken = named.as_ref().map_or(0, String::len);
    let globals = &globals.with_chars(|most| most.saturating_sub(taken));
    let has_all = set == ToolSet::All;
    let (kept, ended) = match name {
        BATCH if has_all => batch(given, globals),
        STATUS if has_all => match only(given, &[]).and_then(|()| ask::status_of_daemon(false)) {
            Ok(kept) => {
                let object = object::neutral(kept.object);
                (Kept { object, ..kept }, Ok(()))
            }
            Err(failure) => none(failure),
        },
        SKILL if has_all => return Ok(skill(given)),
        _ => match find(name) {
            Some(tool) => match tool.read(given, globals) {
                Ok(question) => answer(question),
                Err(failure) => none(failure),
            },
            None => {
                return Err(Fault::params(format!(
                    "Unknown tool: {}",
                    words::escaped(name)
                )));
            }
        },
    };
    // What failed before there was an answer made no handles.
    let named = named.filter(|_| ended.is_ok() || kept.has_answer);
    let mut result = match ended {
        Ok(()) => {
            let mut result = said(&kept.text, false);
            result["structuredContent"] = kept.object;
            if let Some(name) = &minted {
                result["structuredContent"]["session"] = json!(name);
            }
            result
        }
        // A program gets no object it could take for an answer. The text
        // says what a terminal would show: the answer when there is one, then
        // what is wrong with it.
        Err(failure) => said(&(kept.text + &wrong(failure, globals.most_chars())), true),
    };
    // Beside the answer and not in it: that is what the command prints. An
    // answer that a policy failed made handles too.
    if let (Some(text), Some(parts)) = (named, result["content"].as_array_mut()) {
        parts.push(json!({ "type": "text", "text": text }));
    }
    Ok(result)
}

/// The arguments with a name of its own in place of `new`, and that name.
/// Two agents that share a daemon both write `new`, so as a plain name it
/// would give one of them the handles of the other.
fn in_new_session(given: &Map<String, Value>) -> (Map<String, Value>, Option<String>) {
    let mut given = given.clone();
    let minted = match given.get_mut(SESSION.name) {
        Some(session) if session == NEW => {
            // The keys of a `RandomState` come from the system's randomness.
            let name = format!("{NEW}-{:016x}", RandomState::new().hash_one(NEW));
            *session = json!(name);
            Some(name)
        }
        _ => None,
    };
    (given, minted)
}

fn said(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

/// What is wrong, in at most `most` characters where its code fits in that.
fn wrong(failure: Failure, most: usize) -> String {
    let failure = failure.for_tool();
    let code = format!("exit: {} {}\n", failure.exit, failure.code);
    let text = failure.text() + "\n";
    fitted(&text, most.saturating_sub(code.chars().count())) + &code
}

/// Refuses an argument that is not one of these.
fn only(given: &Map<String, Value>, names: &[&str]) -> Result<(), Failure> {
    match given.keys().find(|name| !names.contains(&name.as_str())) {
        Some(name) => Err(Failure::usage(format!(
            "there is no argument {}",
            words::quoted(name)
        ))),
        None => Ok(()),
    }
}

fn skill(given: &Map<String, Value>) -> Value {
    let text = only(given, &["topic"]).and_then(|()| {
        let topic = given.get("topic").and_then(Value::as_str);
        let topic = topic.ok_or_else(|| Failure::usage("`topic` is a string".into()))?;
        skills::get(topic, true)
    });
    match text {
        Ok(text) => said(&text, false),
        Err(failure) => said(&wrong(failure, crate::text::MAX_CHARS), true),
    }
}

/// Runs several calls in order, in one session, and stops at the first that
/// fails: a later step may ask about what that one was to find.
fn batch(given: &Map<String, Value>, server: &Globals) -> (Kept, Result<(), Failure>) {
    let steps = match steps(given, server) {
        Ok(steps) => steps,
        Err(failure) => return none(failure),
    };
    let mut kept = Kept::default();
    let mut answers = Vec::new();
    let all = steps.len();
    for (position, (tool, question)) in steps.into_iter().enumerate() {
        let (one, ended) = answer(question);
        kept.text += &format!("[{}/{all}] {}\n{}", position + 1, tool.name(), one.text);
        kept.has_answer |= one.has_answer;
        if ended.is_err() {
            return (kept, ended);
        }
        answers.push(json!({ "tool": tool.name(), "answer": one.object }));
    }
    kept.object = json!({ "steps": answers });
    (kept, Ok(()))
}

type Step = (&'static Tool, Question);

/// The steps of a batch. All of them are read, and held to the policy of the
/// server, before the first one runs: a `tail` moves its session on, and a
/// batch that is refused must not.
fn steps(given: &Map<String, Value>, server: &Globals) -> Result<Vec<Step>, Failure> {
    only(given, &["steps", "network", "session"])?;
    let wrong = || Failure::usage(format!("`steps` is a list of 1 to {STEPS} calls"));
    let steps = given.get("steps").and_then(Value::as_array);
    let steps = steps
        .filter(|steps| (1..=STEPS).contains(&steps.len()))
        .ok_or_else(wrong)?;
    let count = steps.len();
    let mut server = server.with_chars(|most| most.min(most * BATCH_ANSWERS / count));
    server.max_chars = Some(server.most_chars());
    steps
        .iter()
        .map(|step| {
            let step = step
                .as_object()
                .ok_or_else(|| Failure::usage("a step is an object".into()))?;
            only(step, &["tool", "arguments"])?;
            let tool = step.get("tool").and_then(Value::as_str).and_then(find);
            let tool = tool.ok_or_else(|| {
                Failure::usage("the `tool` of a step is one that reads a chain".into())
            })?;
            let mut args = match step.get("arguments") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(args)) => args.clone(),
                Some(_) => return Err(Failure::usage("`arguments` is an object".into())),
            };
            for shared in ["network", "session"] {
                if args.contains_key(shared) {
                    return Err(Failure::usage(format!(
                        "`{shared}` is for the whole batch, beside `steps`"
                    )));
                }
                if let Some(value) = given.get(shared) {
                    args.insert(shared.into(), value.clone());
                }
            }
            if args.contains_key(ALL.name) {
                return Err(Failure::usage(
                    "a step has no `all`; call its tool by itself for a whole answer".into(),
                ));
            }
            Ok((tool, tool.read(&args, &server)?))
        })
        .collect()
}
