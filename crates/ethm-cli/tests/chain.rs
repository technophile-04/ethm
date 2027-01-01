//! The verbs that read a chain, as a user runs them: the real binary and its
//! real daemon on recorded chains.
//!
//! The snapshots in `tests/snapshots/chain` hold a command and what it
//! printed. Set `ETHM_UPDATE_SNAPSHOTS=1` to write them again after a change
//! to the text, then read the diff.

mod common;

use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    process::Stdio,
    sync::mpsc::RecvTimeoutError,
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, U256, keccak256};
use common::{
    GETTERS, HOODI, LEGACY, MAINNET, PROXY, Ran, SEPOLIA, SEPOLIA_ENS, User, VIEWS, budget, root,
};
use ethm_eip8317::Layout;
use ethm_state::{Chain, FixtureBackend};
use serde_json::{Value, json};

const CREATED: &str = "0xe131869c9431b238bf53ebb99a76d6b888d30eb1d38181bb3845b3d2896674da";
const UPGRADED: &str = "0x7da8d4842e295897609c9565d1c01620bc8bd68049719b064736e9e0145e5d82";

/// A token with a balance that moves in blocks 4,320,590, 594 and 596.
const TOKEN: &str = "0x79a6e25e15181f8593b6f0c77e63665429d39312";
const HOLDER: &str = "0x1b4b1811f172ef5c313228a1046f0264bc361c8c";
const MULTICALL: &str = "0xca11bde05977b3631167028862be2a173976ca11";
const STETH: &str = "0xae7ab96520de3a18e5e111b5eaab095312d7fe84";
const USDT: &str = "0xdac17f958d2ee523a2206206994597c13d831ec7";
const WETH: &str = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2";
/// The `AnchorStateRegistry` proxy of OP Mainnet.
const REGISTRY: &str = "0x23b2c62946350f4246f9f9d027e071f0264fd113";
/// The block of that recording.
const GETTERS_AT: &str = "26748013";
const WHALE: &str = "0xf977814e90da44bfa03b6295a0616a897441acec";
/// The block's time and the holder's tokens, in one call.
const BOTH: &str = "[(0xca11bde05977b3631167028862be2a173976ca11,true,0x0f28c97d),(0x79a6e25e15181f8593b6f0c77e63665429d39312,true,0x70a082310000000000000000000000001b4b1811f172ef5c313228a1046f0264bc361c8c)]";

type Recording = (&'static str, &'static str);

/// Every stored snapshot: its name, the chain, the arguments and the exit
/// code. Words in capitals stand for the constants here. Those of one chain run in this order in
/// one session, so the later ones use handles of the earlier ones.
const SNAPSHOTS: [(&str, Recording, &str, i32); 49] = [
    ("contract-proxy", HOODI, "inspect P", 0),
    (
        "contract-before-it-was-created",
        HOODI,
        "inspect P --block 4317224",
        0,
    ),
    ("contract-handle-of-implementation", HOODI, "inspect @c2", 0),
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
    ("show-block", HOODI, "show 4317229 --writes", 0),
    ("show-creation", HOODI, "show CREATED --writes", 0),
    ("show-upgrade", HOODI, "show UPGRADED --writes", 0),
    (
        "show-no-trust",
        HOODI,
        "show 4317229 --writes --beacon none",
        0,
    ),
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
    (
        "show-block-that-is-not-there",
        HOODI,
        "show 4317231 --writes",
        5,
    ),
    ("why-upgrade", HOODI, "why P impl --block 4317229", 0),
    ("why-upgrade-write", HOODI, "why @w3", 0),
    ("contract-token", VIEWS, "inspect TOKEN", 0),
    (
        "why-balance",
        VIEWS,
        "why TOKEN balanceOf HOLDER --block 4320590",
        0,
    ),
    ("why-balance-since", VIEWS, "why @v1", 0),
    ("why-balance-again", VIEWS, "why @v1", 0),
    ("why-write", VIEWS, "why @w2", 0),
    (
        "why-clock",
        VIEWS,
        "why MULTICALL getCurrentBlockTimestamp()(uint256) --block 4320590",
        0,
    ),
    ("why-clock-since", VIEWS, "why @v2", 0),
    (
        "why-clock-and-write",
        VIEWS,
        "why MULTICALL aggregate3((address,bool,bytes)[])((bool,bytes)[]) BOTH --block 4320594",
        0,
    ),
    ("inspect-view", VIEWS, "inspect @v1", 2),
    ("why-no-such-function", VIEWS, "why TOKEN nothing", 2),
    ("why-contract", VIEWS, "why @c1", 2),
    ("why-transaction", VIEWS, "why @tx1", 2),
    (
        "why-reverts",
        VIEWS,
        "why TOKEN transfer(address,uint256)(bool) HOLDER 1",
        0,
    ),
    (
        "contract-beacon-proxy",
        SEPOLIA,
        "inspect 0xaece9b65ee4355b942c61ebfdb3ba45e9a34849b",
        0,
    ),
    (
        "contract-safe",
        SEPOLIA,
        "inspect 0x341d185ab88f56e45ad59f0cb4ceeed0f1fb6582",
        0,
    ),
    ("contract-ens-name", MAINNET, "inspect ens.eth", 0),
    ("contract-usdt", GETTERS, "inspect USDT", 0),
    ("contract-weth", GETTERS, "inspect WETH", 0),
    ("contract-steth", GETTERS, "inspect STETH", 0),
    ("contract-version", GETTERS, "inspect REGISTRY", 0),
    ("show-mainnet-block", GETTERS, "show latest --writes", 0),
    (
        "why-computed-balance",
        LEGACY,
        "why STETH balanceOf(address)(uint256) WHALE",
        0,
    ),
];

fn arguments(line: &str) -> Vec<&str> {
    line.split(' ')
        .map(|word| match word {
            "P" => PROXY,
            "CREATED" => CREATED,
            "UPGRADED" => UPGRADED,
            "TOKEN" => TOKEN,
            "HOLDER" => HOLDER,
            "MULTICALL" => MULTICALL,
            "STETH" => STETH,
            "USDT" => USDT,
            "WETH" => WETH,
            "REGISTRY" => REGISTRY,
            "WHALE" => WHALE,
            "BOTH" => BOTH,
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
    let mut user: Option<(Recording, User)> = None;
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
        // `inspect` prints whole hashes and has no cap: whoever asks wants to
        // check one thing.
        if !command.starts_with("inspect") {
            answers.push((name, ran.stdout));
        }
    }
    // An error goes to the other stream, so nothing was answered.
    answers.retain(|(_, text)| !text.is_empty());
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
            .command(&[&["show", "latest", "--writes"], args].concat())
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
        "inspect P",
        "show P --check-slot 51=x",
        "show UPGRADED --writes",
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
        "why P impl --block 4317229",
        "why @w1",
        "why P VERSION --block 4317229",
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

/// A chain change nobody made: a block that only sets slots of the proxy.
fn sets(slots: impl IntoIterator<Item = (u64, U256)>) -> Vec<u8> {
    let changes: Vec<Value> = slots
        .into_iter()
        .map(|(slot, value)| {
            json!({
                "slot": format!("{slot:#x}"),
                "slotChanges": [{ "blockAccessIndex": "0x0", "postValue": format!("{value:#x}") }],
            })
        })
        .collect();
    serde_json::to_vec(&json!([{
        "address": PROXY, "storageChanges": changes,
        "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
    }]))
    .unwrap()
}

/// The slot of a key in a `mapping`, as Solidity has it.
fn slot_in(mapping: u64, key: &str) -> String {
    let key: Address = key.parse().unwrap();
    let place = [key.into_word(), U256::from(mapping).into()].concat();
    keccak256(place).to_string()
}

/// USDT and WETH are verified, by compilers that gave no storage layout.
/// Their own getters name what they write, with no registry. The mappings are
/// where their sources have them: `balances` of USDT is slot 2, and
/// `balanceOf` of WETH is slot 3. Who has a balance is in the Transfer logs.
#[test]
fn writes_of_a_contract_nothing_describes_are_named_by_its_getters() {
    let user = User::on(GETTERS);
    let mut named = 0;
    for (token, mapping) in [(USDT, 2), (WETH, 3)] {
        let line = ["tail", token, "--from", GETTERS_AT, "--json", "--all"];
        let answer = user.run(&line).json();
        let facts = answer["data"]["blocks"][0]["facts"].as_array().unwrap();
        for fact in facts {
            let steps = fact["path"]["steps"].as_array().map_or(0, Vec::len);
            let key = fact["path"]["steps"][0]["key"].as_str().unwrap_or_default();
            if steps != 1 || fact["naming"]["entry"]["text"] != "balanceOf" {
                continue;
            }
            let holder = format!("0x{}", &key[26..]);
            assert_eq!(fact["slot"], slot_in(mapping, &holder), "{fact}");
            assert_eq!(fact["grades"]["name"], json!(["getter"]), "{fact}");
            named += 1;
        }
        let coverage = &answer["data"]["blocks"][0]["coverage"];
        assert_eq!(coverage["named"], coverage["writes"], "{token}: {coverage}");
    }
    assert!(named >= 40, "{named}");
}

/// The verb changes and the block does not, so what stands behind it is said
/// in the same words.
#[test]
fn a_block_from_before_the_fork_is_told_in_one_way() {
    let user = User::on(GETTERS);
    let lines = [
        vec!["inspect", USDT],
        vec!["show", GETTERS_AT, "--writes"],
        vec!["tail", USDT, "--from", GETTERS_AT],
        vec!["diff", USDT, "--last", "1"],
        vec!["source", USDT],
        vec!["why", USDT, "totalSupply()(uint256)"],
        vec!["inspect", "@w1"],
    ];
    for line in lines {
        let text = user.text(&line);
        let first = text.lines().next().unwrap();
        let words = " · state checked, writes UNVERIFIED: this pre-fork header commits to no Change \
                     List";
        assert!(first.ends_with(words), "{line:?}: {first}");
        assert_eq!(text.matches("UNVERIFIED").count(), 1, "{line:?}: {text}");
    }
}

/// The slot of `_owner`, an address.
const OWNER: u64 = 0x33;

struct Moving {
    user: User,
    chain: FixtureBackend,
    latest: B256,
    finalized: B256,
}

impl Moving {
    fn new() -> Self {
        let (user, dir) = User::on_copy(HOODI);
        let chain = FixtureBackend::open(dir, Chain::Hoodi).unwrap();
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
            .add_child(parent, &sets([(OWNER, U256::from(value))]), tag)
            .unwrap()
    }

    /// The next block, as the new head.
    fn grow(&self, change_list: &[u8]) -> B256 {
        let (latest, _) = self.chain.heads().unwrap();
        let block = self.chain.add_child(latest, change_list, "next").unwrap();
        self.head(block);
        block
    }

    /// The next block sets a bit of the owner's slot that no address has, so
    /// the layout that calls it an address is wrong.
    fn contradict(&self) -> B256 {
        self.grow(&sets([(OWNER, U256::from(1) << 200)]))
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
    assert!(
        held.contains("_owner = 0x0000000000000000000000000000000000000007"),
        "{held}"
    );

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
    let delta = || user.run(&["inspect", PROXY, "--delta", "--json"]).json()["data"].clone();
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

/// Each block of a follow is refused before it is printed.
#[test]
fn following_ends_at_a_layout_the_chain_shows_wrong() {
    for (args, last) in [(&[PROXY][..], None), (&[PROXY, "--json"], Some("error"))] {
        let moving = Moving::new();
        let mut follow = Follow::start(&moving.user, args);
        follow.next();
        moving.contradict();
        let mut said = Vec::new();
        loop {
            match follow.lines.recv_timeout(Duration::from_secs(5)) {
                Ok(line) => said.push(line),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("it goes on: {said:?}"),
            }
        }
        assert_eq!(follow.child.wait().unwrap().code(), Some(4), "{said:?}");
        let said = said.join("\n");
        if let Some(last) = last {
            let event: Value = serde_json::from_str(&said).expect("one line");
            assert_eq!(event["type"], last);
            assert_eq!(event["code"], "layout_contradiction");
        } else {
            assert!(!said.contains("_owner  "), "{said}");
        }
    }
}

/// What is printed gets a handle, and nothing else: a reader may have read
/// one that is numbered higher than any it was shown.
#[test]
fn following_gives_handles_to_what_it_prints() {
    let moving = Moving::new();
    let events = Follow::start(&moving.user, &["--json"]);
    let next = || -> Value { serde_json::from_str(&events.next()).unwrap() };
    while next()["type"] != "block" {}
    moving.grow(&sets((1_000..1_250).map(|slot| (slot, U256::from(1)))));
    let handles: Vec<Value> = std::iter::repeat_with(next)
        .filter(|event| event["type"] == "write" && event["account"] == PROXY)
        .take(250)
        .map(|event| event["ref"].clone())
        .collect();
    let (with, without) = handles.split_at(200);
    let first = with[0].as_str().unwrap()[2..].parse::<u32>().unwrap();
    for (number, handle) in (first..).zip(with) {
        assert_eq!(*handle, json!(format!("@w{number}")));
    }
    assert!(without.iter().all(Value::is_null), "{without:?}");
    // The contract and the transactions of those blocks were not printed.
    for handle in ["@c1", "@tx1"] {
        assert_eq!(moving.user.run(&["inspect", handle]).code, 2, "{handle}");
    }
}

/// A look back further than one answer goes says what it left out, and the
/// command that reads that. Without an end that command would show the same
/// newest blocks again, for ever.
#[test]
fn the_command_for_blocks_that_were_not_read_reads_them() {
    // More than one `tail` reads, and fewer: that one ends where the blocks
    // begin that were shown.
    for (grown, end) in [(70, 31), (44, 11)] {
        let moving = Moving::new();
        let from = 4_317_231;
        for number in 0..grown {
            let owner = sets([(OWNER, U256::from(number + 1))]);
            moving.grow(&owner);
        }
        let read = |line: &[&str]| -> Vec<u64> {
            let answer = moving.user.run(&[line, &["--json", "--all"]].concat());
            assert_eq!(answer.code, 0, "{}", answer.stderr);
            let answer = answer.json();
            let blocks = answer["data"]["blocks"].as_array().unwrap();
            let numbers = blocks.iter().map(|it| it["number"].as_u64().unwrap());
            numbers.collect()
        };
        let start = ["tail", PROXY, "--from", &from.to_string()];
        let text = moving.user.text(&start);
        let rest = text.lines().find(|line| line.contains(" not read: "));
        let (what, line) = rest.unwrap().split_once(" · ").unwrap();
        let shown = from + grown - 32;
        let count = shown - from;
        let last = shown - 1;
        assert_eq!(what, format!("… {count} blocks not read: {from}..{last}"));
        let end = from + end;
        assert_eq!(
            line,
            format!("ethm tail {PROXY} --from {from} --block {end}")
        );

        // As it is printed, and as it was before: the newest ones once more.
        let line: Vec<&str> = line.split(' ').skip(1).collect();
        assert_eq!(read(&line), (from..=end).collect::<Vec<_>>());
        assert_eq!(read(&start), (shown..from + grown).collect::<Vec<_>>());
    }
}

/// The line that says what was left out takes room as well.
#[test]
fn a_card_with_its_last_line_is_no_longer_than_it_may_be() {
    let user = User::on(GETTERS);
    user.text(&["inspect", USDT]);
    user.text(&["show", GETTERS_AT, "--writes"]);
    let mut cut = BTreeSet::new();
    // The lines that every card of a contract has are never cut.
    for (handle, least) in [("@c1", 600), ("@w1", 250)] {
        let whole = user.text(&["inspect", handle, "--all"]);
        if handle == "@w1" {
            // Nothing of a proof is left out for one who did not ask for
            // less.
            assert_eq!(whole, user.text(&["inspect", handle]));
        }
        assert!(!whole.contains("not shown"), "{whole}");
        for most in (least..1_500).step_by(50) {
            let line = ["inspect", handle, "--max-chars", &most.to_string()];
            let text = user.text(&line);
            let first = whole.lines().next().unwrap().chars().count();
            let length = text.chars().count();
            assert!(length <= most || first > most, "{length} of {most}: {text}");
            if text.contains("… not shown: ") {
                cut.insert(handle);
            }
        }
    }
    assert_eq!(cut, BTreeSet::from(["@c1", "@w1"]));
}

/// A block with no write in it can still be on another branch.
#[test]
fn a_reorg_is_said_when_nothing_else_is() {
    for verb in ["diff", "source"] {
        let moving = Moving::new();
        let user = &moving.user;
        let head = |tag: &str| {
            let block = moving.chain.add_child(moving.latest, b"[]", tag).unwrap();
            moving.head(block);
        };
        let ask = || user.run(&[verb, PROXY, "--delta", "--json"]).json()["data"].clone();
        head("one");
        ask();
        assert_eq!(ask()["since"]["reorged"], json!(false), "{verb}");
        head("other");
        assert_eq!(ask()["since"]["reorged"], json!(true), "{verb}");
        head("third");
        let text = user.text(&[verb, PROXY, "--delta"]);
        assert!(text.contains("reorg"), "{verb}: {text}");
    }
}

// --- Views ---

/// What moved a View in one look: each block, with the causes of its steps.
fn moves(answer: &Value) -> Vec<(u64, Vec<String>)> {
    let moves = answer["data"]["moves"].as_array().unwrap();
    moves
        .iter()
        .map(|moved| {
            let steps = moved["steps"].as_array().unwrap();
            let causes = steps
                .iter()
                .map(|step| match step["idx"].as_u64() {
                    Some(idx) => format!("idx {idx}"),
                    None => "clock".into(),
                })
                .collect();
            (moved["block"]["number"].as_u64().unwrap(), causes)
        })
        .collect()
}

#[test]
fn a_view_is_followed_from_where_the_session_last_saw_it() {
    let user = User::on(VIEWS);
    let look = |args: &[&str]| user.run(&[&["why"], args, &["--json"]].concat()).json();
    let ask = [TOKEN, "balanceOf", HOLDER, "--block", "4320591"];
    let first = look(&ask);
    assert_eq!(first["refs"]["@v1"], first["data"]["view"]["id"], "{first}");
    assert_eq!(moves(&first), []);

    // Another process has it, and another session does not.
    user.text(&["daemon", "stop"]);
    let other = user.run(&["why", "@v1", "--session", "other"]);
    assert_eq!(other.code, 2, "{}", other.shown());
    let next = look(&["@v1"]);
    // Transactions 1 and 8: index 0 is before the first one.
    let expected = [
        (4_320_594, vec!["idx 2".to_owned()]),
        (4_320_596, vec!["idx 9".to_owned()]),
    ];
    assert_eq!(moves(&next), expected, "{next}");
    assert_eq!(moves(&look(&["@v1"])), []);
    // An older block is only looked at, and the place stays.
    assert_eq!(moves(&look(&["@v1", "--block", "4320594"])).len(), 1);
    assert_eq!(moves(&look(&["@v1"])), []);

    // Asked by its name it is about one block, unless `--delta` is there.
    let by_name = [TOKEN, "balanceOf", HOLDER];
    assert_eq!(moves(&look(&by_name)).len(), 1);
    let since = look(&[&by_name[..], &["--delta"]].concat());
    assert_eq!(moves(&since), []);
}

#[test]
fn a_view_on_a_dropped_block_starts_over_from_the_last_common_one() {
    let moving = Moving::new();
    let user = &moving.user;
    moving.head(moving.child(moving.latest, 7, "one"));
    let first = user.text(&["why", PROXY, "owner"]);
    assert!(first.contains("0x3734…bf83 → 0x0000…0007"), "{first}");

    moving.head(moving.child(moving.latest, 9, "other"));
    let next = user.text(&["why", "@v1"]);
    assert!(
        next.contains("!! reorg: 1 block after block 4,317,230 undone"),
        "{next}"
    );
    assert!(next.contains("0x3734…bf83 → 0x0000…0009"), "{next}");
    assert!(!next.contains("0x0000…0007"), "{next}");
    // The write behind the first change is gone with its block.
    assert_eq!(user.run(&["why", "@w1"]).code, 6);
}

/// Without trust a block of another branch can be asked for by its hash. The
/// blocks before it do not start where the session last looked.
#[test]
fn a_view_is_not_followed_onto_another_branch() {
    let moving = Moving::new();
    let user = &moving.user;
    let one = moving.child(moving.latest, 7, "one");
    // A branch that changes nothing, so its state is the recorded one.
    let empty = |parent, tag| moving.chain.add_child(parent, b"[]", tag).unwrap();
    let other = empty(moving.latest, "other");
    let next = empty(other, "next");
    let look = |args: &[&str]| user.text(&[args, &["--beacon", "none"]].concat());
    moving.head(one);
    let first = look(&["why", PROXY, "owner"]);
    assert!(first.contains("0x3734…bf83 → 0x0000…0007"), "{first}");
    for block in [other, next] {
        let text = look(&["why", "@v1", "--block", &block.to_string()]);
        assert!(text.contains("@v1  0x3734…bf83  "), "{text}");
        assert!(text.contains("is on another branch"), "{text}");
        assert!(
            text.contains("0x0000…0007 → 0x3734…bf83  nothing here says why"),
            "{text}"
        );
        // The place is on the branch it was shown, and that is not the one
        // everybody is on. So the next look says where it starts over.
        let back = look(&["why", "@v1"]);
        assert!(back.contains("!! reorg"), "{back}");
        assert!(back.contains("0x3734…bf83 → 0x0000…0007"), "{back}");
    }
}

/// A session file from before there were Views.
#[test]
fn an_older_session_goes_on() {
    let user = User::on(HOODI);
    user.text(&["inspect", PROXY]);
    user.text(&["daemon", "stop"]);
    let file = user.home.join("state/sessions/default.json");
    let mut kept: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    let kept = kept.as_object_mut().unwrap();
    assert!(kept.remove("view_handles").is_some() && kept.remove("views").is_some());
    fs::write(&file, serde_json::to_vec(&kept).unwrap()).unwrap();
    let text = user.text(&["why", "@c1", "owner"]);
    assert!(text.contains("@c1") && text.contains("@v1"), "{text}");
}

/// A View reads the contract itself, so a wrong layout changes no value and
/// still must not name a cause.
#[test]
fn a_cause_is_not_named_by_a_layout_the_chain_shows_wrong() {
    let moving = Moving::new();
    moving.contradict();
    let ran = moving.user.run(&["why", PROXY, "owner"]);
    assert_eq!(ran.code, 4, "{}", ran.shown());
    assert!(ran.stdout.contains("slot 51"), "{}", ran.stdout);
    let named = |line: &str| line.contains("@w") && line.contains("_owner");
    assert!(!ran.stdout.lines().any(named), "{}", ran.stdout);
}

// --- What an answer is refused for ---

#[test]
fn a_slot_is_checked_against_every_name_it_has() {
    let user = User::on(HOODI);
    let check = |expected: &str| user.run(&["show", PROXY, "--check-slot", expected]);
    // A mapping has a slot of its own, though no value sits in it.
    for expected in [
        "253=_receivedSignals",
        "254=_checkpoints",
        "0=_initializing",
    ] {
        let ran = check(expected);
        assert_eq!(ran.code, 0, "{expected}: {}", ran.shown());
    }
    assert_eq!(check("253=_checkpoints").code, 4);
    // Data that failed a check is not in the JSON answer at all.
    let ran = user.run(&["show", PROXY, "--check-slot", "0=_owner", "--json"]);
    assert_eq!(ran.code, 4);
    let answer = ran.json();
    assert_eq!(answer["error"]["code"], "slot_mismatch");
    assert_eq!(answer.get("data"), None, "{answer}");
}

#[test]
fn a_layout_the_values_show_wrong_names_nothing_on_a_card() {
    let moving = Moving::new();
    moving.contradict();
    let user = &moving.user;
    let card = user.run(&["inspect", PROXY]);
    assert_eq!(card.code, 4, "{}", card.shown());
    assert!(card.stdout.contains("_paused"), "{}", card.stdout);
    assert!(!card.stdout.contains("  _owner  "), "{}", card.stdout);
    for expected in ["51=_owner", "0=_initialized"] {
        let ran = user.run(&["show", PROXY, "--check-slot", expected]);
        assert_eq!(ran.code, 4, "{expected}: {}", ran.shown());
    }
    let ran = user.run(&["inspect", PROXY, "--json"]).json();
    assert_eq!(ran["error"]["code"], "layout_contradiction");
    assert_eq!(ran.get("data"), None, "{ran}");
}

#[test]
fn unverified_is_refused_wherever_it_is_read() {
    let moving = Moving::new();
    moving.head(
        moving
            .chain
            .add_child(moving.latest, b"[]", "empty")
            .unwrap(),
    );
    let user = &moving.user;
    user.text(&["inspect", UPGRADED]);
    for line in [
        "show latest --writes",
        "show 4317229 --writes",
        "inspect P",
        "inspect @w1",
        "inspect @tx1",
        "tail P --from 4317230",
        "diff P --last 1",
        "source P",
        "why P owner",
        "why @v1",
        "why @w1",
    ] {
        let mut args = arguments(line);
        args.push("--strict=unverified");
        let ran = user.run(&args);
        assert_eq!(ran.code, 0, "{line}: {}", ran.shown());
        args.extend(["--beacon", "none"]);
        let ran = user.run(&args);
        assert_eq!(ran.code, 3, "{line}: {}", ran.shown());
        assert!(
            ran.stderr.contains("nothing vouches for the header"),
            "{line}: {}",
            ran.stderr
        );
    }
}

// --- What an answer leaves out ---

/// Every dark write is printed or counted, at any length.
#[test]
fn dark_writes_that_do_not_fit_are_counted() {
    let user = User::on(HOODI);
    let mut cut = 0;
    for most in (300..1_500).step_by(75) {
        let most = most.to_string();
        let text = user.text(&[
            "tail",
            "--from",
            "4317229",
            "--only",
            "dark",
            "--max-chars",
            &most,
        ]);
        let printed = text.lines().filter(|line| line.starts_with("  @w")).count();
        let footer = text.lines().find(|line| line.starts_with("… not shown: "));
        let words: Vec<&str> = footer.unwrap_or_default().split([' ', ',']).collect();
        let missing: usize = words
            .windows(2)
            .filter(|pair| pair[1] == "dark")
            .map(|pair| pair[0].parse::<usize>().unwrap())
            .sum();
        assert_eq!(printed + missing, 8, "{most}: {text}");
        assert_eq!(text.contains("--all"), missing > 0, "{most}: {text}");
        cut += usize::from(missing > 0);
    }
    assert!(cut > 3, "{cut} answers were cut");
}

#[test]
fn a_filter_keeps_the_counts_of_everything() {
    let user = User::on(HOODI);
    let tail = |only: &str| {
        let args = ["tail", "--from", "4317229", "--only", only, "--json"];
        user.run(&args).json()["data"]["blocks"][0].clone()
    };
    for (class, count) in [("dark", 3), ("located", 3), ("named", 0)] {
        let block = tail(class);
        let facts = block["facts"].as_array().unwrap();
        assert_eq!(facts.len(), count, "{class}");
        assert!(facts.iter().all(|fact| fact["class"] == class), "{class}");
        assert_eq!(
            block["coverage"],
            json!({ "writes": 6, "named": 0, "located": 3, "dark": 3 })
        );
    }
    let args = [
        "source",
        PROXY,
        "--file",
        "EtnaSignalService.sol",
        "--lines",
        "2-3",
        "--json",
    ];
    let part = user.run(&args).json()["data"]["untrusted"].clone();
    assert_eq!(part["lines"], json!([2, 3]));
    assert_eq!(part["text"].as_str().unwrap().lines().count(), 2, "{part}");
}

// --- Since the last look ---

/// An answer that failed was not seen, so the next one starts where the last
/// good one ended.
#[test]
fn a_failed_look_is_no_look() {
    let user = User::on(HOODI);
    let old = user.text(&["source", PROXY, "--block", "4317225", "--delta"]);
    assert!(old.contains("0x98cb"), "{old}");
    let failed = user.run(&["source", PROXY, "--delta", "--file", "Missing.sol"]);
    assert_eq!(failed.code, 5, "{}", failed.shown());
    let next = user.text(&["source", PROXY, "--delta"]);
    assert!(
        next.contains("since block 4,317,225") && next.contains("26 files"),
        "{next}"
    );
}

#[test]
fn every_verb_with_delta_says_what_is_new() {
    let user = User::on(HOODI);
    // `@w1` is a write to a mapping. Seen with its block it has no name, and
    // looked at alone it has one, and it is the same write all along.
    user.text(&["show", "4317229", "--writes"]);
    for target in ["4317229", UPGRADED, "@w1"] {
        let look = |more: &[&str]| {
            let args = [&["show", target, "--writes", "--delta", "--json"], more].concat();
            user.run(&args).json()["data"].clone()
        };
        assert_eq!(look(&[])["since"]["block"], Value::Null, "{target}");
        let second = look(&[]);
        assert_eq!(second["since"]["block"], json!(4_317_229), "{target}");
        assert_eq!(second["unchanged"], json!(true), "{target}");
    }
    // `--full` reads what a cursor has passed again.
    let writes = |args: &[&str]| {
        let answer = user
            .run(&[&["tail", PROXY, "--json"], args].concat())
            .json();
        let blocks = answer["data"]["blocks"].as_array().unwrap().clone();
        blocks
            .iter()
            .map(|b| b["facts"].as_array().unwrap().len())
            .sum::<usize>()
    };
    assert_eq!(writes(&["--from", "4317229", "--delta"]), 1);
    assert_eq!(writes(&["--delta"]), 0);
    assert_eq!(writes(&["--from", "4317229", "--delta", "--full"]), 1);
    let blocks = |args: &[&str]| {
        let answer = user
            .run(&[&["tail", PROXY, "--json"], args].concat())
            .json();
        answer["data"]["blocks"].as_array().unwrap().len()
    };
    assert_eq!(blocks(&["--delta"]), 0);
    assert_eq!(blocks(&["--delta", "--full"]), 1);
    assert_eq!(blocks(&["--delta"]), 0);
}

// --- Layouts ---

/// The layout file of the code the proxy runs, which is bound to that code
/// by its hash and names no account.
fn deployed_layout(user: &User) -> Value {
    let answer = user.run(&["source", PROXY, "--layout", "--json"]).json();
    let layout = answer["data"]["untrusted"]["layout"].clone();
    assert!(layout["context"]["codeHashes"].is_array(), "{layout}");
    layout
}

/// Writes a layout to a file, with its evidence beside it.
fn layout_file(user: &User, name: &str, layout: &Value, evidence: Value) -> String {
    let file = user.home.join(format!("{name}.json"));
    let layout = layout.to_string();
    fs::write(&file, &layout).unwrap();
    let mut envelope = evidence;
    envelope["envelope"] = json!(1);
    envelope["layout"] = json!(Layout::parse(layout.as_bytes()).unwrap().id().0);
    envelope["code_hash"] =
        json!("0x4931e287b88116027068c8acf1107bb997414ee52f6269f308d8cebe82a115bb");
    envelope["part"] = json!("account");
    envelope["status"] = json!("active");
    fs::write(file.with_extension("envelope.json"), envelope.to_string()).unwrap();
    file.display().to_string()
}

#[test]
fn a_transaction_is_read_with_the_layouts_of_its_contracts() {
    let user = User::on(HOODI);
    let block = user.run(&["show", "4317229", "--writes", "--json"]).json();
    let hash = block["data"]["transactions"][40].clone();
    // The block as a whole asks for no layouts, one transaction does.
    let shown = user
        .run(&["show", hash.as_str().unwrap(), "--writes", "--json"])
        .json();
    assert_eq!(shown["data"]["coverage"]["named"], json!(2), "{shown}");
    let handle = shown["refs"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, held)| **held == hash)
        .map(|(handle, _)| handle.clone())
        .unwrap();
    let inspected = user.run(&["inspect", &handle, "--json"]).json();
    assert_eq!(
        inspected["data"]["coverage"], shown["data"]["coverage"],
        "{inspected}"
    );
}

#[test]
fn a_given_layout_is_found_by_the_code_it_is_for() {
    let moving = Moving::new();
    let user = &moving.user;
    let mut whole = deployed_layout(user);
    // Names nobody would find anywhere else, in two files.
    let mut parts = [
        ("_owner", "ownerFromMyFile"),
        ("_pendingOwner", "nextFromMyFile"),
    ]
    .map(|(label, mine)| {
        let entries = whole["storage"].as_array().unwrap();
        let mut entry = entries
            .iter()
            .find(|e| e["label"] == label)
            .unwrap()
            .clone();
        entry["label"] = json!(mine);
        (mine, entry)
    });
    moving.grow(&sets([(OWNER, U256::from(7)), (0x65, U256::from(8))]));
    let files: Vec<String> = parts
        .iter_mut()
        .map(|(name, entry)| {
            whole["storage"] = json!([entry]);
            let build = json!({ "build": { "source": "sourcify", "match": "exact" } });
            layout_file(user, name, &whole, build)
        })
        .collect();
    let both = ["--layout", &files[0], "--layout", &files[1]];
    for line in ["inspect P", "show latest --writes", "tail", "tail P"] {
        let text = user.text(&[&arguments(line)[..], &both].concat());
        for (name, _) in &parts {
            assert!(text.contains(name), "{line}: {text}");
        }
    }
}

/// A layout that is for none of the code a View reads names nothing, and a
/// reader has to know.
#[test]
fn a_layout_for_other_code_is_refused_by_why() {
    let user = User::on(HOODI);
    let mut layout = deployed_layout(&user);
    let mine = layout_file(&user, "mine", &layout, json!({}));
    layout["context"] = json!({ "codeHashes": [B256::repeat_byte(0x11)] });
    let other = user.home.join("other.json");
    fs::write(&other, layout.to_string()).unwrap();
    let other = other.display().to_string();
    // With a write behind the answer, and with none.
    for line in ["why P impl --block 4317229", "why P owner", "why @v1"] {
        let args = arguments(line);
        let ran = user.run(&[&args[..], &["--layout", &mine]].concat());
        assert_eq!(ran.code, 0, "{line}: {}", ran.shown());
        let ran = user.run(&[&args[..], &["--layout", &other]].concat());
        assert_eq!(ran.code, 2, "{line}: {}", ran.shown());
        assert!(ran.stderr.contains("the given layout names neither"));
    }
}

/// The block of a cause writes to other contracts too, and a layout for one of
/// those says nothing about this View.
#[test]
fn a_layout_for_another_contract_of_the_block_is_refused_by_why() {
    let (user, dir) = User::on_copy(VIEWS);
    let chain = FixtureBackend::open(dir, Chain::Hoodi).unwrap();
    let ask = ["why", TOKEN, "balanceOf", HOLDER];
    let seen = user.run(&[&ask[..], &["--json"]].concat()).json();
    let held = &seen["data"]["reads"]["slots"][TOKEN][0];
    let other = user.run(&["inspect", MULTICALL, "--json"]).json();
    let set = |account: &str, slot: &Value| {
        json!({
            "address": account,
            "storageChanges": [{
                "slot": slot,
                "slotChanges": [{ "blockAccessIndex": "0x0", "postValue": "0x7" }],
            }],
            "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
        })
    };
    let list = json!([set(TOKEN, held), set(MULTICALL, &json!("0x5"))]);
    let (latest, finalized) = chain.heads().unwrap();
    let list = serde_json::to_vec(&list).unwrap();
    let block = chain.add_child(latest, &list, "both").unwrap();
    chain.set_heads(block, finalized);

    let layout = json!({
        "compiler": { "language": "Solidity", "version": "unknown" },
        "context": { "codeHashes": [other["data"]["code"]["code_hash"]] },
        "storage": [{ "label": "five", "slot": "5", "offset": 0, "type": "t_uint256" }],
        "types": { "t_uint256": {
            "encoding": "inplace", "decodeAs": "uint", "label": "uint256", "numberOfBytes": "32",
        }},
    });
    let file = user.home.join("multicall.json");
    fs::write(&file, layout.to_string()).unwrap();
    let given = ["--layout", file.to_str().unwrap()];
    // The file is good, and is for that contract.
    let card = user.text(&[&["inspect", MULTICALL][..], &given].concat());
    assert!(card.contains("five?  7"), "{card}");
    let ran = user.run(&[&ask[..], &given].concat());
    assert_eq!(ran.code, 2, "{}", ran.shown());
}

/// Evidence of every kind reaches the card, and not only the compiler's.
#[test]
fn a_card_shows_each_grade_of_a_name() {
    let user = User::on(HOODI);
    let evidence = json!({
        "entries": {
            "_owner": {
                "getter": { "selector": "0x8da5cb5b", "kind": "identity", "probed_at": 4_317_230 },
            },
            "__paused": {
                "live": { "writes": 20, "blocks": 5, "contradictions": 0, "last_block": 4_317_230 },
            },
        },
    });
    let file = layout_file(&user, "mine", &deployed_layout(&user), evidence);
    let args = ["inspect", PROXY, "--layout", &file];
    let text = user.text(&args);
    let line = |name: &str| text.lines().find(|line| line.contains(name)).unwrap();
    assert!(line("_owner  ").ends_with("chain getter"), "{text}");
    assert!(line("__paused  ").ends_with("chain tested"), "{text}");
    let answer = user.run(&[&args[..], &["--json"]].concat()).json();
    let values = answer["data"]["values"].as_array().unwrap();
    let owner = values
        .iter()
        .find(|value| value["label"][0]["text"] == "_owner");
    let owner = owner.unwrap_or_else(|| panic!("{values:?}"));
    assert_eq!(owner["grades"]["name"], json!(["getter"]), "{owner}");
}

// --- The daemon ---

/// No daemon means no data, which is what exit 5 says. It is no bug in
/// `ethm`, which is what exit 1 says.
#[test]
fn a_daemon_that_cannot_start_is_exit_5() {
    let user = User::on(HOODI);
    let long = user.home.join("x".repeat(120));
    let output = user
        .command(&["inspect", PROXY])
        .env("ETHM_HOME", long)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
}

#[test]
fn a_recording_answers_only_for_its_own_chain() {
    let mut user = User::on(HOODI);
    user.chain = "mainnet".into();
    let ran = user.run(&["show", "latest", "--writes", "--json"]);
    assert_eq!(ran.code, 5, "{}", ran.shown());
    assert_eq!(ran.json()["error"]["code"], "not_available");
}

/// `--network` and `ETHM_NETWORK` are the older names of `--chain` and
/// `ETHM_CHAIN`. A flag goes before a variable, and the new variable before the
/// old one.
#[test]
fn the_chain_is_named_by_its_new_and_its_old_name() {
    let user = User::on(HOODI);
    let asked = |flags: &[&str], variables: &[(&str, &str)]| {
        let args = [&["show", "latest", "--writes", "--json"], flags].concat();
        let mut command = user.command(&args);
        command.env_remove("ETHM_NETWORK").envs(variables.to_vec());
        let output = command.output().unwrap();
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        let said = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match output.status.code() {
            Some(0) => said(&answer["network"]),
            _ => said(&answer["error"]["message"]),
        }
    };
    let old = ("ETHM_NETWORK", "nowhere");
    for (flags, variables) in [
        (&["--chain", "hoodi"][..], &[][..]),
        (&["--network", "hoodi"], &[]),
        (&["--network", "hoodi"], &[("ETHM_CHAIN", "nowhere")]),
        (&[], &[("ETHM_CHAIN", "hoodi")]),
        (&[], &[("ETHM_NETWORK", "hoodi")]),
        (&[], &[("ETHM_CHAIN", "hoodi"), old]),
        (&[], &[("ETHM_CHAIN", ""), ("ETHM_NETWORK", "hoodi")]),
    ] {
        assert_eq!(asked(flags, variables), "hoodi", "{flags:?} {variables:?}");
    }
    let refused = "no chain is called \"nowhere\": name one of mainnet, base, arbitrum, \
                   optimism, sepolia, hoodi, local, or a chain id with --rpc <url>";
    assert_eq!(asked(&[], &[old]), format!("ETHM_NETWORK: {refused}"));
    assert_eq!(
        asked(&[], &[("ETHM_CHAIN", "nowhere")]),
        format!("ETHM_CHAIN: {refused}")
    );
}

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
            user.command(&["inspect", PROXY, "--session", &format!("agent-{number}")])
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
    user.text(&["inspect", PROXY]);
    let old = pid(&user);
    let newer = user.home.join("ethm-newer");
    // Other programs write the file. A test on another thread may fork while
    // this process has it open to write, and then the kernel refuses to run
    // it until that child has started its own program.
    for (program, args) in [
        ("cp", vec![env!("CARGO_BIN_EXE_ethm").as_ref()]),
        // A build is told from another by its time.
        ("touch", vec!["-t".as_ref(), "202001010000".as_ref()]),
    ] {
        let mut command = std::process::Command::new(program);
        let args: Vec<&std::ffi::OsStr> = args;
        assert!(command.args(args).arg(&newer).status().unwrap().success());
    }
    user.use_program(&newer);
    let held = user.text(&["inspect", "@c1", "--all"]);
    assert!(held.contains(PROXY), "{held}");
    let new = pid(&user);
    assert!(new != 0 && new != old, "{old} {new}");
}

#[test]
fn an_idle_daemon_stops_and_its_sessions_stay() {
    let user = User::on(HOODI);
    user.text(&["inspect", PROXY, "--idle-timeout", "100ms"]);
    let until = Instant::now() + Duration::from_secs(20);
    while pid(&user) != 0 {
        assert!(Instant::now() < until, "it still runs");
        thread::sleep(Duration::from_millis(150));
    }
    // A handle and a place outlive it.
    assert!(user.text(&["inspect", "@c1", "--all"]).contains(PROXY));
    user.text(&["tail", PROXY]);
    user.text(&["daemon", "stop"]);
    assert!(
        user.text(&["tail", PROXY, "--delta"])
            .contains("no new block")
    );

    // Zero is for ever.
    user.text(&["inspect", PROXY, "--idle-timeout", "0"]);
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
    user.text(&["inspect", PROXY]);
    let status = user.text(&["daemon", "status"]);
    for part in [
        "protocol 12",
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
    user.text(&["inspect", PROXY]);
    let mut times: Vec<Duration> = (0..40)
        .map(|_| {
            let start = Instant::now();
            user.text(&["inspect", PROXY]);
            start.elapsed()
        })
        .collect();
    times.sort_unstable();
    let (p50, p95) = (times[times.len() / 2], times[times.len() * 95 / 100]);
    println!("warm show: p50 {p50:.1?}, p95 {p95:.1?}");
    assert!(p50 < Duration::from_millis(300), "p50 is {p50:?}");
}

/// The code is proven, and that it is the code of the one who was named is not.
#[test]
fn a_source_that_was_found_by_a_name_is_strict_about_it() {
    let user = User::on(MAINNET);
    let refused = |line: &[&str]| {
        let ran = user.run(&[&["source", "ens.eth", "--strict"], line].concat());
        assert_eq!(ran.code, 3, "{}", ran.shown());
        let said = "the address of ens.eth is what a node said";
        assert!(ran.shown().contains(said), "{}", ran.shown());
        ran
    };
    let said = "ens.eth · resolved by the node, not checked";
    assert!(refused(&[]).stdout.contains(said));
    // The same code as in the last look is still of the same name.
    user.text(&["source", "ens.eth", "--delta"]);
    let again = refused(&["--delta"]);
    assert!(again.stdout.contains("the same code"), "{}", again.shown());
    assert!(again.stdout.contains(said), "{}", again.shown());
    let object = refused(&["--json"]).json();
    let name = &object["data"]["ens"];
    assert_eq!(name["name"]["text"], "ens.eth");
    assert_eq!(name["checked"], false);

    // By its address there is nothing that only a node said.
    let account = object["data"]["code"]["account"].as_str().unwrap();
    let ran = user.run(&["source", account, "--strict", "--json"]);
    assert_eq!(ran.code, 0, "{}", ran.shown());
    assert!(ran.json()["data"]["ens"].is_null());
}

/// Which address a name has is what a node said, and the handle of the View
/// does not make it any better.
#[test]
fn a_view_that_was_found_by_a_name_is_strict_by_its_handle_too() {
    let user = User::on(MAINNET);
    let refused = |line: &[&str]| {
        let ran = user.run(&[line, &["--strict"]].concat());
        assert_eq!(ran.code, 3, "{}", ran.shown());
        assert!(
            ran.stderr
                .contains("the address of ens.eth is what a node said"),
            "{}",
            ran.shown()
        );
        assert!(
            ran.stdout
                .contains("ens.eth · resolved by the node, not checked"),
            "{}",
            ran.shown()
        );
        ran.stderr
    };
    let said = refused(&["why", "ens.eth", "owner()(address)"]);
    assert_eq!(refused(&["why", "@v1"]), said);
    // Seen by its handle, and with the daemon started again, it is the same.
    user.text(&["daemon", "stop"]);
    assert_eq!(refused(&["why", "@v1"]), said);
    let object = user.run(&["why", "@v1", "--json"]).json();
    assert!(object.to_string().contains("ens.eth"), "{object}");
}

fn shown_of(name: &str) -> String {
    format!("name    {name} · resolved by the node, not checked")
}

/// Runs a command with `--strict`. It has to print its answer and turn it down
/// for this ENS name alone.
fn turned_down_for(user: &User, name: &str, line: &[&str]) -> Ran {
    let ran = user.run(&[line, &["--strict"]].concat());
    assert_eq!(ran.code, 3, "{line:?}: {}", ran.shown());
    let (answer, error) = match line.contains(&"--json") {
        true => (format!("\"text\":\"{name}\""), &ran.stdout),
        false => (shown_of(name), &ran.stderr),
    };
    assert!(ran.stdout.contains(&answer), "{line:?}: {}", ran.shown());
    let said = format!("the address of {name} is what a node said");
    assert!(error.contains(&said), "{line:?}: {}", ran.shown());
    ran
}

/// The contract that a Sepolia node gave for `resolver.eth`.
const RESOLVER: &str = "0x8948458626811dd0c23eb25cc74291247077cc51";

#[test]
fn a_card_that_was_found_by_a_name_is_strict_about_it() {
    let user = User::on(MAINNET);
    for verb in ["show", "inspect"] {
        turned_down_for(&user, "ens.eth", &[verb, "ens.eth"]);
        let object = turned_down_for(&user, "ens.eth", &[verb, "ens.eth", "--json"]).json();
        assert_eq!(object["ok"], false);
        assert_eq!(object["data"]["ens"]["checked"], false);
    }
    // What did not change is still of the same name.
    user.text(&["inspect", "ens.eth", "--delta"]);
    let again = turned_down_for(&user, "ens.eth", &["inspect", "ens.eth", "--delta"]);
    assert!(
        again.stdout.contains("nothing changed"),
        "{}",
        again.shown()
    );

    // Without the policy it is the same answer, and it says so too.
    assert!(
        user.text(&["inspect", "ens.eth"])
            .contains(&shown_of("ens.eth"))
    );
    let object = user.run(&["inspect", "ens.eth", "--json"]).json();
    let account = object["data"]["account"].as_str().unwrap();
    for verb in ["show", "inspect"] {
        let ran = user.run(&[verb, account, "--strict"]);
        assert_eq!(ran.code, 0, "{}", ran.shown());
        assert!(!ran.stdout.contains("ens.eth"), "{}", ran.shown());
    }
}

#[test]
fn a_tail_by_a_name_is_strict_about_it() {
    let user = User::on(SEPOLIA_ENS);
    let refused = |line: &[&str]| turned_down_for(&user, "resolver.eth", line);
    let tail = ["tail", "resolver.eth", "--writes"];
    let range = [&tail[..], &["--last", "2"]].concat();
    refused(&range);
    let object = refused(&[&range[..], &["--json"]].concat()).json();
    let ens = &object["data"]["ens"][0];
    assert_eq!(ens["address"].as_str().unwrap(), RESOLVER);
    assert_eq!(ens["checked"], false);

    // That nothing came since the last look is said of the same account.
    for more in [&[][..], &["--delta"]] {
        let none = refused(&[&tail[..], more].concat());
        assert!(none.stdout.contains("no new block"), "{}", none.shown());
    }
    // A follower that is strict stops after the first look.
    let line = [&range[..], &["--follow", "--json", "--strict"]].concat();
    let ran = user.run(&line);
    assert_eq!(ran.code, 3, "{}", ran.shown());
    let lines: Vec<Value> = ran
        .stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let block = lines.iter().find(|line| line["type"] == "block").unwrap();
    assert_eq!(block["ens"][0]["name"]["text"], "resolver.eth");
    assert_eq!(lines.last().unwrap()["type"], "error");

    let ran = user.run(&["tail", RESOLVER, "--writes", "--last", "2", "--strict"]);
    assert_eq!(ran.code, 0, "{}", ran.shown());
}

#[test]
fn a_diff_by_a_name_is_strict_about_it() {
    let user = User::on(SEPOLIA_ENS);
    let refused = |line: &[&str]| turned_down_for(&user, "resolver.eth", line);
    let diff = ["diff", "resolver.eth", "--writes", "--last", "2"];
    refused(&diff);
    let object = refused(&[&diff[..], &["--json"]].concat()).json();
    assert_eq!(object["data"]["ens"]["name"]["text"], "resolver.eth");
    assert_eq!(object["data"]["ens"]["checked"], false);

    user.text(&["diff", "resolver.eth", "--delta"]);
    let same = refused(&["diff", "resolver.eth", "--delta"]);
    assert!(same.stdout.contains("nothing changed"), "{}", same.shown());

    let ran = user.run(&["diff", RESOLVER, "--writes", "--last", "2", "--strict"]);
    assert_eq!(ran.code, 0, "{}", ran.shown());
}

/// The handle stands for the account that a node gave for the name, so what it
/// is asked about later is no better than the first answer.
#[test]
fn an_account_that_was_found_by_a_name_is_strict_by_its_handle_too() {
    let cards: &[&[&str]] = &[
        &["show", "@c1"],
        &["inspect", "@c1"],
        &["source", "@c1"],
        &["why", "@c1", "owner()(address)"],
    ];
    let writes: &[&[&str]] = &[
        &["inspect", "@c1"],
        &["tail", "@c1", "--writes", "--last", "2"],
        &["diff", "@c1", "--writes", "--last", "2"],
    ];
    for (chain, name, first, by_handle) in [
        (MAINNET, "ens.eth", &["inspect", "ens.eth"][..], cards),
        (MAINNET, "ens.eth", &["source", "ens.eth"], cards),
        (
            SEPOLIA_ENS,
            "resolver.eth",
            &["tail", "resolver.eth", "--writes", "--last", "2"],
            writes,
        ),
        (
            SEPOLIA_ENS,
            "resolver.eth",
            &["diff", "resolver.eth", "--writes", "--last", "2"],
            writes,
        ),
    ] {
        let user = User::on(chain);
        user.text(first);
        for line in by_handle {
            turned_down_for(&user, name, line);
        }
        // By its address nothing is left to a node, and the handle that both
        // have is still the one that came from the name.
        let object = user.run(&["inspect", "@c1", "--json"]).json();
        let account = object["data"]["account"].as_str().unwrap();
        let ran = user.run(&["inspect", account, "--strict"]);
        assert_eq!(ran.code, 0, "{}", ran.shown());
        assert!(ran.stdout.contains("@c1"), "{}", ran.shown());
        user.text(&["daemon", "stop"]);
        for line in by_handle {
            turned_down_for(&user, name, line);
        }
    }
}

/// An account that was seen by its address first has one handle, also when the
/// answer that gives it a name prints none.
#[test]
fn a_handle_from_before_takes_the_name_of_an_answer_without_handles() {
    for (chain, name, line) in [
        (MAINNET, "ens.eth", &["source", "ens.eth", "--json"][..]),
        (
            SEPOLIA_ENS,
            "resolver.eth",
            &["tail", "resolver.eth", "--writes", "--last", "2", "--json"],
        ),
        (
            SEPOLIA_ENS,
            "resolver.eth",
            &["diff", "resolver.eth", "--writes", "--last", "2", "--json"],
        ),
    ] {
        let user = User::on(chain);
        let account = match chain == MAINNET {
            true => "0xfe89cc7abb2c4183683ab71653c4cdc9b02d44b7",
            false => RESOLVER,
        };
        user.text(&["inspect", account]);
        let ran = user.run(&["inspect", "@c1", "--strict"]);
        assert_eq!(ran.code, 0, "{}", ran.shown());
        let object = turned_down_for(&user, name, line).json();
        assert_eq!(object["refs"], json!({}), "{object}");
        user.text(&["daemon", "stop"]);
        turned_down_for(&user, name, &["inspect", "@c1"]);
    }
}
