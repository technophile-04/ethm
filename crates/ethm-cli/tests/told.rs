//! What the binary prints of what a node says, by what live nodes said once.
//! `cargo xtask record-rpc` recorded the answers under `fixtures/rpc`.

mod common;

use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};

use common::{HOODI, PROXY, Ran, User, budget, root};
use ethm_providers::Recording;
use serde_json::{Value, json};

const MAINNET: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-commands.json.gz");
const BASE: (&str, &str) = ("base", "fixtures/rpc/base-show.json.gz");
const HOODI_BLOCK: (&str, &str) = ("hoodi", "fixtures/rpc/hoodi-show.json.gz");

const LOGS: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-logs.json.gz");
const CHANGES: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-changes.json.gz");
const SIM: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-sim.json.gz");
const SIM_ON_BASE: (&str, &str) = ("base", "fixtures/rpc/base-sim.json.gz");
const TOPIC: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-topic.json.gz");
/// With the proofs of what was asked, and trusted because we chose it.
const PROOFS: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-verify.json.gz");
const PRUNED: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-pruned.json.gz");
/// Wallets that run the code of a contract, and a receipt that is gone.
const WALLETS: (&str, &str) = ("mainnet", "fixtures/rpc/mainnet-delegated.json.gz");
const ON_BASE: (&str, &str) = ("base", "fixtures/rpc/base-changes.json.gz");
const ON_HOODI: (&str, &str) = ("hoodi", "fixtures/rpc/hoodi-changes.json.gz");

const POOL_MANAGER: &str = "0x000000000004444c5dc75cB358380D2e3dE08A90";
/// Runs the code of another account, and has many tokens.
const DELEGATED: &str = "0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045";
const V3_POOL: &str = "0x88e6A0c2dDD26FEEb64F039a2c41296FcB3f5640";
const V2_PAIR: &str = "0xB4e16d0168e52d35CaCD2c6185b44281Ec28C9Dc";
const V4_POOL: &str = "0x21c67e77068de97969ba93d4aab21826d33ca12bb9f565d8496e8fda8a82ca27";
const SWAP: &str = "0xbc92464e9ee7bbbb60a60f02212681e045810eeb7f3b88397d082379bca2838f";
const FAILED: &str = "0x0462b41819be42c0e865882fde4839ce27b682f7787aba673cf55af4f1dbff26";
const CALLS_ITSELF: &str = "0x7c9dd3eef249d1142521fae79ee5775b385567627f4607d790b7ec7e4ece6ee7";
const SIGNED: &str = "0xcadf944b44a32b029054202c06e61908943b4d3279909bde0ce2c0e24cc92593";
const WITHOUT_RECEIPT: &str = "0x48bb7387985739b02109e8604c93d1b8cd0938831588f9e03c29529670bf77fe";
const CONTENTHASH: [&str; 4] = [
    "call",
    "0x231b0Ee14048e9dCcD1d247744d114a4EB5E8E63",
    "contenthash(bytes32)(bytes)",
    "0xee6c4522aab0003e8d14cd40a6af439055fd2577951148c14b6cea9a53475835",
];
const ROUTER: &str = "0x68b3465833fb72A70ecDF485E0e4C7bD8665Fc45";
const EXACT_INPUT: &str =
    "exactInputSingle((address,address,uint24,address,uint256,uint256,uint160))";
const A_TENTH: &str = "(0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2,0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48,500,0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045,100000000000000000,1,0)";
const NOBODY: &str = "0x00000000000000000000000000000000deadbeef";
const QUOTES: &str = "fixtures/calls/quotes.txt";
const ENDINGS: &str = "fixtures/calls/endings.txt";
const BUNDLE: &str = "fixtures/calls/bundle.txt";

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
    ("source", MAINNET, &["source", "USDC"], 0),
    ("source-abi", MAINNET, &["source", "USDC", "--abi"], 0),
    (
        "source-fn",
        MAINNET,
        &["source", "USDC", "--fn", "transfer"],
        0,
    ),
    (
        "source-of-a-beacon",
        MAINNET,
        &[
            "source",
            "0x1acce0fAAAa064bCe5E460B7d4E844FdF9f5417f",
            "--abi",
        ],
        0,
    ),
    ("source-of-a-wallet", MAINNET, &["source", DELEGATED], 5),
    ("transaction", MAINNET, &["show", SWAP], 0),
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
    ("wallet-pruned", PRUNED, &["show", DELEGATED], 0),
    (
        "logs-net",
        LOGS,
        &[
            "logs", "USDC", "Transfer", "--last", "5", "--net", "--top", "5",
        ],
        0,
    ),
    (
        "logs",
        LOGS,
        &["logs", "USDC", "Transfer", "--last", "5"],
        0,
    ),
    (
        "logs-by-transaction",
        LOGS,
        &[
            "logs", "USDC", "Transfer", "--last", "5", "--tx", "--top", "3",
        ],
        0,
    ),
    (
        "logs-group-by",
        LOGS,
        &[
            "logs", "USDC", "Transfer", "--last", "5", "--group", "to", "--by", "value", "--top",
            "3",
        ],
        0,
    ),
    (
        "logs-by-value",
        LOGS,
        &[
            "logs", "USDC", "Transfer", "--last", "5", "--by", "value", "--top", "3",
        ],
        0,
    ),
    (
        "logs-where",
        LOGS,
        &[
            "logs",
            "USDC",
            "Transfer",
            "--last",
            "5",
            "--where",
            "to=PoolManager",
            "--top",
            "3",
        ],
        0,
    ),
    (
        "logs-involving",
        LOGS,
        &[
            "logs",
            "USDC",
            "WETH",
            "--last",
            "5",
            "--involving",
            "PoolManager",
            "--net",
        ],
        0,
    ),
    (
        "logs-of-all-kinds",
        LOGS,
        &["logs", "USDC", "--last", "5"],
        0,
    ),
    (
        "logs-group",
        LOGS,
        &[
            "logs",
            "PoolManager",
            "Swap",
            "--last",
            "10",
            "--group",
            "id",
            "--top",
            "5",
        ],
        0,
    ),
    (
        "logs-no-such-event",
        LOGS,
        &["logs", "USDC", "Nothing", "--last", "5"],
        2,
    ),
    ("tail", CHANGES, &["tail", V3_POOL, "--last", "4"], 0),
    ("diff-token", CHANGES, &["diff", "USDC"], 0),
    ("diff", CHANGES, &["diff", V3_POOL, "--last", "10"], 0),
    (
        "logs-of-base",
        ON_BASE,
        &["logs", "USDC", "Transfer", "--last", "3", "--net"],
        0,
    ),
    ("tail-of-base", ON_BASE, &["tail", "USDC", "--last", "2"], 0),
    ("diff-of-base", ON_BASE, &["diff", "USDC"], 0),
    (
        "sim",
        SIM,
        &[
            "sim",
            ROUTER,
            EXACT_INPUT,
            A_TENTH,
            "--value",
            "0.1ether",
            "--from",
            DELEGATED,
        ],
        0,
    ),
    (
        "sim-reverts",
        SIM,
        &[
            "sim",
            ROUTER,
            EXACT_INPUT,
            "(0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2,0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48,500,0xd8dA6BF26964aF9D7eEd9e03E53415D37aA96045,100000000000000000,99999999999999,0)",
            "--value",
            "0.1ether",
            "--from",
            DELEGATED,
        ],
        0,
    ),
    (
        "sim-approval",
        SIM,
        &[
            "sim",
            "0xBC4CA0EdA7647A8aB7C2061c2E118A18a936f13D",
            "setApprovalForAll",
            "0x1E0049783F008A0085193E00003D00cd54003c71",
            "true",
            "--from",
            DELEGATED,
            "--writes",
        ],
        0,
    ),
    (
        "sim-bundle",
        SIM,
        &["sim", "--bundle", BUNDLE, "--from", DELEGATED],
        0,
    ),
    (
        "sim-override",
        SIM,
        &[
            "sim",
            "USDC",
            "transfer",
            DELEGATED,
            "1000e6",
            "--from",
            NOBODY,
            "--override",
            "USDC.balanceOf(0x00000000000000000000000000000000deadbeef)=1000e6",
        ],
        0,
    ),
    (
        "sim-not-enough",
        SIM,
        &["sim", "--to", "USDC", "--value", "5ether", "--from", NOBODY],
        0,
    ),
    (
        "sim-nobody-sends",
        SIM,
        &["sim", "USDC", "transfer", NOBODY, "1"],
        2,
    ),
    ("transaction-reverted", SIM, &["show", FAILED], 0),
    ("why-reverted", SIM, &["why", FAILED], 0),
    (
        "why-told",
        SIM,
        &["why", V3_POOL, "slot0", "--last", "5"],
        0,
    ),
    (
        "sim-on-base",
        SIM_ON_BASE,
        &[
            "sim", "USDC", "approve", "Permit2", "100e6", "--from", DELEGATED,
        ],
        0,
    ),
    (
        "logs-topic",
        TOPIC,
        &[
            "logs",
            "Transfer",
            "--involving",
            V2_PAIR,
            "--last",
            "20",
            "--top",
            "10",
        ],
        0,
    ),
    (
        "call-proven",
        PROOFS,
        &[
            "call",
            "UniswapV3QuoterV2",
            "quoteExactInputSingle",
            "(WETH,USDC,1000ether,500,0)",
            "--strict",
        ],
        0,
    ),
    (
        "sim-proven",
        PROOFS,
        &[
            "sim",
            ROUTER,
            EXACT_INPUT,
            A_TENTH,
            "--value",
            "0.1ether",
            "--from",
            DELEGATED,
            "--strict",
        ],
        0,
    ),
    ("tail-of-all", ON_HOODI, &["tail", "--last", "5"], 0),
    (
        "tail-with-writes",
        ON_HOODI,
        &["tail", "BeaconDeposit", "--last", "5"],
        0,
    ),
    ("wallet-delegated", WALLETS, &["show", DELEGATED], 0),
    ("wallet-calls-itself", WALLETS, &["show", CALLS_ITSELF], 0),
    ("transaction-signed", WALLETS, &["show", SIGNED], 0),
    (
        "transaction-without-receipt",
        WALLETS,
        &["show", WITHOUT_RECEIPT],
        0,
    ),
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

/// Who asks for all of it can copy each address and hash that it names.
#[test]
fn a_whole_card_has_whole_addresses_and_hashes() {
    let word = |text: &str| text.starts_with("0x") && text.contains('…');
    for ((name, _, _, code), ran) in run_all(&["--all"]) {
        assert_eq!(ran.code, *code, "{name}: {}", ran.shown());
        let cut = ran
            .stdout
            .split(|it: char| !it.is_alphanumeric() && it != '…');
        // Bytes of any other length are cut, and those of an account or a
        // transaction that stands by itself are not.
        let cut: Vec<&str> = cut.filter(|it| word(it)).collect();
        let is_data = |line: &str| line.starts_with("call ") || line.contains(" bytes)");
        let lines = ran.stdout.lines();
        let bad: Vec<&str> = lines
            .filter(|line| cut.iter().any(|it| line.contains(it)) && !is_data(line))
            .collect();
        assert_eq!(bad, Vec::<&str>::new(), "{name}");
    }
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
            assert!([2, 5].contains(code), "{name}");
            continue;
        }
        assert_eq!(answer["chain"]["name"], recording.0, "{name}");
        let word = if recording == &PROOFS {
            "proven"
        } else {
            "rpc"
        };
        let (values, basis) = match answer["verb"] == "sim" {
            true => (json!("simulated"), json!(word)),
            false => (json!(word), Value::Null),
        };
        assert_eq!(answer["trust"]["values"], values, "{name}");
        assert_eq!(answer["trust"]["basis"], basis, "{name}");
        for member in ["at", "verb", "refs", "next", "left_out"] {
            assert!(answer.get(member).is_some(), "{name} has no {member}");
        }
        assert!(answer["at"]["block"].is_string(), "{name}");
        amounts_are_whole(name, &answer["data"]);
        for next in answer["next"].as_array().unwrap() {
            let next = next.as_str().unwrap();
            let handle = next.split(' ').find(|word| word.starts_with('@'));
            if let Some(handle) = handle {
                assert!(!answer["refs"][handle].is_null(), "{name}: {next}");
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
                let decimals = all["decimals"].as_u64().unwrap();
                let (raw, scaled) = (raw.as_str().unwrap(), scaled.as_str().unwrap());
                assert_eq!(moved(scaled, decimals as usize), raw, "{name}: {value}");
            }
            all.values().for_each(|it| amounts_are_whole(name, it));
        }
        // JSON has no number that holds 256 bits.
        Value::Number(it) => assert!(it.as_u64().is_some_and(|it| it < 1 << 53), "{name}: {it}"),
        _ => {}
    }
}

/// A decimal with its point moved right by `decimals`, digit by digit.
fn moved(scaled: &str, decimals: usize) -> String {
    let (sign, scaled) = match scaled.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", scaled),
    };
    let (whole, part) = scaled.split_once('.').unwrap_or((scaled, ""));
    assert!(part.len() <= decimals, "{scaled} has over {decimals}");
    let digits = format!("{whole}{part:0<decimals$}");
    let digits = digits.trim_start_matches('0');
    format!("{sign}{}", if digits.is_empty() { "0" } else { digits })
}

/// One that is ten times too large has the same digits, so where the point is
/// counts.
#[test]
fn an_amount_that_is_ten_times_too_large_is_seen() {
    assert_eq!(moved("16391.617176", 6), "16391617176");
    assert_eq!(moved("163916.17176", 6), "163916171760");
    assert_eq!(moved("-0.0000015", 7), "-15");
    assert_eq!(moved("10", 18), "10000000000000000000");
    assert_eq!(moved("0", 6), "0");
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
    let recording = Recording::open(&root().join(MAINNET.1)).unwrap();
    let text = serde_json::to_string(&recording).unwrap();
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
    assert_eq!(answer["data"]["round_trips"], 2);
    // What `cast call` gives for the first of them at that block.
    let amount = &answer["data"]["calls"][0]["outputs"][0]["amount"];
    assert_eq!(amount["raw"], "16391617176");
    assert_eq!(amount["scaled"], "16391.617176");
}

/// A bundle by stdin says what the same lines in a file do.
#[test]
fn a_bundle_is_read_from_stdin() {
    let user = User::on(SIM);
    let line = ["sim", "--bundle", BUNDLE, "--from", DELEGATED, "--json"];
    let of_file = user.run(&line).json();
    let mut child = user
        .command(&["sim", "--bundle", "--from", DELEGATED, "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines = fs::read(root().join(BUNDLE)).unwrap();
    child.stdin.take().unwrap().write_all(&lines).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let of_stdin: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(of_file["data"]["transactions"].as_array().unwrap().len() > 1);
    assert_eq!(of_stdin["data"], of_file["data"]);
}

/// A user of a node whose answers are what `with` makes of the recorded ones.
fn on_a_node_that_answers(
    (chain, recording): (&'static str, &'static str),
    with: impl Fn(&mut Value),
) -> User {
    let mut user = User::on((chain, recording));
    let kept = Recording::open(&root().join(recording)).unwrap();
    let mut all = serde_json::to_value(kept).unwrap();
    all["exchanges"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .for_each(with);
    let changed = user.home.join("node.json");
    fs::write(&changed, all.to_string()).unwrap();
    user.rpc = format!("fixture:{}", changed.display());
    user
}

/// A user of a node that says of its own run what `with` makes of it.
fn on_a_node_that_says(recording: (&'static str, &'static str), with: impl Fn(&mut Value)) -> User {
    on_a_node_that_answers(recording, |it| {
        if it["method"] == "eth_simulateV1"
            && let Some(first) = it.pointer_mut("/result/0/calls/0")
        {
            with(first);
        }
    })
}

/// The swap of a tenth of an ETH.
const SIM_SWAP: [&str; 8] = [
    "sim",
    ROUTER,
    EXACT_INPUT,
    A_TENTH,
    "--value",
    "0.1ether",
    "--from",
    DELEGATED,
];

/// The node serves wrong proofs of many slots, and has nothing when it is
/// asked for one of them again. What it says without a proof is no way out.
#[test]
fn a_wrong_proof_that_was_asked_for_ahead_ends_every_command() {
    let wrong = || {
        on_a_node_that_answers(PROOFS, |it| {
            if it["method"] != "eth_getProof" {
                return;
            }
            match it["params"][1].as_array().unwrap().len() {
                0 => {}
                1 => {
                    it["result"] = Value::Null;
                    it["error"] = json!({ "refused": { "code": -32000,
                        "message": "missing trie node", "data": null, "status": null } });
                }
                _ => {
                    let node = &mut it["result"]["accountProof"][1];
                    let bytes = node.as_str().unwrap();
                    let end = if bytes.ends_with('0') { "1" } else { "0" };
                    *node = format!("{}{end}", &bytes[..bytes.len() - 1]).into();
                }
            }
        })
    };
    let quote = [
        "call",
        "UniswapV3QuoterV2",
        "quoteExactInputSingle",
        "(WETH,USDC,1000ether,500,0)",
    ];
    for line in [&quote[..], &SIM_SWAP[..]] {
        for policy in ["--verify", "--strict"] {
            let ran = wrong().run(&[line, &[policy]].concat());
            assert_eq!(ran.code, 4, "{}", ran.shown());
            assert_eq!(ran.stdout, "", "{policy}");
        }
    }
}

/// The least that a card can hold says that a run differs, and what nobody
/// can name is counted before what is only good to know.
#[test]
fn a_small_card_leaves_out_what_is_harmless_first() {
    let seven = |first: &mut Value| first["returnData"] = json!(format!("0x{:064x}", 7));
    for (recording, policy) in [(SIM, None), (PROOFS, Some("--verify"))] {
        let user = on_a_node_that_says(recording, seven);
        let line: Vec<&str> = SIM_SWAP.into_iter().chain(policy).collect();
        for cap in ["1000", "600", "400"] {
            let card = user.text(&[&line[..], &["--max-chars", cap]].concat());
            assert!(card.contains("\n!!"), "{cap}: {card}");
            assert!(card.contains(" unnamed"), "{cap}: {card}");
        }
        for cap in ["200", "100", "65"] {
            let card = user.text(&[&line[..], &["--max-chars", cap]].concat());
            assert!(card.contains("!!"), "{cap}: {card}");
            assert!(
                card.contains("!! two runs of it differ · 5 unnamed"),
                "{cap}: {card}"
            );
            assert!(
                card.chars().count() <= cap.parse().unwrap(),
                "{cap}: {card}"
            );
        }
    }
}

/// A handle is asked about on the best state there is, as its card was.
#[test]
fn a_simulation_is_looked_at_again_on_proven_state() {
    let user = User::on(PROOFS);
    user.text(&[&SIM_SWAP[..], &["--verify"]].concat());
    for more in [&[][..], &["--strict"]] {
        let whole = user.text(&[&["inspect", "@s1"], more].concat());
        assert!(whole.contains("simulated on proven state"), "{whole}");
        assert!(whole.contains(ROUTER) && !whole.contains('…'), "{whole}");
    }
}

/// Why should anybody believe a card? Each write has its class, the slot and
/// the steps to it, and the block, the node and the names say where they are
/// from.
#[test]
fn what_is_behind_a_simulation_is_on_its_own_card() {
    for (recording, policy) in [(SIM, None), (PROOFS, Some("--verify"))] {
        let user = User::on(recording);
        let line: Vec<&str> = SIM_SWAP.into_iter().chain(policy).collect();
        let card = user.text(&line);
        let whole = user.text(&["inspect", "@s1"]);
        let has = |text: &str| assert!(whole.contains(text), "{text}: {whole}");
        let state = whole.lines().find(|it| it.starts_with("state ")).unwrap();
        let count = |class: &str| -> usize {
            let mut parts = state.split(" · ");
            let part = parts.find_map(|it| it.strip_suffix(class)).unwrap();
            part.trim().parse().unwrap()
        };
        let writes = whole.lines().filter(|it| it.starts_with("      slot  "));
        let writes: Vec<&str> = writes.collect();
        let classes = [" named", " located", " dark"].map(count);
        assert_eq!(classes.iter().sum::<usize>(), writes.len(), "{whole}");
        assert!(classes[2] > 0, "{whole}");
        let is_whole = |it: &&str| it.split("0x").nth(1).is_some_and(|it| it.len() == 64);
        assert!(writes.iter().all(is_whole), "{whole}");
        // A write is a line with its class, and the hashes that lead to it.
        has("  located · hash\n");
        has("  dark\n");
        has("      keccak256   0x");
        has("that is the slot written, so the place is proven");
        // Where it is from.
        let at = user.run(&["inspect", "@s1", "--json"]).json();
        has(&format!("block    {}", at["at"]["hash"].as_str().unwrap()));
        has(&format!(
            "node     {}",
            at["trust"]["node"].as_str().unwrap()
        ));
        has("names    from a label: ");
        has("SwapRouter02");
        // None of it is on the card itself.
        for only in [" located", " dark", "node     ", "names    "] {
            assert!(!card.contains(only), "{only}: {card}");
        }
    }
}

/// 0.1 ETH by the node's EVM, as the run here has it, and 1 wei by its trace.
#[test]
fn a_node_that_says_two_things_of_eth_is_not_believed() {
    let user = on_a_node_that_says(PROOFS, |first| {
        let logs = first["logs"].as_array_mut().unwrap();
        let mut other = logs[0].clone();
        other["address"] = json!("0xfffffffffffffffffffffffffffffffffffffffe");
        logs[0]["data"] = json!(format!("0x{:064x}", 1));
        logs.insert(0, other);
    });
    let ran = user.run(&[&SIM_SWAP[..], &["--strict"]].concat());
    assert_eq!(ran.code, 3, "{}", ran.shown());
    let loud = ran.stdout.lines().filter(|it| it.starts_with("!!"));
    assert!(loud.count() > 0, "{}", ran.shown());
}

/// One of the two is wrong, and nobody knows which. So the answer has both,
/// and does not pass `--strict`, even on proven state.
#[test]
fn a_difference_between_two_runs_is_loud() {
    let seven = |first: &mut Value| first["returnData"] = json!(format!("0x{:064x}", 7));
    let line = [
        "sim",
        ROUTER,
        EXACT_INPUT,
        A_TENTH,
        "--value",
        "0.1ether",
        "--from",
        DELEGATED,
    ];
    let user = on_a_node_that_says(SIM, seven);
    let text = user.text(&line);
    let loud: Vec<&str> = text.lines().filter(|it| it.starts_with("!!")).collect();
    assert_eq!(loud.len(), 1, "{text}");
    assert!(loud[0].contains("the bytes it ends with"), "{text}");
    assert!(!text.contains("agree"), "{text}");
    let answer = user.run(&[&line[..], &["--json"]].concat()).json();
    let compared = &answer["data"]["compared"];
    assert_eq!(compared["result"], "differ", "{answer}");
    assert_eq!(compared["differences"].as_array().unwrap().len(), 1);

    let user = on_a_node_that_says(PROOFS, seven);
    let ran = user.run(&[&line[..], &["--strict"]].concat());
    assert_eq!(ran.code, 3, "{}", ran.shown());
    assert!(
        ran.stdout.contains("simulated on proven state"),
        "{}",
        ran.shown()
    );
    assert!(ran.stdout.contains("\n!!"), "{}", ran.shown());
}

/// `--strict=unnamed` is for somebody who signs only what they can read.
#[test]
fn a_policy_can_ask_that_every_write_has_a_name() {
    let user = User::on(PROOFS);
    let line = [
        "sim",
        ROUTER,
        EXACT_INPUT,
        A_TENTH,
        "--value",
        "0.1ether",
        "--from",
        DELEGATED,
        "--strict=unnamed",
    ];
    let ran = user.run(&line);
    assert_eq!(ran.code, 3, "{}", ran.shown());
    assert!(ran.stderr.contains("5 writes"), "{}", ran.shown());
}

/// A handle of a simulation has all of it, and belongs to its session.
#[test]
fn a_simulation_can_be_looked_at_again() {
    let user = User::on(SIM);
    let line = [
        "sim",
        ROUTER,
        EXACT_INPUT,
        A_TENTH,
        "--value",
        "0.1ether",
        "--from",
        DELEGATED,
    ];
    let card = user.text(&line);
    assert!(card.contains("simulation @s1"), "{card}");
    let whole = user.text(&["inspect", "@s1"]);
    assert!(whole.contains("amountOut"), "{whole}");
    // A price of 34 digits with all of them.
    assert!(whole.contains("sqrtPriceX96?  1,989,"), "{whole}");
    assert!(whole.contains(ROUTER), "{whole}");
    assert!(!whole.contains("not shown"), "{whole}");
    assert!(whole.lines().count() > card.lines().count(), "{whole}");
    // A daemon that starts again still knows it.
    user.text(&["daemon", "stop"]);
    assert_eq!(user.text(&["inspect", "@s1"]), whole);
    let other = user.run(&["inspect", "@s1", "--session", "two"]);
    assert_eq!(other.code, 2, "{}", other.shown());
}

/// Where a transaction is stands in the transaction. Only one that is in no
/// block is said to be in none.
///
/// Adversarial: the second part changes the recording, so that a transaction of
/// a block waits for one. No node said so.
#[test]
fn a_transaction_is_in_no_block_only_when_it_says_so() {
    let card = User::on(WALLETS).text(&["show", WITHOUT_RECEIPT]);
    for part in [
        " · block 26,714,793 index 185 · its receipt is not on this node",
        "--rpc",
    ] {
        assert!(card.contains(part), "{card}");
    }
    assert!(!card.contains("in no block yet"), "{card}");
    let pending = on_a_node_that_answers(WALLETS, |it| {
        if it["method"] == "eth_getTransactionByHash" && it["params"][0] == WITHOUT_RECEIPT {
            for place in ["blockNumber", "blockHash", "transactionIndex"] {
                it["result"][place] = Value::Null;
            }
        }
    });
    let card = pending.text(&["show", WITHOUT_RECEIPT]);
    assert!(card.contains(" · in no block yet"), "{card}");
    assert!(!card.contains("receipt"), "{card}");
}

/// The id of an ENS name is a hash of 77 digits. It is no amount, so nothing of
/// it is rounded, and all of it is there for who asks.
///
/// Adversarial: both recordings are changed to have such an id. No node said so.
#[test]
fn the_id_of_an_item_is_no_amount() {
    const ID: &str = "0x000000000000000000000000000000000000000000000000000000000015e05f";
    const OF_A_NAME: &str = "0xaf2caa1c2ca1d027f1ac823b529d0a67cd144264b2789fa2ea4d63a67c7103cc";
    // The approval of an amount is made one of an item.
    let approves = on_a_node_that_says(SIM_ON_BASE, |it| {
        for log in it["logs"].as_array_mut().unwrap() {
            log["topics"].as_array_mut().unwrap().push(OF_A_NAME.into());
            log["data"] = "0x".into();
        }
    });
    let line = [
        "sim", "USDC", "approve", "Permit2", "100e6", "--from", DELEGATED,
    ];
    let card = approves.text(&line);
    assert!(card.contains("may take #0xaf2c…03cc of USDC"), "{card}");
    let all = approves.text(&[&line[..], &["--all"]].concat());
    assert!(
        all.contains(&format!("may take #{OF_A_NAME} of USDC")),
        "{all}"
    );

    let user = on_a_node_that_answers(WALLETS, |it| {
        if it["method"] == "eth_getTransactionReceipt" {
            let changed = it["result"].to_string().replace(ID, OF_A_NAME);
            it["result"] = serde_json::from_str(&changed).unwrap();
        }
    });
    let card = user.text(&["show", CALLS_ITSELF]);
    assert!(card.contains("+#0xaf2c…03cc of 0xc364…fe88"), "{card}");
    assert!(card.contains("+#1433696 of 0xc364…fe88"), "{card}");
    let all = user.text(&["show", CALLS_ITSELF, "--all"]);
    assert!(all.contains(&format!("+#{OF_A_NAME} of ")), "{all}");
}

/// A wallet that runs code makes ten calls in one. A card has room for some of
/// them, and who asks for all of it has each one.
#[test]
fn all_of_a_list_is_there_when_all_is_asked_for() {
    let user = User::on(WALLETS);
    let calls = |more: &[&str]| {
        let card = user.text(&[&["show", CALLS_ITSELF], more].concat());
        let line = card.lines().find(|it| it.starts_with("call ")).unwrap();
        (line.matches("(to ").count(), line.contains('…'))
    };
    let (some, is_cut) = calls(&[]);
    assert!(some < 10 && is_cut, "{some}");
    assert_eq!(calls(&["--all"]), (10, false));
}

/// Somebody who asks for all of it copies the value.
#[test]
fn all_of_the_bytes_are_there_when_all_is_asked_for() {
    let user = User::on(WALLETS);
    let whole = "0xe3010170122";
    let short = user.text(&CONTENTHASH);
    assert!(short.contains("0xe301…ba53 (38 bytes)"), "{short}");
    let all = user.text(&[&CONTENTHASH[..], &["--all"]].concat());
    let value = all.split_whitespace().find(|it| it.starts_with(whole));
    let value = value.unwrap_or_else(|| panic!("{all}"));
    assert_eq!(value.len(), 2 + 2 * 38, "{all}");
    let object = user.run(&[&CONTENTHASH[..], &["--json"]].concat()).json();
    assert!(object.to_string().contains(value), "{object}");
}

/// A hash names a session, as `t0x…`, and so does any file name up to 128
/// characters.
#[test]
fn a_session_can_have_the_name_of_a_transaction() {
    let user = User::on(WALLETS);
    let name = format!("t{SIGNED}");
    let card = user.text(&["show", SIGNED, "--session", &name]);
    assert!(card.contains("@tx1"), "{card}");
    for (length, code) in [(128, 0), (129, 2)] {
        let ran = user.run(&["show", SIGNED, "--session", &"a".repeat(length)]);
        assert_eq!(ran.code, code, "{}", ran.shown());
    }
}

/// The words that other tools have for it, and where what has no command is.
#[test]
fn a_command_by_another_name_is_found() {
    // Each is new, for a wallet is recorded with the question of somebody who
    // knew no token yet.
    let of = |command: &str, target: &str| User::on(WALLETS).text(&[command, target]);
    let card = of("show", SIGNED);
    assert_eq!(of("tx", SIGNED), card);
    let card = of("show", DELEGATED);
    for other in ["wallet", "balance"] {
        assert_eq!(of(other, DELEGATED), card);
    }
    let base = User::on(BASE);
    let card = base.text(&["show", "latest"]);
    assert_eq!(base.text(&["block", "latest"]), card);
    let user = User::on(WALLETS);
    for (line, instead) in [
        (&["decode", "0xabc5345e"][..], "ethm "),
        (&["history", DELEGATED], "ethm show"),
        (&["history"], "ethm show"),
    ] {
        let ran = user.run(line);
        assert_eq!((ran.code, ran.stdout.as_str()), (2, ""), "{}", ran.shown());
        assert!(ran.stderr.contains(instead), "{}", ran.shown());
        assert!(ran.stderr.lines().count() <= 2, "{}", ran.shown());
    }
}

/// What holds for every command stands in one place, and each page says where.
#[test]
fn the_help_of_a_command_is_about_that_command() {
    let user = User::on(WALLETS);
    let all = user.text(&["--help"]);
    for command in ["show", "logs", "call", "sim"] {
        let one = user.text(&[command, "--help"]);
        assert!(one.contains("ethm --help"), "{one}");
        for global in ["--max-chars <", "--session <", "--rpc <"] {
            assert!(all.contains(global), "{global}: {all}");
            assert!(!one.contains(global), "{command} {global}: {one}");
        }
    }
    assert!(user.text(&["show", "--help"]).contains("--history"));
}

/// A node for each of two chains, each with its own recording.
#[test]
fn one_question_goes_to_several_chains() {
    let user = User::on(BASE);
    let ask = |line: &[&str]| {
        let mut command = user.command(line);
        command.env("ETHM_RPC_HOODI", format!("fixture:{}", HOODI_BLOCK.1));
        let output = command.output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (
            output.status.code().unwrap(),
            text(output.stdout),
            text(output.stderr),
        )
    };
    let alone = |chain| ask(&["show", "latest", "--chain", chain]).1;
    let (hoodi, base) = (alone("hoodi"), alone("base"));
    // In the order that they were named in.
    for (chains, both) in [
        ("hoodi,base", [&hoodi, &base]),
        ("base,hoodi", [&base, &hoodi]),
    ] {
        let (code, text, errors) = ask(&["show", "latest", "--chain", chains]);
        assert_eq!(code, 0, "{text}{errors}");
        let starts = both.map(|it| it.lines().next().unwrap());
        let found = starts.map(|it| text.find(it).unwrap_or_else(|| panic!("{it}: {text}")));
        assert!(found[0] < found[1], "{text}");
    }
    let (code, text, _) = ask(&["show", "latest", "--chain", "hoodi,base", "--json"]);
    let answer: Value = serde_json::from_str(&text).unwrap();
    assert_eq!((code, &answer["ok"]), (0, &json!(true)));
    let chains = answer["chains"].as_array().unwrap().iter();
    let names: Vec<_> = chains.map(|it| it["chain"]["name"].as_str()).collect();
    assert_eq!(names, [Some("hoodi"), Some("base")]);

    // One node is of one chain, and the other commands are about one.
    let rpc = format!("fixture:{}", BASE.1);
    for line in [
        &["show", "latest", "--chain", "hoodi,base", "--rpc", &rpc][..],
        &["tail", "USDC", "--chain", "hoodi,base"],
        &["show", "latest", "--chain", "hoodi,nowhere"],
    ] {
        let (code, text, errors) = ask(line);
        assert_eq!((code, text.as_str()), (2, ""), "{errors}");
    }
}

/// What is said of a proxy on two chains, one of them a recorded chain that has
/// it, with the exit code.
fn on_two_chains(user: &User, chains: &str, base: &str, line: &[&str]) -> (i32, Value) {
    let mut command = user.command(&[line, &["--chain", chains, "--json"]].concat());
    command.env("ETHM_RPC_HOODI", format!("fixture:{}", HOODI.1));
    command.env("ETHM_RPC_BASE", format!("fixture:{base}"));
    let output = command.output().unwrap();
    let answer = serde_json::from_slice(&output.stdout).unwrap();
    (output.status.code().unwrap(), answer)
}

/// The object of one of the chains.
fn of_chain<'a>(answer: &'a Value, chain: &str) -> &'a Value {
    let mut chains = answer["chains"].as_array().unwrap().iter();
    chains.find(|it| it["chain"]["name"] == chain).unwrap()
}

/// Data that failed a check is withheld from a program for each chain as it is
/// for one. The gravest failure says how it ended: a check that failed, then a
/// policy, then a node. In which order the chains are named is no part of it.
#[test]
fn a_failed_check_is_withheld_on_each_of_several_chains() {
    const MISSING: &str = "no/such/file.json.gz";
    let check = ["show", PROXY, "--check-slot", "0=_owner"];
    for chains in ["hoodi,base", "base,hoodi"] {
        for base in [BASE.1, MISSING] {
            let user = User::on(BASE);
            let (code, answer) = on_two_chains(&user, chains, base, &check);
            assert_eq!((code, &answer["ok"]), (4, &json!(false)), "{answer}");
            let failed = of_chain(&answer, "hoodi");
            assert_eq!(failed["error"]["code"], "slot_mismatch", "{failed}");
            for of_answer in ["data", "refs", "trust"] {
                assert_eq!(failed.get(of_answer), None, "{failed}");
            }
            // It gave no handle either, so none leads to what was withheld.
            let rpc = format!("fixture:{}", HOODI.1);
            let after = user.run(&["show", "@c1", "--chain", "hoodi", "--rpc", &rpc]);
            assert_eq!(after.code, 2, "{}", after.shown());
        }
        // A policy turns down an answer that is whole, and is graver than a
        // node that gives none.
        let user = User::on(BASE);
        let strict = ["show", "latest", "--strict=unnamed"];
        let (code, answer) = on_two_chains(&user, chains, MISSING, &strict);
        assert_eq!(code, 3, "{answer}");
        let refused = of_chain(&answer, "hoodi");
        assert!(refused["data"].is_object(), "{refused}");
    }
}

/// What is wrong with a question is wrong on every chain, so no node is asked.
/// Here none could be.
#[test]
fn a_question_that_is_wrong_is_sent_to_no_chain() {
    let user = User::on(("mainnet", "no/such/file.json.gz"));
    let rpc = "fixture:no/such/file.json.gz";
    for line in [
        &["show", "latest", "--block", "latest"][..],
        &["show", "latest", "--check-slot", "0=_owner"],
    ] {
        let mut command = user.command(&[line, &["--chain", "mainnet,base"]].concat());
        let output = command.env("ETHM_RPC_BASE", rpc).output().unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(2), "{line:?}: {errors}");
        assert_eq!(errors.matches("error:").count(), 1, "{line:?}: {errors}");
        assert!(!errors.contains("no/such"), "{line:?}: {errors}");
    }
}

/// `ETHM_CHAIN` names what `--chain` can name.
#[test]
fn the_environment_names_several_chains_too() {
    let user = User::on(BASE);
    let ask = |line: &[&str], of_environment: Option<&str>| {
        let mut command = user.command(line);
        command.env("ETHM_RPC_HOODI", format!("fixture:{}", HOODI_BLOCK.1));
        command.envs(of_environment.map(|it| ("ETHM_CHAIN", it)));
        let output = command.output().unwrap();
        (output.status.code().unwrap(), output.stdout)
    };
    let flag = ask(&["show", "latest", "--chain", "hoodi,base"], None);
    assert_eq!(flag.0, 0);
    assert_eq!(ask(&["show", "latest"], Some("hoodi,base")), flag);
    // A flag goes before it.
    let one = ask(&["show", "latest", "--chain", "base"], None);
    let named = ["show", "latest", "--chain", "base"];
    assert_eq!(ask(&named, Some("hoodi,base")), one);
    for (line, chains) in [("latest", "hoodi,nowhere"), ("latest", ",")] {
        assert_eq!(ask(&["show", line], Some(chains)).0, 2, "{chains}");
    }
    assert_eq!(ask(&["tail", "USDC"], Some("hoodi,base")).0, 2);
}

/// A chain that fails takes nothing from the one that answers.
#[test]
fn a_chain_that_fails_does_not_hide_the_other() {
    let user = User::on(BASE);
    let mut command = user.command(&["show", "latest", "--chain", "hoodi,base"]);
    command.env("ETHM_RPC_HOODI", "fixture:no/such/file.json.gz");
    let output = command.output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("base block"), "{text}");
    assert_ne!(output.status.code(), Some(0));
    let errors = String::from_utf8(output.stderr).unwrap();
    assert!(errors.contains("hoodi"), "{errors}");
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

// --- What is proven, and what a node says instead ---

/// A proof that does not lead to its state root is no missing proof. The node
/// that gave it is not asked for its word instead.
#[test]
fn a_proof_that_fails_is_never_answered_by_the_word_of_the_node() {
    let (user, chain) = User::on_copy(HOODI);
    for more in [&["--verify"][..], &["--strict"], &["--verify", "--json"]] {
        assert_eq!(user.run(&[&["show", PROXY], more].concat()).code, 0);
    }
    user.run(&["daemon", "stop"]);
    let mut changed = 0;
    for entry in fs::read_dir(chain.join("proofs")).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        let other = text.replace("\"balance\":\"0x0\"", "\"balance\":\"0x1\"");
        changed += usize::from(other != text);
        fs::write(path, other).unwrap();
    }
    assert!(changed > 0);
    for more in [&["--verify"][..], &["--strict"], &["--strict=dark"]] {
        let ran = user.run(&[&["show", PROXY], more].concat());
        assert_eq!((ran.code, ran.stdout.as_str()), (4, ""), "{}", ran.stderr);
    }
    let ran = user.run(&["show", PROXY, "--verify", "--json"]);
    assert_eq!(ran.code, 4, "{}", ran.shown());
    assert_eq!(ran.json()["error"]["code"], "check_failed");
    assert!(ran.json().get("data").is_none(), "{}", ran.stdout);
}

/// Nobody names the chain. The recording has it, so nothing takes it for
/// mainnet, and what no proof is for is answered and turned down.
#[test]
fn a_recording_says_which_chain_a_strict_question_is_on() {
    for (recording, chain) in [(BASE, "base"), (HOODI_BLOCK, "hoodi")] {
        let user = User::on(recording);
        let rpc = format!("fixture:{}", recording.1);
        let mut command = user.command(&["show", "latest", "--rpc", &rpc, "--strict", "--json"]);
        command.env_remove("ETHM_NETWORK");
        command.env_remove(format!("ETHM_RPC_{}", chain.to_uppercase()));
        let output = command.output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(3), "{text}");
        let answer: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(answer["chain"]["name"], chain);
        assert_eq!(answer["data"]["kind"], "block");
        assert_eq!(answer["error"]["code"], "strict");
    }
}

// --- What the options do ---

/// An output is named by its name or its place, however the ABI calls it.
#[test]
fn an_output_with_a_name_has_a_place_too() {
    let user = User::on(MAINNET);
    let line = [
        "call",
        "UniswapV3QuoterV2",
        "quoteExactInputSingle",
        "(WETH,USDC,10ether,500,0)",
        "--json",
    ];
    for unit in ["amountOut=USDC", "0=USDC"] {
        let ran = user.run(&[&line[..], &["--unit", unit]].concat());
        assert_eq!(ran.code, 0, "{}", ran.shown());
        let outputs = &ran.json()["data"]["calls"][0]["outputs"];
        assert_eq!(outputs[0]["name"]["text"], "amountOut");
        assert_eq!(outputs[0]["amount"]["scaled"], "16391.617176", "{unit}");
        assert!(outputs[1].get("amount").is_none(), "{unit}");
    }
    let ran = user.run(&[&line[..], &["--unit", "9=USDC"]].concat());
    assert_eq!(ran.code, 2, "{}", ran.shown());
}

fn abi_file(user: &User, name: &str, function: &Value) -> String {
    let file = user.home.join(name);
    fs::write(&file, json!([function]).to_string()).unwrap();
    file.display().to_string()
}

fn slot0(first: &str) -> Value {
    let output = |name: &str, kind: &str| json!({ "name": name, "type": kind });
    json!({
        "type": "function", "name": "slot0", "stateMutability": "view", "inputs": [],
        "outputs": [
            output(first, "uint160"), output("b", "int24"), output("c", "uint16"),
            output("d", "uint16"), output("e", "uint16"), output("f", "uint8"),
            output("g", "bool"),
        ],
    })
}

/// A View keeps where its names came from, so asking for it again does not
/// make them better than they were.
#[test]
fn a_saved_view_says_that_its_names_were_given() {
    let user = User::on(MAINNET);
    let file = abi_file(&user, "pool.json", &slot0("myPrice"));
    let first = user.text(&["call", V3_POOL, "slot0", "--abi", &file]);
    assert!(first.contains(" · given abi\n"), "{first}");
    assert!(first.contains("myPrice"), "{first}");
    // Without the file the contract has the name that others know it by. The
    // outputs are still those of the file.
    let again = user.text(&["call", "@v1"]);
    assert!(again.contains(" · given abi\n"), "{again}");
    let outputs = |text: &str| text.split_once('\n').unwrap().1.to_owned();
    assert_eq!(outputs(&again), outputs(&first));
    let answer = user.run(&["call", "@v1", "--json"]).json();
    assert_eq!(answer["data"]["calls"][0]["names"], "given_abi");
}

/// Each file names the contract with its function, and none of the others.
#[test]
fn several_abi_files_each_name_their_own_contract() {
    let user = User::on(MAINNET);
    let pool = abi_file(&user, "pool.json", &slot0("myPrice"));
    let other = abi_file(
        &user,
        "other.json",
        &json!({
            "type": "function", "name": "mine", "stateMutability": "view",
            "inputs": [], "outputs": [{ "name": "myOwn", "type": "uint256" }],
        }),
    );
    for files in [[&other, &pool], [&pool, &other]] {
        let abis = ["--abi", files[0], "--abi", files[1]];
        let text = user.text(&[&["call", V3_POOL, "slot0"][..], &abis].concat());
        assert!(
            text.contains("myPrice") && !text.contains("myOwn"),
            "{text}"
        );
    }
    // In a batch the ABIs that others have go first, and the files are for
    // what nobody describes.
    let calls = user.home.join("calls.txt");
    fs::write(&calls, "USDC decimals()(uint8)\n").unwrap();
    let calls = calls.display().to_string();
    let answer = user.run(&[
        "call", "--batch", &calls, "--abi", &pool, "--abi", &other, "--json",
    ]);
    assert_eq!(answer.code, 0, "{}", answer.shown());
    assert_ne!(answer.json()["trust"]["names"], "given_abi");
}

// --- Batches ---

/// One line that is no call takes nothing from the others.
#[test]
fn a_malformed_line_is_wrong_by_itself() {
    let user = User::on(MAINNET);
    let calls = user.home.join("calls.txt");
    fs::write(
        &calls,
        "USDC decimals()(uint8)\nUniswapV3QuoterV2 quoteExactInputSingle (WETH,USDC\nUSDC\n",
    )
    .unwrap();
    let calls = calls.display().to_string();
    let ran = user.run(&["call", "--batch", &calls, "--json"]);
    assert_eq!(ran.code, 2, "{}", ran.shown());
    let answer = ran.json();
    let all = answer["data"]["calls"].as_array().unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0]["outputs"][0]["value"], "6");
    for wrong in &all[1..] {
        assert_eq!(wrong["ended"], "no_answer", "{wrong}");
        assert_eq!(wrong["problem"]["is_usage"], true, "{wrong}");
    }
}

/// The room is what somebody pays for, so nothing is worth going over it. How
/// far to trust an answer and that there is more go last. A line is a mark and
/// its end at the least.
#[test]
fn no_card_is_longer_than_its_cap() {
    let ask = |recording: (&'static str, &'static str), lines: &[&[&str]]| {
        let user = User::on(recording);
        for line in lines {
            for most in [0, 2, 20, 50, 80, 120, 150, 200, 300] {
                let cap = most.to_string();
                let text = user.text(&[*line, &["--max-chars", &cap]].concat());
                assert!(text.chars().count() <= most, "{most} {line:?}: {text}");
                if most >= 80 {
                    let first = text.lines().next().unwrap();
                    assert!(
                        first.starts_with("mainnet") && first.contains(" · rpc"),
                        "{text}"
                    );
                    assert!(
                        text.lines().last().unwrap().starts_with('…'),
                        "{most}: {text}"
                    );
                }
            }
        }
    };
    let logs = ["logs", "USDC", "Transfer", "--last", "5"];
    let with = |more: &[&'static str]| [&logs[..], more].concat();
    let lines = [with(&[]), with(&["--net"]), with(&["--group", "to"])];
    ask(LOGS, &lines.each_ref().map(|it| &it[..]));
    ask(MAINNET, &[&["show", "vitalik.eth"], &["show", "USDC"]]);
    ask(
        CHANGES,
        &[
            &["tail", V3_POOL, "--last", "4"],
            &["diff", V3_POOL, "--last", "10"],
        ],
    );
}

/// A command that is printed can be run, however little room there is.
#[test]
fn a_tight_cap_names_no_command_without_its_handle() {
    let user = User::on(MAINNET);
    let line = ["call", "--batch", QUOTES, "--unit", "amountOut=USDC"];
    let whole = user.text(&line);
    for most in (0..=whole.chars().count() + 1).step_by(20) {
        let text = user.text(&[&line[..], &["--max-chars", &most.to_string()]].concat());
        // What the answer is of, and how much of it is not here, is always
        // said.
        let must = |line: &&str| line.starts_with("mainnet") || line.starts_with('…');
        let least = text.lines().filter(must);
        let least: usize = least.map(|line| line.chars().count() + 1).sum();
        assert!(text.chars().count() <= most.max(least), "{most}: {text}");
        for next in text.lines().filter(|line| line.starts_with("next")) {
            let commands = next.trim_start_matches("next").trim().split(" · ");
            for command in commands {
                let words: Vec<&str> = command.split(' ').collect();
                let is_whole = words.len() == 3 && words[2].starts_with("@v");
                assert!(is_whole, "{most}: {text}");
                // It is of a call that can be seen.
                assert!(text.contains(&format!("\n{} ", words[2])), "{most}: {text}");
            }
        }
    }
}

/// A pipe that nobody ends takes no more than the time of the command.
#[test]
fn a_batch_that_never_ends_is_given_up() {
    let user = User::on(MAINNET);
    let start = Instant::now();
    let mut child = user
        .command(&["call", "--batch", "--timeout", "300ms"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut open = child.stdin.take().unwrap();
    open.write_all(b"USDC decimals()(uint8)\n").unwrap();
    // `wait_with_output` closes only what the child still has.
    let output = child.wait_with_output().unwrap();
    drop(open);
    let said = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(5), "{said}");
    assert!(output.stdout.is_empty() && said.contains("300"), "{said}");
    assert!(start.elapsed() < Duration::from_secs(10));
}

/// What is read has a bound before it is kept, and each is said.
#[test]
fn a_question_that_is_too_large_is_refused() {
    let user = User::on(MAINNET);
    let ask = |text: &str| {
        let file = user.home.join("calls.txt");
        fs::write(&file, text).unwrap();
        let ran = user.run(&["call", "--batch", &file.display().to_string()]);
        assert_eq!((ran.code, ran.stdout.as_str()), (2, ""), "{}", ran.stderr);
        ran.stderr
    };
    assert!(ask(&"USDC decimals()(uint8)\n".repeat(501)).contains("500"));
    let large = format!("# {}\n", "x".repeat(1_000)).repeat(5_000);
    assert!(ask(&large).contains("4 MB"));

    let abi = user.home.join("abi.json");
    let file = fs::File::create(&abi).unwrap();
    let abi = abi.display().to_string();
    // One that is too large, and three that are when they are taken together.
    for (megabytes, times) in [(33, 1), (11, 3)] {
        file.set_len(megabytes << 20).unwrap();
        let given = ["--abi", &abi].repeat(times);
        let ran = user.run(&[&["call", V3_POOL, "slot0"], &given[..]].concat());
        assert_eq!((ran.code, ran.stdout.as_str()), (2, ""), "{}", ran.stderr);
        assert!(ran.stderr.contains("is the most"), "{}", ran.stderr);
    }
}

/// A block can be named by how far back it is, so nobody has to work out its
/// number from what another command printed.
#[test]
fn a_block_is_named_by_how_far_back_it_is() {
    let user = User::on(LOGS);
    let ask = |blocks: &[&str]| {
        let line = ["logs", "USDC", "Transfer", "--top", "2", "--json"];
        let answer = user.run(&[&line, blocks].concat());
        assert_eq!(answer.code, 0, "{}", answer.shown());
        answer.json()["data"].clone()
    };
    let last = ask(&["--last", "5"]);
    assert_eq!(ask(&["--from", "-4"]), last);
    assert_eq!(ask(&["--from=latest-4", "--to", "latest"]), last);
    let block = user.run(&["show", "USDC", "--block", "latest-x"]);
    assert_eq!(block.code, 2, "{}", block.shown());
}
