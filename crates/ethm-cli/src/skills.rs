//! What an agent reads before it uses this program.
//!
//! The text is compiled in, so it is always the text of this version. Every
//! example in it is run again by `tests/skills.rs`.

use ethm_core::FORMAT;
use ethm_daemon::PROTOCOL;

use crate::failure::Failure;

/// Divides a topic into what `get` prints and what `--full` adds.
const MORE: &str = "<!-- full -->\n";

pub(crate) struct Topic {
    pub(crate) name: &'static str,
    pub(crate) about: &'static str,
    text: &'static str,
}

pub(crate) const TOPICS: [Topic; 6] = [
    Topic {
        name: "core",
        about: "the loop: show, tail, diff, why, inspect, and what to check before trusting a slot",
        text: include_str!("../skills/core.md"),
    },
    Topic {
        name: "grades",
        about: "what chain, hash, build, view and dark each prove",
        text: include_str!("../skills/grades.md"),
    },
    Topic {
        name: "views",
        about: "a contract's own functions, run here, and which writes moved their answer",
        text: include_str!("../skills/views.md"),
    },
    Topic {
        name: "layouts",
        about: "where names come from, and how to bring your own",
        text: include_str!("../skills/layouts.md"),
    },
    Topic {
        name: "json",
        about: "the --json object, exit codes, and --follow events",
        text: include_str!("../skills/json.md"),
    },
    Topic {
        name: "mcp",
        about: "the same commands as MCP tools: how to add them, and what differs",
        text: include_str!("../skills/mcp.md"),
    },
];

/// `ethm skills`, and `ethm skills list`.
pub(crate) fn list() -> String {
    let topics = TOPICS.iter();
    let lines = topics.map(|topic| format!("{:<8} {}\n", topic.name, topic.about));
    lines
        .chain(["Run: ethm skills get core\n".to_owned()])
        .collect()
}

/// `ethm skills get`.
pub(crate) fn get(name: &str, full: bool) -> Result<String, Failure> {
    let topic = TOPICS
        .iter()
        .find(|topic| topic.name == name)
        .ok_or_else(|| {
            Failure::no_topic(format!("no skill is called {}", crate::words::quoted(name)))
        })?;
    let version = format!(
        "ethm {} · format {FORMAT} · protocol {PROTOCOL}\n\n",
        env!("CARGO_PKG_VERSION")
    );
    let (short, more) = topic.text.split_once(MORE).unwrap_or((topic.text, ""));
    Ok(match (full, more.is_empty()) {
        (true, false) => format!("{version}{short}{more}"),
        (false, false) => format!("{version}{short}More: ethm skills get {name} --full\n"),
        (_, true) => format!("{version}{short}"),
    })
}
