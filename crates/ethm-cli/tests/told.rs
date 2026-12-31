//! `show` and `call` as the binary prints them, by what live nodes said once.
//! `cargo xtask record-rpc` recorded the answers under `fixtures/rpc`.

mod common;

use std::{fs, io::Write, path::PathBuf, process::Stdio};

use common::{HOODI, Ran, User, budget, root};
use serde_json::{Value, json};

const MAINNET: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-commands.json");
const BASE: (&str, &str) = ("base", "fixtures/rpc/base-show.json");
const HOODI_BLOCK: (&str, &str) = ("hoodi", "fixtures/rpc/hoodi-show.json");

const POOL_MANAGER: &str = "0x000000000004444c5dc75cB358380D2e3dE08A90";
/// Runs the code of another account, and has many tokens.
const DELEGATED: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";
const V3_POOL: &str = "0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640";
const V2_PAIR: &str = "0xB4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc";
const V4_POOL: &str = "0x21c67e77068de97969ba93d4aab21826d33ca12bb9f565d8496e8fda8a82ca27";
const SWAP: &str = "0xbc92464e9ee7bbbb60a60f02212681e045810eeb7f3b88397d082379bca2838f";
const REVERTED: &str = "0x7e6f4a68858fda8f00e712caae57bf5a9960798e9d92e38feadf9894df0b81db";
const NOBODY: &str = "0x00000000000000000000000000000000deadbeef";
const QUOTES: &str = "fixtures/calls/quotes.txt";
const ENDINGS: &str = "fixtures/calls/endings.txt";

type Asked = (
    &'static str,
    (&'static str, &'static str),
    &'static [&'static str],
    i32,
);

/// Each command with its exit code. Those of one recording run in one session.
///
/// The wallet comes first, for the recording has its question from somebody
/// who knew no token yet.
const SNAPSHOTS: &[Asked] = &[
    ("wallet", MAINNET, &["show", DELEGATED], 0),
    ("contract", MAINNET, &["show", POOL_MANAGER], 0),
    ("token", MAINNET, &["show", "USDC"], 0),
    (
        "beacon-proxy",
        MAINNET,
        &["show", "0x1acce0fAAAa064bCe5E460B7d4E844FdF9f5417f"],
        0,
    ),
    ("transaction", MAINNET, &["show", SWAP], 0),
    ("transaction-reverted", MAINNET, &["show", REVERTED], 0),
    ("price-v3", MAINNET, &["call", V3_POOL, "slot0"], 0),
    ("again", MAINNET, &["call", "@v1"], 0),
    (
        "reserves-v2",
        MAINNET,
        &["call", V2_PAIR, "getReserves()(uint112,uint112,uint32)"],
        0,
    ),
    (
        "price-v4",
        MAINNET,
        &["call", "UniswapV4StateView", "getSlot0", V4_POOL],
        0,
    ),
    (
        "balance",
        MAINNET,
        &["call", "USDC", "balanceOf(address)(uint256)", "PoolManager"],
        0,
    ),
    (
        "from",
        MAINNET,
        &[
            "call",
            "USDC",
            "transfer(address,uint256)(bool)",
            NOBODY,
            "1",
            "--from",
            "PoolManager",
        ],
        0,
    ),
    (
        "batch",
        MAINNET,
        &["call", "--batch", QUOTES, "--unit", "amountOut=USDC"],
        0,
    ),
    ("batch-endings", MAINNET, &["call", "--batch", ENDINGS], 2),
    (
        "strict",
        MAINNET,
        &["call", V3_POOL, "slot0", "--strict"],
        3,
    ),
    (
        "verify",
        MAINNET,
        &["call", V3_POOL, "slot0", "--verify"],
        0,
    ),
    ("no-such-function", MAINNET, &["call", V3_POOL, "slot9"], 2),
    ("no-such-label", MAINNET, &["show", "nosuch"], 2),
    ("block-of-base", BASE, &["show", "latest"], 0),
    (
        "block-of-base-strict",
        BASE,
        &["show", "latest", "--strict"],
        3,
    ),
    ("block", HOODI_BLOCK, &["show", "latest"], 0),
    ("block-final", HOODI_BLOCK, &["show", "finalized"], 0),
];

fn run_all(more: &[&str]) -> Vec<(&'static Asked, Ran)> {
    let mut user: Option<(&str, User)> = None;
    let mut all = Vec::new();
    for asked @ (_, recording, line, _) in SNAPSHOTS {
        if user.as_ref().is_none_or(|(known, _)| *known != recording.1) {
            user = Some((recording.1, User::on(*recording)));
        }
        let user = &user.as_ref().unwrap().1;
        all.push((asked, user.run(&[line, more].concat())));
    }
    all
}

fn snapshot(name: &str) -> PathBuf {
    root()
        .join("crates/ethm-cli/tests/snapshots/told")
        .join(format!("{name}.txt"))
}

#[test]
fn the_text_is_what_the_stored_snapshots_say() {
    let update = std::env::var_os("ETHM_UPDATE_SNAPSHOTS").is_some();
    let mut answers = Vec::new();
    for ((name, _, line, code), ran) in run_all(&[]) {
        assert_eq!(ran.code, *code, "{name}: {}", ran.shown());
        let text = format!("$ ethm {}\n{}", line.join(" "), ran.shown());
        if update {
            fs::write(snapshot(name), &text).unwrap();
        }
        let stored = fs::read_to_string(snapshot(name))
            .unwrap_or_else(|_| panic!("{name}: no snapshot, run with ETHM_UPDATE_SNAPSHOTS=1"));
        assert_eq!(text, stored, "{name}");
        answers.push((*name, ran.stdout));
    }
    answers.retain(|(_, text)| !text.is_empty());
    let (tokens, broken) = budget(&answers);
    println!("tokens of each answer: {tokens:?}");
    assert_eq!(broken, Vec::<String>::new());
    assert!(tokens.iter().all(|it| *it <= 400), "{tokens:?}");
}

/// A program finds the same members in every answer.
#[test]
fn every_answer_has_one_envelope() {
    for ((name, recording, _, code), ran) in run_all(&["--json"]) {
        assert_eq!((ran.code, ran.stderr.as_str()), (*code, ""), "{name}");
        assert_eq!(ran.stdout.lines().count(), 1, "{name}");
        let answer = ran.json();
        assert_eq!(answer["ok"], json!(*code == 0), "{name}");
        if *code != 0 {
            assert!(answer["error"]["hint"].is_string(), "{name}: {answer}");
        }
        // A question that is wrong has no answer, and a batch that is wrong
        // in one line has the others.
        if answer.get("data").is_none() {
            assert_eq!(*code, 2, "{name}");
            continue;
        }
        assert_eq!(answer["chain"]["name"], recording.0, "{name}");
        assert_eq!(answer["trust"]["values"], "rpc", "{name}");
        for member in ["at", "verb", "refs", "next", "left_out"] {
            assert!(answer.get(member).is_some(), "{name} has no {member}");
        }
        assert!(answer["at"]["block"].is_string(), "{name}");
        amounts_are_whole(name, &answer["data"]);
        for next in answer["next"].as_array().unwrap() {
            let next = next.as_str().unwrap();
            let handle = next.split(' ').find(|word| word.starts_with('@'));
            if let Some(handle) = handle {
                assert!(answer["refs"][handle].is_string(), "{name}: {next}");
            }
        }
    }
}

/// An amount has all its digits twice, and its symbol is marked.
fn amounts_are_whole(name: &str, value: &Value) {
    match value {
        Value::Array(all) => all.iter().for_each(|it| amounts_are_whole(name, it)),
        Value::Object(all) => {
            if let (Some(raw), Some(scaled)) = (all.get("raw"), all.get("scaled")) {
                assert_eq!(all["untrusted"], true, "{name}");
                let digits = |it: &Value| {
                    let it = it.as_str().unwrap().replace(['.', '-'], "");
                    it.trim_start_matches('0').trim_end_matches('0').to_owned()
                };
                assert_eq!(digits(raw), digits(scaled), "{name}: {value}");
            }
            all.values().for_each(|it| amounts_are_whole(name, it));
        }
        // JSON has no number that holds 256 bits.
        Value::Number(it) => assert!(it.as_u64().is_some_and(|it| it < 1 << 53), "{name}: {it}"),
        _ => {}
    }
}

/// `--strict` prints the answer and turns it down. Nothing a node alone said
/// passes it, whatever word it is given.
#[test]
fn strict_turns_down_what_a_node_said() {
    let user = User::on(MAINNET);
    let line = ["call", "USDC", "decimals()(uint8)"];
    let plain = user.text(&line);
    for policy in [
        "--strict",
        "--strict=unverified",
        "--strict=unnamed",
        "--strict=dark",
    ] {
        let ran = user.run(&[&line[..], &[policy]].concat());
        assert_eq!(ran.code, 3, "{policy}: {}", ran.shown());
        let first = plain.lines().next().unwrap();
        assert!(ran.stdout.starts_with(first), "{policy}: {}", ran.stdout);
        assert!(ran.stderr.contains("rpc"), "{policy}: {}", ran.stderr);
    }
}

/// A token can call itself anything. What it says stays inside quotes, on the
/// line it is on, and never reaches a terminal as a command.
#[test]
fn a_hostile_symbol_is_only_text() {
    // The token with the Label `SHIB` clears the screen, and then it starts a
    // line of its own.
    let text = fs::read_to_string(root().join(MAINNET.1)).unwrap();
    for (put, shown) in [
        ("1b5b324a", r#""\u{1b}[2J""#),
        ("0a212120", r#""\u{a}!! ""#),
    ] {
        let changed = text.replace("53484942", put);
        assert_ne!(changed, text);
        let mut user = User::on(MAINNET);
        let file = user.home.join("recording.json");
        fs::write(&file, changed).unwrap();
        user.rpc = format!("fixture:{}", file.display());
        let card = user.text(&["show", DELEGATED, "--all"]);
        assert!(card.contains(shown), "{card}");
        assert!(!card.contains('\u{1b}'), "{card:?}");
        assert!(!card.lines().any(|line| line.starts_with("!!")), "{card}");
    }
}

#[test]
fn a_batch_is_read_from_stdin_and_is_one_round_trip() {
    let user = User::on(MAINNET);
    let ask = || {
        let mut child = user
            .command(&["call", "--batch", "--unit", "amountOut=USDC", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let quotes = fs::read(root().join(QUOTES)).unwrap();
        child.stdin.take().unwrap().write_all(&quotes).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    // The first one also looks at the code of the contract.
    ask();
    let answer = ask();
    assert_eq!(answer["data"]["round_trips"], 1);
    // What `cast call` gives for the first of them at that block.
    let amount = &answer["data"]["calls"][0]["outputs"][0]["amount"];
    assert_eq!(amount["raw"], "16391617176");
    assert_eq!(amount["scaled"], "16391.617176");
}

/// Two sessions share what is known of a contract, and no handle.
#[test]
fn a_view_belongs_to_the_session_that_asked() {
    let user = User::on(MAINNET);
    let line = ["call", V3_POOL, "slot0"];
    let first = user.text(&[&line[..], &["--session", "one"]].concat());
    assert!(first.contains("slot0() @v1"), "{first}");
    let again = user.text(&["call", "@v1", "--session", "one"]);
    assert_eq!(again, first);
    let other = user.run(&["call", "@v1", "--session", "two"]);
    assert_eq!(other.code, 2, "{}", other.shown());
}

/// A recorded chain has what is proven, and nothing that a node says.
#[test]
fn a_recorded_chain_is_for_the_other_path() {
    let user = User::on(HOODI);
    let ran = user.run(&["show", "latest"]);
    assert_eq!((ran.code, ran.stdout.as_str()), (2, ""), "{}", ran.stderr);
    assert!(ran.stderr.contains("only what is proven"), "{}", ran.stderr);
    user.text(&["show", "latest", "--writes"]);
}

/// The node is named by the environment as other tools do it, and what is
/// named for `ethm` goes before that.
#[test]
fn a_node_can_be_named_as_other_tools_name_it() {
    let user = User::on(BASE);
    let ask = |variables: &[(&str, &str)], more: &[&str]| {
        let mut command = user.command(&[&["show", "latest"], more].concat());
        command
            .env_remove("ETHM_RPC_BASE")
            .env_remove("ETHM_NETWORK");
        command.envs(variables.iter().copied());
        let output = command.output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let base = format!("fixture:{}", BASE.1);
    let hoodi = format!("fixture:{}", HOODI_BLOCK.1);
    // Nobody names the chain: the node says which one it is on.
    assert!(ask(&[("ETH_RPC_URL", &base)], &[]).starts_with("base block"));
    assert!(ask(&[], &["--rpc-url", &hoodi]).starts_with("hoodi block"));
    let both = [("ETH_RPC_URL", base.as_str())];
    assert!(ask(&both, &["--rpc", &hoodi]).starts_with("hoodi block"));
}
