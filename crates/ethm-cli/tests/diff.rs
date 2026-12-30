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
/// answers are at most 400 tokens by a real tokenizer.
#[test]
fn default_text_stays_inside_the_character_and_token_budget() {
    let tokenizer = tiktoken_rs::o200k_base().unwrap();
    let mut tokens: Vec<usize> = Vec::new();
    for (name, _, _) in SNAPSHOTS {
        let text = fs::read_to_string(snapshot(name)).unwrap();
        assert!(
            text.chars().count() <= 1_000,
            "{name}: {} characters",
            text.chars().count()
        );
        tokens.push(tokenizer.encode_ordinary(&text).len());
    }
    tokens.sort_unstable();
    println!("tokens per snapshot: {tokens:?}");
    let p95 = tokens[(tokens.len() * 95).div_ceil(100) - 1];
    assert!(p95 <= 400, "p95 is {p95} tokens, all: {tokens:?}");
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

#[test]
fn strict_fails_on_what_its_policy_names_and_only_then() {
    // Sepolia transaction 0 is one token transfer: two located writes.
    assert_eq!(diff(&[SEPOLIA, "--tx", "0", "--strict"]).code, 0);
    assert_eq!(diff(&[SEPOLIA, "--tx", "0", "--strict=dark"]).code, 0);
    assert_eq!(diff(&[SEPOLIA, "--tx", "0", "--strict=unverified"]).code, 0);
    let unnamed = diff(&[SEPOLIA, "--tx", "0", "--strict=unnamed"]);
    assert_eq!(unnamed.code, 3);
    // The answer is printed in full before the policy fails.
    assert_eq!(unnamed.stdout, diff(&[SEPOLIA, "--tx", "0"]).stdout);

    assert_eq!(diff(&[SEPOLIA, "--strict"]).code, 3);
    // Mainnet transaction 0 has no dark write and no committed value.
    assert_eq!(diff(&[MAINNET, "--tx", "0", "--strict"]).code, 0);
    assert_eq!(diff(&[MAINNET, "--tx", "0", "--strict=unverified"]).code, 3);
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

/// Stored mutant: a layout with one member moved inside its slot. The block
/// writes the bits the file no longer explains.
#[test]
fn a_layout_with_a_shifted_offset_is_contradicted_and_loses_its_grade() {
    let truth = diff(&[SEPOLIA, "--layout", BONDING_CURVE, "--all"]);
    assert_eq!(truth.code, 0);
    assert!(truth.stdout.contains(
        "_state[0x2b14…eb8b].preGraduationReferenceBlock  → 12,443,005  chain hash build"
    ));

    let mutant = diff(&[SEPOLIA, "--layout", SHIFTED, "--all"]);
    assert_eq!(mutant.code, 4);
    assert!(mutant.stderr.contains("layout contradiction"));
    assert!(
        mutant
            .stdout
            .contains("layout entry _state contradicted: unexplained_bits")
    );
    let state: Vec<&str> = mutant
        .stdout
        .lines()
        .filter(|line| line.contains("_state["))
        .collect();
    assert!(!state.is_empty());
    for line in state {
        assert!(
            !line.contains("build"),
            "a contradicted entry kept its grade: {line}"
        );
        assert!(
            line.contains("?  "),
            "a contradicted name is printed as proven: {line}"
        );
    }
    // The other entries of the same file were not contradicted.
    assert!(
        mutant
            .stdout
            .contains("_creatorFeeAccrued[0x2b14…eb8b]  → 10,368,944  chain hash build")
    );

    let answer = json(&[SEPOLIA, "--layout", SHIFTED]);
    assert_eq!(
        answer["data"]["contradictions"].as_array().unwrap().len(),
        55
    );
    assert_eq!(
        answer["data"]["contradictions"][0]["kind"],
        "unexplained_bits"
    );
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
