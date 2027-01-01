//! Every example an agent or a person is shown, run again.
//!
//! A `console` block holds commands after `$ ` and what they printed. The
//! blocks of one document run in order in one session, on the recording that
//! the document says to use. Where it names another one, a new session starts,
//! and where it says `ETH_RPC_URL=http://127.0.0.1:8545` they run in a Foundry
//! project, by the node it was deployed to. An `mcp` block holds calls after
//! `> `, a tool and its arguments, and the text it gave. Set
//! `ETHM_UPDATE_EXAMPLES=1` to write the output again after a change to the
//! text, then read the diff.

mod common;

use std::{fs, path::PathBuf};

use common::{HOODI, User, project::Developer, root, said};

/// The documents with examples, from the workspace root.
fn documents() -> Vec<PathBuf> {
    let skills = root().join("crates/ethm-cli/skills");
    let mut documents: Vec<PathBuf> = fs::read_dir(skills)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    documents.sort();
    documents.push(root().join("README.md"));
    documents
}

/// The recording a line tells to use, as `ETHM_RPC_<CHAIN>=fixture:<path>`.
fn recording(line: &str) -> Option<(&str, &str)> {
    let (_, path) = line.split_once("=fixture:")?;
    let end = path.find(|c: char| c == '`' || c.is_whitespace());
    let path = &path[..end.unwrap_or(path.len())];
    let name = path.rsplit('/').next().unwrap();
    Some((name.split('-').next().unwrap(), path))
}

/// Where a line says to use the node of a project.
const PROJECT: &str = "ETH_RPC_URL=http://127.0.0.1:8545";

/// The document with what its commands print now, and how many it runs.
/// Commands of other programs keep their block as it is.
fn run_again(text: &str) -> (String, usize) {
    let on = |recording| {
        let user = User::on(recording);
        let client = user.mcp(&["--tools", "all"]);
        (user, client)
    };
    let (mut user, mut client) = on(HOODI);
    let mut project = None;
    let mut out = String::new();
    let mut commands = 0;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        out += line;
        out.push('\n');
        if let Some(recording) = recording(line) {
            (user, client) = on(recording);
            project = None;
        }
        if line.contains(PROJECT) {
            let developer = Developer::start();
            developer.upgrade();
            project = Some(developer);
        }
        if line == "```mcp" {
            for line in lines.by_ref().take_while(|line| *line != "```") {
                if let Some(call) = line.strip_prefix("> ") {
                    let (tool, arguments) = call.split_once(' ').unwrap();
                    let arguments = serde_json::from_str(arguments).unwrap();
                    out += &format!("{line}\n{}", said(&client.call(tool, &arguments)));
                    commands += 1;
                }
            }
            out += "```\n";
            continue;
        }
        let ours = |line: &&str| line.starts_with("$ ethm ");
        if line != "```console" || !lines.peek().is_some_and(ours) {
            continue;
        }
        for line in lines.by_ref().take_while(|line| *line != "```") {
            if let Some(command) = line.strip_prefix("$ ") {
                let ran = match &project {
                    Some(project) => project.run(command.trim_start_matches("ethm ")),
                    None => user.line(command),
                };
                out += &format!("{line}\n{}", ran.shown());
                commands += 1;
            }
        }
        out += "```\n";
    }
    (out, commands)
}

#[test]
fn every_example_is_what_the_binary_prints() {
    let update = std::env::var_os("ETHM_UPDATE_EXAMPLES").is_some();
    let mut commands = 0;
    for document in documents() {
        let stored = fs::read_to_string(&document).unwrap();
        let (fresh, ran) = run_again(&stored);
        commands += ran;
        if update {
            fs::write(&document, &fresh).unwrap();
        } else {
            assert_eq!(fresh, stored, "{}", document.display());
        }
    }
    println!("{commands} examples");
    assert!(commands > 10, "only {commands} examples were found");
}

/// Stored mutants: documents with one character of an example changed. If
/// this check let one pass, it would let a stale example pass.
#[test]
fn a_stale_example_is_caught() {
    let mut mutants = 0;
    for entry in fs::read_dir(root().join("fixtures/mutants/skills")).unwrap() {
        let mutant = fs::read_to_string(entry.unwrap().path()).unwrap();
        let (fresh, ran) = run_again(&mutant);
        assert!(ran > 0);
        assert_ne!(fresh, mutant);
        mutants += 1;
    }
    assert!(mutants > 0);
}

/// An agent reads `core` first, and before anything else it does. One that
/// has the tools reads `mcp` with it.
#[test]
fn core_fits_in_its_room_and_tells_to_check_the_deployed_layout() {
    let user = User::on(HOODI);
    let core = user.text(&["skills", "get", "core"]);
    for topic in ["core", "mcp"] {
        let text = user.text(&["skills", "get", topic]);
        let characters = text.chars().count();
        println!("{topic} is {characters} characters");
        assert!(characters <= 6_000, "{topic} is {characters} characters");
    }
    assert!(core.contains("--check-slot"));
    assert!(core.contains("before you trust a slot constant"));
}

#[test]
fn every_topic_in_the_list_can_be_read_and_names_its_version() {
    let user = User::on(HOODI);
    let list = user.text(&["skills", "list"]);
    // It is what somebody types who knows nothing yet.
    assert_eq!(user.text(&["skills"]), list);
    let topics: Vec<&str> = list
        .lines()
        .map(|line| line.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(
        topics,
        ["core", "grades", "views", "layouts", "json", "mcp"]
    );
    for topic in topics {
        let short = user.text(&["skills", "get", topic]);
        let full = user.text(&["skills", "get", topic, "--full"]);
        assert!(short.starts_with(&format!("ethm {}", env!("CARGO_PKG_VERSION"))));
        assert!(full.len() + "More: ethm skills get  --full\n".len() + topic.len() >= short.len());
        assert!(!full.contains("<!--") && !short.contains("<!--"), "{topic}");
    }
    let missing = user.run(&["skills", "get", "nothing"]);
    assert_eq!((missing.code, missing.stdout.as_str()), (5, ""));
    // Reading a skill needs no daemon.
    assert!(
        user.text(&["daemon", "status"])
            .starts_with("no daemon runs")
    );
}
