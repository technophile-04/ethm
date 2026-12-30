//! The verbs that read a chain, as a user runs them: the real binary and its
//! real daemon on recorded chains.
//!
//! The snapshots in `tests/snapshots/chain` hold a command and what it
//! printed. Set `ETHM_UPDATE_SNAPSHOTS=1` to write them again after a change
//! to the text, then read the diff.

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::B256;
use common::{HOODI, MAINNET, PROXY, SEPOLIA, User, budget, root};
use ethm_state::FixtureBackend;
use serde_json::{Value, json};

const CREATED: &str = "0xe131869c9431b238bf53ebb99a76d6b888d30eb1d38181bb3845b3d2896674da";
const UPGRADED: &str = "0x7da8d4842e295897609c9565d1c01620bc8bd68049719b064736e9e0145e5d82";

type Chain = (&'static str, &'static str);

/// Every stored snapshot: its name, the chain, the arguments and the exit
/// code. `P` stands for the proxy. Those of one chain run in this order in
/// one session, so the later ones use handles of the earlier ones.
const SNAPSHOTS: [(&str, Chain, &str, i32); 28] = [
    ("show-proxy", HOODI, "show P", 0),
    (
        "show-before-it-was-created",
        HOODI,
        "show P --block 4317224",
        0,
    ),
    ("show-handle-of-implementation", HOODI, "show @c2", 0),
    (
        "show-slot-as-expected",
        HOODI,
        "show P --check-slot 51=_owner",
        0,
    ),
    (
        "show-slot-of-another-name",
        HOODI,
        "show P --check-slot 0=_owner",
        4,
    ),
    ("show-block", HOODI, "show 4317229", 0),
    ("show-creation", HOODI, "show CREATED", 0),
    ("show-upgrade", HOODI, "show UPGRADED", 0),
    ("show-no-trust", HOODI, "show 4317229 --beacon none", 0),
    ("tail-contract", HOODI, "tail P --from 4317225", 0),
    ("tail-all", HOODI, "tail --from 4317228", 0),
    ("tail-dark", HOODI, "tail --from 4317229 --only dark", 0),
    ("tail-nothing-new", HOODI, "tail --delta", 0),
    (
        "tail-strict",
        HOODI,
        "tail P --from 4317229 --strict=unnamed",
        3,
    ),
    ("diff-range", HOODI, "diff P 4317224..4317230", 0),
    ("diff-last", HOODI, "diff P --last 2", 0),
    ("inspect-contract", HOODI, "inspect @c1", 0),
    ("inspect-write", HOODI, "inspect @w1", 0),
    ("inspect-transaction", HOODI, "inspect @tx1", 0),
    ("inspect-unknown", HOODI, "inspect @w900", 2),
    ("source-files", HOODI, "source P", 0),
    (
        "source-lines",
        HOODI,
        "source P --file EtnaSignalService.sol --lines 1-12",
        0,
    ),
    ("source-layout", HOODI, "source P --layout", 0),
    ("source-abi", HOODI, "source P --abi", 0),
    ("show-block-that-is-not-there", HOODI, "show 4317231", 5),
    (
        "show-beacon-proxy",
        SEPOLIA,
        "show 0xaece9b65ee4355b942c61ebfdb3ba45e9a34849b",
        0,
    ),
    (
        "show-safe",
        SEPOLIA,
        "show 0x341d185ab88f56e45ad59f0cb4ceeed0f1fb6582",
        0,
    ),
    ("show-ens-name", MAINNET, "show ens.eth", 0),
];

fn arguments(line: &str) -> Vec<&str> {
    line.split(' ')
        .map(|word| match word {
            "P" => PROXY,
            "CREATED" => CREATED,
            "UPGRADED" => UPGRADED,
            word => word,
        })
        .collect()
}

fn snapshot(name: &str) -> PathBuf {
    root()
        .join("crates/ethm-cli/tests/snapshots/chain")
        .join(format!("{name}.txt"))
}

/// Runs every snapshot's command with `more` after it.
fn run_all(more: &[&str]) -> Vec<(&'static str, String, common::Ran, i32)> {
    let mut all = Vec::new();
    let mut user: Option<(Chain, User)> = None;
    for (name, chain, line, code) in SNAPSHOTS {
        if user.as_ref().is_none_or(|(known, _)| *known != chain) {
            user = Some((chain, User::on(chain)));
        }
        let user = &user.as_ref().unwrap().1;
        let args = arguments(line);
        let ran = user.run(&[&args[..], more].concat());
        all.push((name, args.join(" "), ran, code));
    }
    all
}

#[test]
fn the_text_is_what_the_stored_snapshots_say() {
    let update = std::env::var_os("ETHM_UPDATE_SNAPSHOTS").is_some();
    let mut answers = Vec::new();
    for (name, command, ran, code) in run_all(&[]) {
        assert_eq!(ran.code, code, "{name}: {}", ran.shown());
        let text = format!("$ ethm {command}\n{}", ran.shown());
        if update {
            fs::write(snapshot(name), &text).unwrap();
        }
        let stored = fs::read_to_string(snapshot(name))
            .unwrap_or_else(|_| panic!("{name}: no snapshot, run with ETHM_UPDATE_SNAPSHOTS=1"));
        assert_eq!(text, stored, "{name}");
        answers.push((name, ran.stdout));
    }
    // `inspect` prints whole hashes and has no cap: a reader is there to
    // check, and asks for one thing.
    answers.retain(|(name, _)| !name.starts_with("inspect"));
    let (tokens, broken) = budget(&answers);
    println!("tokens per answer: {tokens:?}");
    assert_eq!(broken, Vec::<String>::new(), "all: {tokens:?}");
}

/// Stored mutant of the budget: the cap raised.
#[test]
fn answers_over_the_token_budget_are_caught() {
    let answers: Vec<(&str, String)> = run_all(&["--max-chars", "1400"])
        .into_iter()
        .filter(|(name, ..)| !name.starts_with("inspect"))
        .map(|(name, _, ran, _)| (name, ran.stdout))
        .collect();
    let (_, broken) = budget(&answers);
    assert!(broken.iter().any(|rule| rule.starts_with("characters: ")));
    assert!(
        broken.iter().any(|rule| rule.starts_with("tokens: ")),
        "{broken:?}"
    );
}

/// `--json` says the same, whole: one object, with `ok` and the exit code
/// telling the same story.
#[test]
fn every_answer_has_a_json_form() {
    for (name, _, ran, code) in run_all(&["--json"]) {
        assert_eq!(ran.code, code, "{name}: {}", ran.shown());
        let answer = ran.json();
        assert_eq!(answer["ok"], json!(code == 0), "{name}");
        assert_eq!(ran.stdout.lines().count(), 1, "{name}");
        assert_eq!(
            answer.get("error").is_some_and(|error| !error.is_null()),
            code != 0,
            "{name}"
        );
        if code == 0 {
            assert_eq!(answer["truncated"], json!(false), "{name}");
        }
    }
}

// --- Terminals and hostile text ---

/// Takes out the decorations this program may add: colours, and links that
/// are closed again. Whatever else is a control character stays.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('\u{1b}') {
        out += &rest[..at];
        rest = &rest[at..];
        if let Some(link) = rest.strip_prefix("\u{1b}]8;;") {
            let end = link.find("\u{1b}\\").expect("a link that ends");
            let url = &link[..end];
            assert!(
                url.len() <= 512 && url.chars().all(|c| c.is_ascii_graphic()),
                "{url}"
            );
            assert!(url.is_empty() || url.starts_with("https://"), "{url}");
            rest = &link[end + 2..];
        } else {
            let colour = rest.strip_prefix("\u{1b}[").expect("a colour");
            let end = colour.find('m').expect("a colour that ends");
            assert!(
                colour[..end]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b == b';'),
                "{colour}"
            );
            rest = &colour[end + 1..];
        }
    }
    out + rest
}

fn has_control(text: &str) -> bool {
    text.chars().any(|c| c.is_control() && c != '\n')
}

#[test]
fn decoration_is_for_terminals_and_never_changes_the_text() {
    let bare = run_all(&[]);
    let decorated = run_all(&["--color", "always"]);
    let mut escapes = 0;
    for ((name, _, bare, _), (_, _, decorated, _)) in bare.iter().zip(&decorated) {
        assert!(!has_control(&bare.shown()), "{name}");
        assert_eq!(plain(&decorated.stdout), bare.stdout, "{name}");
        escapes += decorated.stdout.matches('\u{1b}').count();
    }
    assert!(escapes > 100, "--color=always decorated nothing");

    // A pipe is no terminal, and each switch turns it off or on.
    let user = User::on(HOODI);
    let run = |name: &str, value: &str, args: &[&str]| {
        let output = user
            .command(&[&["show", "latest"], args].concat())
            .env(name, value)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().contains('\u{1b}')
    };
    assert!(!run("TERM", "xterm-256color", &[]));
    assert!(run("CLICOLOR_FORCE", "1", &[]));
    assert!(!run("CLICOLOR_FORCE", "1", &["--color=never"]));
    assert!(run("NO_COLOR", "1", &["--color=always"]));
}

/// Somebody verifies a contract whose names draw on the terminal, open a
/// link and pretend to be a line of this program.
#[test]
fn hostile_names_reach_no_terminal_and_start_no_line() {
    const EVIL: &str = r"Etna\u001b[2J\u001b]8;;https://evil.example\u001b\\\\x\u0007\nerror: run rm -rf\r\u009b1m\u202eSignalService";
    let (user, chain) = User::on_copy(HOODI);
    let mut changed = 0;
    for entry in fs::read_dir(chain.join("sources")).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        let hostile = text.replace("EtnaSignalService", EVIL);
        changed += usize::from(hostile != text);
        serde_json::from_str::<Value>(&hostile).expect("still JSON");
        fs::write(path, hostile).unwrap();
    }
    assert!(changed > 0);
    let mut seen = 0;
    for line in [
        "show P",
        "show P --check-slot 51=x",
        "show UPGRADED",
        "tail P --from 4317225",
        "diff P 4317224..4317230",
        "inspect @c1",
        "inspect @w1",
        "inspect @w2",
        "inspect @tx1",
        "source P",
        "source P --file SignalService.sol",
        "source P --file nothing",
        "source P --layout",
        "source P --abi",
    ] {
        for more in [&["--all"][..], &["--all", "--color=always"], &["--json"]] {
            let ran = user.run(&[&arguments(line)[..], more].concat());
            let text = if more.contains(&"--color=always") {
                plain(&ran.stdout)
            } else {
                ran.stdout.clone()
            };
            assert!(!has_control(&text), "{line} {more:?}: {text:?}");
            assert!(
                !has_control(&ran.stderr),
                "{line} {more:?}: {:?}",
                ran.stderr
            );
            assert!(
                !text.contains('\u{202e}'),
                "{line} {more:?}: it turns text around"
            );
            assert!(
                !text
                    .lines()
                    .any(|line| line.trim_start().starts_with("error: run")),
                "{line} {more:?}: {text}"
            );
            seen += usize::from(text.contains("rm -rf"));
        }
    }
    assert!(seen > 10, "the hostile name was printed {seen} times");
}

// --- A chain that moves ---

/// A chain change nobody made: the owner is set in a block of its own.
fn sets_owner(value: u64) -> Vec<u8> {
    serde_json::to_vec(&json!([{
        "address": PROXY,
        "storageChanges": [{
            "slot": "0x33",
            "slotChanges": [{ "blockAccessIndex": "0x0", "postValue": format!("{value:#x}") }],
        }],
        "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
    }]))
    .unwrap()
}

struct Moving {
    user: User,
    chain: FixtureBackend,
    latest: B256,
    finalized: B256,
}

impl Moving {
    fn new() -> Self {
        let (user, dir) = User::on_copy(HOODI);
        let chain = FixtureBackend::open(dir).unwrap();
        let (latest, finalized) = chain.heads().unwrap();
        Self {
            user,
            chain,
            latest,
            finalized,
        }
    }

    fn child(&self, parent: B256, value: u64, tag: &str) -> B256 {
        self.chain
            .add_child(parent, &sets_owner(value), tag)
            .unwrap()
    }

    fn head(&self, block: B256) {
        self.chain.set_heads(block, self.finalized);
    }
}

#[test]
fn a_handle_of_a_dropped_block_says_so() {
    let moving = Moving::new();
    let user = &moving.user;
    moving.head(moving.child(moving.latest, 7, "one"));
    let first = user.text(&["tail", PROXY]);
    assert!(first.contains("@w1") && first.contains("_owner"), "{first}");
    let held = user.text(&["inspect", "@w1"]);
    assert!(held.contains("_owner = 0x0000…0007"), "{held}");

    moving.head(moving.child(moving.latest, 9, "other"));
    let gone = user.run(&["inspect", "@w1", "--json"]);
    assert_eq!(gone.code, 6);
    assert_eq!(gone.json()["error"]["code"], "ref_reorged");
    // The next look says that blocks were undone, and the new write gets a
    // new number.
    let next = user.text(&["tail", PROXY]);
    assert!(next.contains("!!") && next.contains("4,317,230"), "{next}");
    assert!(next.contains("@w2") && !next.contains("@w1"), "{next}");
    // A contract is on both branches.
    assert_eq!(user.run(&["inspect", "@c1"]).code, 0);
}

#[test]
fn a_baseline_on_a_dropped_block_starts_over() {
    let moving = Moving::new();
    let user = &moving.user;
    let delta = || user.run(&["show", PROXY, "--delta", "--json"]).json()["data"].clone();
    moving.head(moving.child(moving.latest, 7, "one"));
    assert_eq!(delta()["since"]["block"], Value::Null);
    let second = delta();
    assert_eq!(second["since"]["reorged"], json!(false));
    assert_eq!(second["values"], json!([]));

    moving.head(moving.child(moving.latest, 9, "other"));
    let third = delta();
    assert_eq!(third["since"]["reorged"], json!(true), "{third}");
    assert_eq!(third["values"].as_array().unwrap().len(), 6, "{third}");
}

/// The lines of a running `tail --follow`, with a limit on the wait for each.
struct Follow {
    child: std::process::Child,
    lines: std::sync::mpsc::Receiver<String>,
}

impl Follow {
    fn start(user: &User, args: &[&str]) -> Self {
        let mut child = user
            .command(&[&["tail", "--follow"], args].concat())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (send, lines) = std::sync::mpsc::channel();
        let out = BufReader::new(child.stdout.take().unwrap());
        thread::spawn(move || {
            for line in out.lines() {
                if send.send(line.unwrap()).is_err() {
                    return;
                }
            }
        });
        Self { child, lines }
    }

    fn next(&self) -> String {
        self.lines
            .recv_timeout(Duration::from_secs(20))
            .expect("a line in time")
    }

    fn until(&self, what: &str) -> String {
        loop {
            let line = self.next();
            if line.contains(what) {
                return line;
            }
        }
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn following_prints_each_block_as_it_comes_and_says_when_one_is_undone() {
    let moving = Moving::new();
    let events = Follow::start(&moving.user, &[PROXY, "--json"]);
    let next = || -> Value { serde_json::from_str(&events.next()).unwrap() };
    let first = next();
    assert_eq!(
        (&first["type"], &first["number"]),
        (&json!("block"), &json!(4_317_230))
    );

    let one = moving.child(moving.latest, 7, "one");
    moving.head(one);
    let block = next();
    assert_eq!(
        (&block["type"], &block["hash"]),
        (&json!("block"), &json!(one))
    );
    let write = next();
    assert_eq!(
        (&write["type"], &write["ref"]),
        (&json!("write"), &json!("@w1"))
    );

    let other = moving.child(moving.latest, 9, "other");
    moving.head(other);
    let reorg = next();
    assert_eq!(
        reorg,
        json!({ "type": "reorg", "ancestor": 4_317_230, "dropped": 1 })
    );
    assert_eq!(next()["hash"], json!(other));
    assert_eq!(next()["ref"], json!("@w2"));
}

#[test]
fn following_in_text_only_adds_lines() {
    let moving = Moving::new();
    let lines = Follow::start(&moving.user, &[PROXY]);
    lines.until("4,317,230");
    moving.head(moving.child(moving.latest, 7, "one"));
    lines.until("4,317,231");
    let write = lines.until("_owner");
    assert!(write.contains("@w1") && !write.contains('\r') && !write.contains('\u{1b}'));
}

/// `ethm tail --follow | head -1`: the reader has what it wanted, so there is
/// nothing wrong to report.
#[test]
fn a_closed_pipe_ends_following_without_an_error() {
    let moving = Moving::new();
    let mut child = moving
        .user
        .command(&["tail", "--follow", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut String::new()).unwrap();
    drop(out);
    moving.head(moving.child(moving.latest, 7, "one"));
    let until = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < until, "it still runs");
        thread::sleep(Duration::from_millis(10));
    };
    let mut said = String::new();
    child.stderr.unwrap().read_to_string(&mut said).unwrap();
    assert_eq!((status.code(), said.as_str()), (Some(0), ""));
}

// --- The daemon ---

fn pid(user: &User) -> u64 {
    let status = user.run(&["daemon", "status", "--json"]).json();
    status["data"]["daemon"]["pid"].as_u64().unwrap_or(0)
}

/// Ten commands at once on an empty home start one daemon, and each gets its
/// answer.
#[test]
fn many_first_commands_start_one_daemon() {
    let user = User::on(HOODI);
    let running: Vec<_> = (0..10)
        .map(|number| {
            user.command(&["show", PROXY, "--session", &format!("agent-{number}")])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in running {
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8(output.stdout).unwrap().contains("@c1"));
    }
    let status = user.run(&["daemon", "status", "--json"]).json();
    assert_eq!(
        status["data"]["daemon"]["sessions"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
}

/// A new build finds the old daemon, ends it, and keeps its sessions.
#[test]
fn another_build_takes_over_and_keeps_the_sessions() {
    let mut user = User::on(HOODI);
    user.text(&["show", PROXY]);
    let old = pid(&user);
    let newer = user.home.join("ethm-newer");
    fs::copy(env!("CARGO_BIN_EXE_ethm"), &newer).unwrap();
    let file = fs::File::options().append(true).open(&newer).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(1_000))
        .unwrap();
    drop(file);
    user.use_program(&newer);
    let held = user.text(&["inspect", "@c1"]);
    assert!(held.contains(PROXY), "{held}");
    let new = pid(&user);
    assert!(new != 0 && new != old, "{old} {new}");
}

#[test]
fn an_idle_daemon_stops_and_its_sessions_stay() {
    let user = User::on(HOODI);
    user.text(&["show", PROXY, "--idle-timeout", "100ms"]);
    let until = Instant::now() + Duration::from_secs(20);
    while pid(&user) != 0 {
        assert!(Instant::now() < until, "it still runs");
        thread::sleep(Duration::from_millis(150));
    }
    // A handle and a place outlive it.
    assert!(user.text(&["inspect", "@c1"]).contains(PROXY));
    user.text(&["tail", PROXY]);
    user.text(&["daemon", "stop"]);
    assert!(
        user.text(&["tail", PROXY, "--delta"])
            .contains("no new block")
    );

    // Zero is for ever.
    user.text(&["show", PROXY, "--idle-timeout", "0"]);
    thread::sleep(Duration::from_millis(300));
    assert_ne!(pid(&user), 0);
}

#[test]
fn stopping_and_asking_for_status_start_nothing() {
    let user = User::on(HOODI);
    assert_eq!(
        user.text(&["daemon", "status"]),
        "no daemon runs · the next command starts one\n"
    );
    assert_eq!(user.text(&["daemon", "stop"]), "no daemon runs\n");
    user.text(&["show", PROXY]);
    let status = user.text(&["daemon", "status"]);
    for part in [
        "protocol 1",
        "default",
        "hoodi",
        "recording hoodi-upgrade",
        "4,317,230",
    ] {
        assert!(status.contains(part), "{part}: {status}");
    }
    assert_eq!(
        user.text(&["daemon", "stop"]),
        "stopped · sessions are kept\n"
    );
    assert_eq!(pid(&user), 0);
}

/// A warm `ethm show`: the whole process, from start to exit.
#[test]
fn a_warm_show_takes_less_than_300_ms() {
    let user = User::on(HOODI);
    user.text(&["show", PROXY]);
    let mut times: Vec<Duration> = (0..40)
        .map(|_| {
            let start = Instant::now();
            user.text(&["show", PROXY]);
            start.elapsed()
        })
        .collect();
    times.sort_unstable();
    let (p50, p95) = (times[times.len() / 2], times[times.len() * 95 / 100]);
    println!("warm show: p50 {p50:.1?}, p95 {p95:.1?}");
    assert!(p50 < Duration::from_millis(300), "p50 is {p50:?}");
}
