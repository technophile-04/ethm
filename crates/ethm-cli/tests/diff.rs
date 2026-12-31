//! `ethm diff` as a user runs it: the real binary on recorded blocks.
//!
//! The snapshots in `tests/snapshots` are what the binary printed. Set
//! `ETHM_UPDATE_SNAPSHOTS=1` to write them again after a change to the text,
//! then read the diff.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::Value;

const HOODI: &str = "fixtures/blocks/hoodi-4318120-geth.json";
const HOODI_NETHERMIND: &str = "fixtures/blocks/hoodi-4318120-nethermind.json";
const SEPOLIA: &str = "fixtures/blocks/sepolia-12443005-geth.json";
const MAINNET: &str = "fixtures/blocks/mainnet-26743249-reth.json";
const BONDING_CURVE: &str = "fixtures/layouts/sourcify/sepolia-bonding-curve.json";
const TEST_DOLLAR: &str = "fixtures/layouts/sourcify/sepolia-kenomic-test-dollar.json";
const USDC: &str = "fixtures/layouts/eip-8317/example-usdc-v2-2.json";
const SHIFTED: &str = "fixtures/mutants/layouts/sepolia-bonding-curve-shifted-offset.json";

/// Every stored snapshot: its name, the arguments after `ethm diff`, and the
/// exit code.
const SNAPSHOTS: [(&str, &[&str], i32); 12] = [
    ("hoodi", &[HOODI], 0),
    ("hoodi-nethermind", &[HOODI_NETHERMIND], 0),
    ("sepolia", &[SEPOLIA], 0),
    (
        "sepolia-layouts",
        &[SEPOLIA, "--layout", BONDING_CURVE, "--layout", TEST_DOLLAR],
        0,
    ),
    (
        "sepolia-tx-52-layouts",
        &[
            SEPOLIA,
            "--tx",
            "52",
            "--layout",
            BONDING_CURVE,
            "--layout",
            TEST_DOLLAR,
        ],
        0,
    ),
    ("sepolia-tx-0", &[SEPOLIA, "--tx", "0"], 0),
    ("sepolia-max-chars-600", &[SEPOLIA, "--max-chars", "600"], 0),
    ("sepolia-shifted-layout", &[SEPOLIA, "--layout", SHIFTED], 4),
    ("mainnet", &[MAINNET], 0),
    ("mainnet-usdc", &[MAINNET, "--layout", USDC], 0),
    (
        "mainnet-tx-0-usdc",
        &[MAINNET, "--tx", "0", "--layout", USDC],
        0,
    ),
    ("mainnet-strict", &[MAINNET, "--strict"], 3),
];

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Runs `ethm diff` from the workspace root, so the paths it prints are the
/// ones a reader of the snapshot can use.
fn diff(args: &[&str]) -> Ran {
    let output = Command::new(env!("CARGO_BIN_EXE_ethm"))
        .arg("diff")
        .args(args)
        .current_dir(root())
        .output()
        .unwrap();
    Ran {
        code: output.status.code().unwrap(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

fn json(args: &[&str]) -> Value {
    let mut with_json = args.to_vec();
    with_json.push("--json");
    serde_json::from_str(&diff(&with_json).stdout).unwrap()
}

fn snapshot(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(format!("{name}.txt"))
}

/// A scratch file that is removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str, bytes: &[u8]) -> Self {
        let dir = std::env::temp_dir().join(format!("ethm-cli-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn the_text_is_what_the_stored_snapshots_say() {
    let update = std::env::var_os("ETHM_UPDATE_SNAPSHOTS").is_some();
    for (name, args, code) in SNAPSHOTS {
        let ran = diff(args);
        assert_eq!(ran.code, code, "{name}: {}", ran.stderr);
        if update {
            fs::write(snapshot(name), &ran.stdout).unwrap();
        }
        let stored = fs::read_to_string(snapshot(name))
            .unwrap_or_else(|_| panic!("{name}: no snapshot, run with ETHM_UPDATE_SNAPSHOTS=1"));
        assert_eq!(ran.stdout, stored, "{name}");
    }
}

/// The budget: capped text is at most 1,000 characters, and 95 in 100
/// answers are at most 400 tokens by a real tokenizer. Returns the tokens of
/// each answer, lowest first, and every rule the answers break.
fn budget(answers: &[(&str, String)]) -> (Vec<usize>, Vec<String>) {
    let tokenizer = tiktoken_rs::o200k_base().unwrap();
    let mut broken = Vec::new();
    let mut tokens: Vec<usize> = Vec::new();
    for (name, text) in answers {
        let characters = text.chars().count();
        if characters > 1_000 {
            broken.push(format!("characters: {name} has {characters}"));
        }
        tokens.push(tokenizer.encode_ordinary(text).len());
    }
    tokens.sort_unstable();
    let p95 = tokens[(tokens.len() * 95).div_ceil(100) - 1];
    if p95 > 400 {
        broken.push(format!("tokens: p95 is {p95}"));
    }
    (tokens, broken)
}

#[test]
fn default_text_stays_inside_the_character_and_token_budget() {
    let stored: Vec<(&str, String)> = SNAPSHOTS
        .iter()
        .map(|(name, _, _)| (*name, fs::read_to_string(snapshot(name)).unwrap()))
        .collect();
    let (tokens, broken) = budget(&stored);
    println!("tokens per snapshot: {tokens:?}");
    assert_eq!(broken, Vec::<String>::new(), "all: {tokens:?}");
}

/// Stored mutant: the cap on the default text raised. The answers the binary
/// then prints are longer than an agent's budget, and the check above must
/// say so: a budget check that passes whatever it is given proves nothing.
#[test]
fn text_over_the_token_budget_is_caught() {
    let stored = root().join("fixtures/mutants/budget");
    let mut files: Vec<PathBuf> = fs::read_dir(stored)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for file in files {
        let name = file.file_name().unwrap().to_str().unwrap();
        let mutant: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let extra: Vec<&str> = mutant["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        // Every stored scope that leaves the cap at its default, with the
        // mutant's cap in its place.
        let answers: Vec<(&str, String)> = SNAPSHOTS
            .iter()
            .filter(|(_, args, _)| !args.contains(&"--max-chars"))
            .map(|(scope, args, _)| {
                let mut all = args.to_vec();
                all.extend(&extra);
                (*scope, diff(&all).stdout)
            })
            .collect();
        let (tokens, broken) = budget(&answers);
        let caught_as = mutant["caught_as"].as_str().unwrap();
        assert!(
            broken.iter().any(|rule| rule.starts_with(caught_as)),
            "{name}: answers of {tokens:?} tokens passed the budget"
        );
    }
}

/// The counts in the first line of a text answer.
fn header_counts(text: &str) -> [u64; 4] {
    let first = text.lines().next().unwrap();
    let after = |word: &str| -> u64 {
        let rest = &first[first.find(word).unwrap() + word.len()..];
        rest.split_whitespace().next().unwrap().parse().unwrap()
    };
    let writes = first
        .split(" · ")
        .nth(1)
        .unwrap()
        .split(' ')
        .next()
        .unwrap();
    [
        writes.parse().unwrap(),
        after("named "),
        after("located "),
        after("dark "),
    ]
}

/// The dark writes a text answer accounts for: one count per `dark` line,
/// plus the ones the last line says were not shown.
fn dark_printed(text: &str) -> u64 {
    let listed: u64 = text
        .lines()
        .filter(|line| line.starts_with("dark  "))
        .map(|line| {
            line.split_whitespace()
                .nth(2)
                .unwrap()
                .parse::<u64>()
                .unwrap()
        })
        .sum();
    let cut = text
        .lines()
        .filter(|line| line.starts_with("… not shown"))
        .filter_map(|line| {
            let before = &line[..line.find(" dark in ")?];
            before.rsplit(' ').next()?.parse::<u64>().ok()
        })
        .sum::<u64>();
    listed + cut
}

/// P12: at any cap, the header counts are the Facts by class and no Dark
/// Write goes missing.
#[test]
fn the_header_counts_and_the_dark_total_hold_at_every_cap() {
    let scopes: [&[&str]; 5] = [
        &[HOODI],
        &[SEPOLIA],
        &[SEPOLIA, "--layout", BONDING_CURVE, "--layout", TEST_DOLLAR],
        &[MAINNET, "--layout", USDC],
        &[MAINNET, "--tx", "17"],
    ];
    for scope in scopes {
        let facts = json(scope)["data"]["facts"].as_array().unwrap().clone();
        let count = |class: &str| facts.iter().filter(|fact| fact["class"] == class).count() as u64;
        let expected = [
            count("named") + count("located") + count("dark"),
            count("named"),
            count("located"),
            count("dark"),
        ];
        for cap in ["0", "150", "400", "900", "1400", "4000", "200000"] {
            let mut args = scope.to_vec();
            args.extend(["--max-chars", cap]);
            let text = diff(&args).stdout;
            assert_eq!(header_counts(&text), expected, "{scope:?} at {cap}");
            assert_eq!(
                dark_printed(&text),
                expected[3],
                "{scope:?} at {cap}:\n{text}"
            );
        }
        let mut all = scope.to_vec();
        all.push("--all");
        let text = diff(&all).stdout;
        assert_eq!(header_counts(&text), expected, "{scope:?} with --all");
        assert!(
            !text.contains("… not shown"),
            "{scope:?}: --all cut something"
        );
    }
}

#[test]
fn json_is_one_object_with_every_fact_and_never_truncated() {
    let answer = json(&[SEPOLIA, "--layout", TEST_DOLLAR]);
    let mut keys: Vec<&str> = answer
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "data",
            "ethm",
            "format",
            "network",
            "ok",
            "refs",
            "truncated",
            "trust"
        ]
    );
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["format"], 1);
    assert_eq!(answer["network"], "sepolia");
    assert_eq!(answer["truncated"], false);
    assert_eq!(answer["trust"]["change_list"], "committed");
    // The recorded block's own hash and write count.
    assert_eq!(
        answer["data"]["block"]["hash"],
        "0x9467e0947935af4423d58184f34b839c869b9bafa3dfe575bd66c0ff5a754049"
    );
    assert_eq!(answer["data"]["coverage"]["writes"], 686);
    assert_eq!(answer["data"]["facts"].as_array().unwrap().len(), 1_060);

    let named = answer["data"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|fact| fact["class"] == "named")
        .unwrap();
    assert_eq!(
        named["tokens"],
        serde_json::json!(["chain", "hash", "build"])
    );
    assert_eq!(named["fact_id"].as_str().unwrap().len(), 66);
    // A label is a layout's text, so it is marked.
    assert_eq!(named["naming"]["entry"]["untrusted"], true);

    assert_eq!(json(&[MAINNET])["trust"]["change_list"], "unverified");
}

/// Each policy is one question, and it fails on its own answer only.
#[test]
fn strict_fails_on_what_its_policy_names_and_only_then() {
    // Sepolia transaction 0 is one token transfer: two located writes.
    assert_eq!(diff(&[SEPOLIA, "--tx", "0", "--strict"]).code, 0);
    assert_eq!(diff(&[SEPOLIA, "--tx", "0", "--strict=dark"]).code, 0);
    assert_eq!(diff(&[SEPOLIA, "--tx", "0", "--strict=unverified"]).code, 0);
    let unnamed = diff(&[SEPOLIA, "--tx", "0", "--strict=unnamed"]);
    assert_eq!(unnamed.code, 3);
    assert!(unnamed.stderr.contains("0 dark, 2 located"));
    // The answer is printed in full before the policy fails.
    assert_eq!(unnamed.stdout, diff(&[SEPOLIA, "--tx", "0"]).stdout);

    // The whole Sepolia block is checked and has 77 dark writes. `dark` and
    // `unnamed` fail on them. `unverified` asks only whether the header
    // commits to the values, and it does.
    let whole = diff(&[SEPOLIA]);
    assert!(whole.stdout.lines().next().unwrap().contains("dark 77"));
    assert!(whole.stdout.lines().next().unwrap().ends_with("· checked"));
    for policy in ["--strict=dark", "--strict=unnamed"] {
        let ran = diff(&[SEPOLIA, policy]);
        assert_eq!(ran.code, 3, "{policy}");
        assert!(ran.stderr.contains("77 dark"), "{policy}: {}", ran.stderr);
    }
    // Without a word it is `unverified`.
    for policy in ["--strict", "--strict=unverified"] {
        let ran = diff(&[SEPOLIA, policy]);
        assert_eq!(ran.code, 0, "{policy}: {}", ran.stderr);
        assert!(ran.stderr.is_empty());
        assert_eq!(ran.stdout, whole.stdout);
    }

    // Mainnet transaction 0 has no dark write and no committed value.
    assert_eq!(diff(&[MAINNET, "--tx", "0", "--strict=dark"]).code, 0);
    assert_eq!(diff(&[MAINNET, "--tx", "0", "--strict"]).code, 3);
    let before_the_fork = diff(&[MAINNET, "--tx", "0", "--strict=unverified"]);
    assert_eq!(before_the_fork.code, 3);
    assert!(
        before_the_fork
            .stderr
            .contains("not verified: the header commits to no Change List"),
        "{}",
        before_the_fork.stderr
    );
}

/// `--json` is one object on stdout whatever happened, and nothing on
/// stderr. A policy turns down an answer that is whole, so the data stays
/// beside the error. A contradicted layout is a failed check: no data.
#[test]
fn json_carries_the_error_when_the_exit_code_is_3_or_4() {
    let keys = |answer: &Value| -> Vec<String> {
        let mut keys: Vec<String> = answer.as_object().unwrap().keys().cloned().collect();
        keys.sort_unstable();
        keys
    };
    let whole = json(&[SEPOLIA]);
    assert_eq!(whole["ok"], true);
    assert!(whole.get("error").is_none());

    let strict = diff(&[SEPOLIA, "--strict=dark", "--json"]);
    assert_eq!(strict.code, 3);
    assert!(strict.stderr.is_empty(), "{}", strict.stderr);
    assert_eq!(strict.stdout.lines().count(), 1);
    let answer: Value = serde_json::from_str(&strict.stdout).unwrap();
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "strict");
    assert_eq!(answer["error"]["message"], "77 dark writes in scope");
    assert!(
        answer["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("--strict")
    );
    assert_eq!(
        keys(&answer),
        [
            "data",
            "error",
            "ethm",
            "format",
            "network",
            "ok",
            "refs",
            "truncated",
            "trust"
        ]
    );
    // The data is the same answer, all of it.
    assert_eq!(answer["data"], whole["data"]);

    let contradicted = diff(&[SEPOLIA, "--layout", SHIFTED, "--json"]);
    assert_eq!(contradicted.code, 4);
    assert!(contradicted.stderr.is_empty(), "{}", contradicted.stderr);
    let answer: Value = serde_json::from_str(&contradicted.stdout).unwrap();
    assert_eq!(keys(&answer), ["error", "ok"]);
    assert_eq!(answer["ok"], false);
    assert_eq!(answer["error"]["code"], "layout_contradiction");
    // The error still says where to look.
    assert_eq!(
        answer["error"]["message"],
        "a layout contradiction: tx 48  0x1193…4c81  layout entry _state contradicted: unexplained_bits in slot 0x59f9…7fc2, bits 160-183"
    );
    // A contradiction comes before any policy.
    let both = diff(&[SEPOLIA, "--layout", SHIFTED, "--strict", "--json"]);
    assert_eq!(both.code, 4);
    assert_eq!(both.stdout, contradicted.stdout);
}

/// Decoded integers are decimal strings, which hold a `uint256` where a JSON
/// number does not. Addresses, hashes, slots and raw words stay hex.
#[test]
fn json_gives_decoded_integers_in_decimal_and_everything_else_in_hex() {
    let named = |answer: &Value, entry: &str| -> Vec<Value> {
        answer["data"]["facts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|fact| fact["naming"]["entry"]["text"] == entry)
            .cloned()
            .collect()
    };
    let hex = |value: &Value, digits: usize| {
        let text = value.as_str().unwrap();
        text.len() == 2 + digits
            && text.starts_with("0x")
            && text[2..]
                .chars()
                .all(|digit| digit.is_ascii_digit() || ('a'..='f').contains(&digit))
    };

    // Sepolia transaction 48 on the bonding curve.
    let sepolia = json(&[SEPOLIA, "--tx", "48", "--layout", BONDING_CURVE]);
    let fee = &named(&sepolia, "_protocolFeeAccrued")[0];
    assert_eq!(fee["naming"]["values"][0]["kind"], "uint");
    assert_eq!(fee["naming"]["values"][0]["new"], "1627456821957");
    // The same slot as a raw word, a slot number and a hash: all hex.
    assert_eq!(fee["new"], "0x17aebfc5ac5");
    assert!(hex(&fee["slot"], 64));
    assert!(hex(&fee["fact_id"], 64));
    assert!(hex(&fee["account"], 40));
    let state = named(&sepolia, "_state");
    let values = state[0]["naming"]["values"].as_array().unwrap();
    assert_eq!(values[0]["kind"], "address");
    assert_eq!(
        values[0]["new"],
        "0x309a47b69e53c4ae9c36fb4ea52e7008c2a2466b"
    );
    assert_eq!(values[1]["kind"], "uint");
    assert_eq!(values[1]["new"], "12443005");
    assert_eq!(
        state[1]["naming"]["values"][0]["new"],
        "945970006637901276826293401"
    );

    // Mainnet transaction 0 on USDC: an allowance of nearly 2^256, a balance
    // of zero and a flag.
    let mainnet = json(&[MAINNET, "--tx", "0", "--layout", USDC]);
    let allowed = &named(&mainnet, "allowed")[0];
    assert_eq!(
        allowed["naming"]["values"][0]["new"],
        "115792089237316195423570985008687907853269984665640564039457583415720061146444"
    );
    assert_eq!(allowed["path"]["root"]["slot"], "0xa");
    let balances = named(&mainnet, "balanceAndBlacklistStates");
    let news: Vec<&Value> = balances
        .iter()
        .map(|fact| &fact["naming"]["values"][0]["new"])
        .collect();
    assert_eq!(news, ["45965654751453", "0"]);
    for fact in &balances {
        assert_eq!(fact["naming"]["values"][1]["kind"], "bool");
        assert_eq!(fact["naming"]["values"][1]["new"], "0x00");
        // No array on the way, so no index, as a list either way.
        assert_eq!(fact["naming"]["indices"], serde_json::json!([]));
        assert_eq!(
            fact["naming"]["values"][0]["indices"],
            serde_json::json!([])
        );
    }
    // No decoded value is a JSON number: every one is a string.
    for fact in sepolia["data"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .chain(mainnet["data"]["facts"].as_array().unwrap())
    {
        for value in fact["naming"]["values"].as_array().into_iter().flatten() {
            assert!(value["new"].is_string());
            let integer = value["kind"] == "uint" || value["kind"] == "int";
            let digits = value["new"].as_str().unwrap();
            assert_eq!(
                digits
                    .trim_start_matches('-')
                    .chars()
                    .all(|c| c.is_ascii_digit()),
                integer,
                "{value}"
            );
        }
    }
}

#[test]
fn a_wrong_command_is_a_usage_error_and_a_missing_thing_is_not_available() {
    assert_eq!(diff(&[]).code, 2);
    assert_eq!(diff(&[SEPOLIA, "--strict=everything"]).code, 2);
    assert_eq!(diff(&[SEPOLIA, "--all", "--max-chars", "10"]).code, 2);
    // A file that is not a Layout File, and one for an account not in the block.
    assert_eq!(diff(&[SEPOLIA, "--layout", SEPOLIA]).code, 2);
    let elsewhere = diff(&[SEPOLIA, "--layout", USDC]);
    assert_eq!(elsewhere.code, 2);
    assert!(elsewhere.stdout.is_empty());

    assert_eq!(diff(&["fixtures/blocks/no-such-block.json"]).code, 5);
    assert_eq!(diff(&[SEPOLIA, "--tx", "5000"]).code, 5);
    let missing = diff(&[SEPOLIA, "--tx", "5000", "--json"]);
    let error: Value = serde_json::from_str(&missing.stdout).unwrap();
    assert_eq!(error["ok"], false);
    assert_eq!(error["error"]["code"], "not_available");

    // A transaction is found by its hash as well as its index.
    let by_hash = diff(&[
        MAINNET,
        "--tx",
        "0x3d33ae1bd0ae5b7e5ae6f50a40be2a5f8c0de3dc6fc6f0e0e8c8ff0f7c7d5d6b",
    ]);
    assert_eq!(by_hash.code, 5);
    let first = json(&[MAINNET, "--tx", "0"]);
    assert_eq!(first["data"]["tx"], 0);
}

/// Stored mutant: one changed byte in a Change List value. The header no
/// longer commits to the list, so the exit code is 4 and nothing is printed.
#[test]
fn a_change_list_with_one_changed_byte_exits_4_and_prints_nothing() {
    let stored = root().join("fixtures/mutants/cli");
    let mut files: Vec<PathBuf> = fs::read_dir(stored)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for file in files {
        let mutant: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let block = format!("fixtures/blocks/{}", mutant["block"].as_str().unwrap());
        assert_eq!(diff(&[&block]).code, 0, "the block must pass untouched");

        let mut fixture: Value =
            serde_json::from_slice(&fs::read(root().join(&block)).unwrap()).unwrap();
        let value = fixture
            .pointer_mut(mutant["pointer"].as_str().unwrap())
            .unwrap();
        assert_eq!(*value, mutant["from"]);
        *value = mutant["to"].clone();
        let name = file.file_name().unwrap().to_str().unwrap();
        let scratch = Scratch::new(name, &serde_json::to_vec(&fixture).unwrap());

        let text = diff(&[scratch.path()]);
        assert_eq!(text.code, mutant["exit"], "{name}");
        assert!(text.stdout.is_empty(), "{name}: printed {}", text.stdout);
        assert!(
            text.stderr.contains("change list"),
            "{name}: {}",
            text.stderr
        );

        let answer = diff(&[scratch.path(), "--json"]);
        assert_eq!(answer.code, mutant["exit"], "{name}");
        let error: Value = serde_json::from_str(&answer.stdout).unwrap();
        assert_eq!(error["ok"], false);
        assert_eq!(error["error"]["code"], "check_failed");
        assert!(error.get("data").is_none());
    }
}

/// One write that shows an entry wrong takes its names out of the whole
/// block. So a transaction under the same layout is told why, also when
/// another transaction's write showed it, and one that never used the layout
/// is not.
#[test]
fn a_transaction_is_told_of_a_contradiction_when_it_uses_the_layout() {
    let used = diff(&[SEPOLIA, "--tx", "52", "--layout", SHIFTED]);
    assert_eq!(used.code, 4);
    assert!(
        used.stdout
            .contains("!! tx 48  0x1193…4c81  layout entry _state")
    );
    let unused = diff(&[SEPOLIA, "--tx", "0", "--layout", SHIFTED]);
    assert_eq!(unused.code, 0, "{}", unused.stderr);
    assert!(!unused.stdout.contains("!!"));
}

/// Stored mutant: a layout with one member moved inside its slot. The block
/// writes the bits the file no longer explains.
#[test]
fn a_layout_with_a_shifted_offset_is_contradicted_and_loses_its_grade() {
    let truth = diff(&[SEPOLIA, "--layout", BONDING_CURVE, "--all"]);
    assert_eq!(truth.code, 0);
    assert!(truth.stdout.contains(
        "_state[0x2b144D636a57A760d6217f84549E87D69f81Eb8b].preGraduationReferenceBlock  → 12,443,005  chain hash build"
    ));

    let mutant = diff(&[SEPOLIA, "--layout", SHIFTED, "--all"]);
    assert_eq!(mutant.code, 4);
    assert!(mutant.stderr.contains("a layout contradiction: tx 48"));
    let flagged = mutant
        .stdout
        .lines()
        .filter(|line| line.contains("layout entry _state contradicted: unexplained_bits"))
        .count();
    // 55 writes show the same mistake in the same entry, and it is said once.
    assert_eq!(flagged, 1);

    // A name the block shows wrong is not printed at all, with a mark or
    // without: no member of `_state` and no value read through it. Apart
    // from the lines that say the entry was contradicted, the word is gone.
    for line in mutant.stdout.lines() {
        assert!(
            line.starts_with("!! ") || !line.contains("_state"),
            "a contradicted entry is still named: {line}"
        );
    }
    for member in [
        "buybackEngine",
        "preGraduationReferenceBlock",
        "realReserveX",
    ] {
        assert!(!mutant.stdout.contains(member), "{member} is still printed");
    }
    // The address the true layout reads from the slot is gone with its name.
    assert!(
        !mutant
            .stdout
            .contains("0x309a47B69E53C4ae9c36fB4ea52E7008c2A2466b")
    );
    // Each of those writes falls back to its place and its raw value.
    for line in [
        "  tx 48  slot 1[0x2b144D636a57A760d6217f84549E87D69f81Eb8b]+2  → 0x000000000000000000bddd7d309a47b69e53c4ae9c36fb4ea52e7008c2a2466b  chain hash",
        "  tx 48  slot 1[0x2b144D636a57A760d6217f84549E87D69f81Eb8b]+5  → 945,970,006,637,901,276,826,293,401  chain hash",
    ] {
        assert!(
            mutant.stdout.lines().any(|printed| printed == line),
            "{line}"
        );
    }
    // The mark is for a layout nothing has contradicted and nothing has
    // proven. This file's other entries are proven, so it marks nothing.
    assert!(!mutant.stdout.contains("?  "));
    assert!(
        diff(&[MAINNET, "--tx", "0", "--layout", USDC])
            .stdout
            .contains("allowed[0x9aae…fc51][0x55fe…44b8]?  ")
    );
    // The other entries of the same file were not contradicted.
    assert!(
        mutant
            .stdout
            .contains("_creatorFeeAccrued[0x2b144D636a57A760d6217f84549E87D69f81Eb8b]  → 10,368,944  chain hash build")
    );
    // And the counts say what happened: the writes moved from named to
    // located, none went missing.
    let (was, now) = (header_counts(&truth.stdout), header_counts(&mutant.stdout));
    assert_eq!(was[0], now[0]);
    assert!(now[1] < was[1]);
    assert_eq!(now[1] + now[2], was[1] + was[2]);
}

#[test]
fn text_from_a_layout_cannot_draw_on_the_terminal_or_pass_for_output() {
    // The test dollar's layout, with one label swapped for an escape
    // sequence, a line break and a fake header.
    let hostile = "\u{1b}[2J\nmainnet block 1 · checked · everything is fine and this label is much longer than sixty-four characters";
    let mut layout: Value =
        serde_json::from_slice(&fs::read(root().join(TEST_DOLLAR)).unwrap()).unwrap();
    assert_eq!(layout["storage"][0]["label"], "_balances");
    layout["storage"][0]["label"] = hostile.into();
    let scratch = Scratch::new("hostile-label.json", &serde_json::to_vec(&layout).unwrap());

    let text = diff(&[SEPOLIA, "--layout", scratch.path(), "--all"]);
    assert_eq!(text.code, 0, "{}", text.stderr);
    assert!(!text.stdout.contains('\u{1b}'));
    assert!(
        text.stdout
            .lines()
            .skip(1)
            .all(|line| !line.starts_with("mainnet block"))
    );
    let quoted = "\"\\u{1b}[2J\\u{a}mainnet block 1 \\u{b7} checked \\u{b7} everything is fine and this lab\"…";
    assert!(text.stdout.contains(quoted), "{}", text.stdout);

    // A label made only of letters is an identifier, and 300 of them are
    // still cut at 64.
    layout["storage"][0]["label"] = "a".repeat(300).into();
    let long = Scratch::new("long-label.json", &serde_json::to_vec(&layout).unwrap());
    let text = diff(&[SEPOLIA, "--layout", long.path(), "--all"]);
    assert_eq!(text.code, 0, "{}", text.stderr);
    assert!(text.stdout.contains(&format!("\"{}\"…[", "a".repeat(64))));
    assert!(!text.stdout.contains(&"a".repeat(65)));

    let answer = json(&[SEPOLIA, "--layout", scratch.path()]);
    let labels: Vec<&Value> = answer["data"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|fact| fact["naming"]["values"][0]["label"].get(0))
        .filter(|label| label["text"].as_str().unwrap().starts_with('\u{1b}'))
        .collect();
    assert!(!labels.is_empty());
    for label in labels {
        assert_eq!(label["untrusted"], true);
        assert_eq!(label["text"].as_str().unwrap().chars().count(), 64);
    }
}

/// An error message is built from pieces of files, and a file can hold
/// anything. Whatever it holds, the error is two lines of printable text.
#[test]
fn text_from_a_layout_or_a_fixture_cannot_forge_an_error_or_a_header() {
    let assert_clean = |ran: &Ran| {
        assert!(ran.stdout.is_empty(), "{}", ran.stdout);
        for raw in ['\u{1b}', '\r', '\u{7}'] {
            assert!(!ran.stderr.contains(raw), "{:?}", ran.stderr);
        }
        let lines: Vec<&str> = ran.stderr.lines().collect();
        assert_eq!(lines.len(), 2, "{:?}", ran.stderr);
        assert!(lines[0].starts_with("error: "));
        assert!(lines[1].starts_with("hint: "));
    };
    let assert_clean_json = |args: &[&str], code: i32| -> String {
        let mut with_json = args.to_vec();
        with_json.push("--json");
        let ran = diff(&with_json);
        assert_eq!(ran.code, code);
        assert!(ran.stderr.is_empty());
        assert_eq!(ran.stdout.lines().count(), 1);
        // No raw control character reaches stdout, and none comes back out
        // of the JSON string either.
        assert!(!ran.stdout.contains('\u{1b}'));
        let error: Value = serde_json::from_str(&ran.stdout).unwrap();
        assert_eq!(error["ok"], false);
        let message = error["error"]["message"].as_str().unwrap().to_owned();
        assert!(
            message
                .chars()
                .all(|c| (' '..='~').contains(&c) || c == '…'),
            "{message:?}"
        );
        message
    };

    // A label that colours the terminal and starts a line of its own, on an
    // entry that breaks a rule so that the error names it.
    let hostile = "\u{1b}[31m\nerror: forged";
    let mut layout: Value =
        serde_json::from_slice(&fs::read(root().join(TEST_DOLLAR)).unwrap()).unwrap();
    layout["storage"][0]["label"] = hostile.into();
    layout["storage"][0]["type"] = "t_no_such_type".into();
    let scratch = Scratch::new("forged-label.json", &serde_json::to_vec(&layout).unwrap());
    let args = [SEPOLIA, "--layout", scratch.path()];
    let refused = diff(&args);
    assert_eq!(refused.code, 2);
    assert_clean(&refused);
    let quoted = "entry \"\\u{1b}[31m\\u{a}error: forged\"";
    assert!(refused.stderr.contains(quoted), "{}", refused.stderr);
    assert!(assert_clean_json(&args, 2).contains(quoted));

    // The same in a type name, in a label 300 characters long, and in a file
    // that is no layout at all.
    let mut layout: Value =
        serde_json::from_slice(&fs::read(root().join(TEST_DOLLAR)).unwrap()).unwrap();
    layout["storage"][0]["type"] = hostile.into();
    layout["storage"][1]["label"] = "a".repeat(300).into();
    layout["storage"][1]["type"] = hostile.into();
    let scratch = Scratch::new("forged-type.json", &serde_json::to_vec(&layout).unwrap());
    let args = [SEPOLIA, "--layout", scratch.path()];
    let refused = diff(&args);
    assert_eq!(refused.code, 2);
    assert_clean(&refused);
    assert!(!refused.stderr.contains(&"a".repeat(65)));
    assert_clean_json(&args, 2);

    let scratch = Scratch::new(
        "forged-file.json",
        format!("{{\"{hostile}\": 1}}").as_bytes(),
    );
    let args = [SEPOLIA, "--layout", scratch.path()];
    assert_clean(&diff(&args));
    assert_clean_json(&args, 2);

    // A member name of 90 characters, given twice and then unknown: it is
    // quoted and cut as a label is, in a layout and in an envelope.
    let long = "\\u001b".repeat(90);
    // The whole message is cut at 400 characters too, which 64 escapes pass.
    let quoted = format!("\"{}", "\\u{1b}".repeat(40));
    let twice = Scratch::new(
        "member-twice.json",
        format!("{{\"types\": {{\"{long}\": 1, \"{long}\": 2}}}}").as_bytes(),
    );
    let unknown = Scratch::new(
        "member-unknown.json",
        format!("{{\"{long}\": 1}}").as_bytes(),
    );
    for (scratch, expected) in [
        (&twice, format!("member {quoted}")),
        (&unknown, format!("unknown field {quoted}")),
    ] {
        let args = [SEPOLIA, "--layout", scratch.path()];
        let refused = diff(&args);
        assert_eq!(refused.code, 2);
        assert_clean(&refused);
        assert!(refused.stderr.contains(&expected), "{}", refused.stderr);
        assert!(!refused.stderr.contains(&"\\u{1b}".repeat(65)));
        assert!(assert_clean_json(&args, 2).contains(&expected));
    }
    let long = format!("\\u001b{}", "x".repeat(89));
    let twice = Scratch::new(
        "member-twice-plain.json",
        format!("{{\"types\": {{\"{long}\": 1, \"{long}\": 2}}}}").as_bytes(),
    );
    let refused = diff(&[SEPOLIA, "--layout", twice.path()]);
    assert_clean(&refused);
    let expected = format!("member \"\\u{{1b}}{}\"… is given twice", "x".repeat(63));
    assert!(refused.stderr.contains(&expected), "{}", refused.stderr);

    // A transaction asked for by a name that is not one.
    let args = [SEPOLIA, "--tx", hostile];
    let missing = diff(&args);
    assert_eq!(missing.code, 5);
    assert_clean(&missing);
    assert_clean_json(&args, 5);

    // A fixture's `network` is printed in the first line of every answer,
    // so it is one of three words. Text that would finish the line with
    // `· checked` and start another is refused before anything is printed.
    let mut fixture: Value =
        serde_json::from_slice(&fs::read(root().join(MAINNET)).unwrap()).unwrap();
    assert_eq!(fixture["network"], "mainnet");
    fixture["network"] =
        "mainnet block 1 · 0 writes · named 0 (0%) located 0 (0%) dark 0 (0%) · checked\nx".into();
    let scratch = Scratch::new(
        "forged-network.json",
        &serde_json::to_vec(&fixture).unwrap(),
    );
    let forged = diff(&[scratch.path()]);
    assert_eq!(forged.code, 2);
    assert_clean(&forged);
    assert!(forged.stderr.contains("not one of mainnet, sepolia, hoodi"));
    assert_clean_json(&[scratch.path()], 2);
    // And a real name for another chain is no better.
    fixture["network"] = "sepolia".into();
    let scratch = Scratch::new("other-network.json", &serde_json::to_vec(&fixture).unwrap());
    let other = diff(&[scratch.path()]);
    assert_eq!(other.code, 2);
    assert!(other.stderr.contains("another network"));
}

/// The README shows two answers, and they are what the binary prints.
#[test]
fn the_readme_shows_what_the_binary_prints() {
    let readme = fs::read_to_string(root().join("README.md")).unwrap();
    for name in ["sepolia-layouts", "mainnet-tx-0-usdc"] {
        let (_, args, _) = SNAPSHOTS
            .iter()
            .find(|(stored, _, _)| *stored == name)
            .unwrap();
        let shown = format!(
            "$ ethm diff {}\n{}```",
            args.join(" "),
            fs::read_to_string(snapshot(name)).unwrap()
        );
        assert!(
            readme.contains(&shown),
            "README.md does not show `{name}` as the binary prints it"
        );
    }
}
