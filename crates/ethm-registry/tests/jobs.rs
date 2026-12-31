//! The jobs as an operator runs them: the binary, on recorded chains, and
//! what it says with its exit code.

mod common;

use std::{
    fs,
    process::{Command, Stdio},
};

use common::{FIRST_AFTER, Fork, LAST_BEFORE, NEXT, Scratch, copy, fixtures};
use ethm_registry::Row;
use serde_json::Value;

/// An operator with a tree of their own.
struct Operator(Scratch);

impl Operator {
    fn new() -> Self {
        Self(Scratch::new())
    }

    /// Runs a job from the root of the workspace.
    fn run(&self, line: &str) -> (i32, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_ethm-registry"))
            .args(line.split_whitespace())
            .current_dir(fixtures().join(".."))
            .arg("--tree")
            .arg(self.0.0.join("tree"))
            .env_clear()
            .env("ETHM_HOME", self.0.0.join("home"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (
            output.status.code().unwrap(),
            text(output.stdout),
            text(output.stderr),
        )
    }

    fn text(&self, line: &str) -> String {
        let (code, out, error) = self.run(line);
        assert_eq!(code, 0, "{line}: {out}{error}");
        out
    }

    fn refused(&self, line: &str, code: i32) -> String {
        let (got, out, error) = self.run(line);
        assert_eq!(got, code, "{line}: {out}{error}");
        error
    }

    fn rows(&self, line: &str) -> Vec<Row> {
        let text = self.text(&format!("score --json {line}"));
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn legacy() -> String {
    "--network mainnet --rpc fixture:fixtures/chains/mainnet-legacy".into()
}

fn fork(fork: &Fork) -> String {
    format!("--network hoodi --rpc fixture:{}", fork.dir.0.display())
}

#[test]
fn getters_become_layouts_and_views_do_not() {
    let me = Operator::new();
    let node = legacy();
    let out = me.text(&format!(
        "probe {node} --plan fixtures/chains/mainnet-legacy/recording.json"
    ));
    let named: Vec<&str> = out
        .lines()
        .filter_map(|line| line.split_once("getter grade: "))
        .map(|(_, named)| named)
        .collect();
    assert_eq!(
        named,
        [
            "balanceOf, allowance, decimals",
            "balanceOf, totalSupply, owner, decimals",
            "balanceOf, totalSupply, nonces"
        ],
        "{out}"
    );
    assert!(
        out.contains(
            "0xae7ab96520DE3A18E5e111B5EaAb095312D7fE84  no layout: every function is only a View"
        ),
        "{out}"
    );
    // WETH's supply is its balance of ether: no slot has it.
    assert!(
        out.contains("  not totalSupply: it reads more than storage"),
        "{out}"
    );
    assert_eq!(
        fs::read_dir(me.0.0.join("tree/layouts")).unwrap().count(),
        3
    );

    // The same work again changes nothing, so there is no new snapshot.
    let first = me.text("snapshot");
    me.text(&format!(
        "probe {node} --plan fixtures/chains/mainnet-legacy/recording.json"
    ));
    assert_eq!(me.text("snapshot"), first);
}

#[test]
fn a_row_is_the_same_each_time() {
    let me = Operator::new();
    let files = "--block-file fixtures/blocks/hoodi-4318120-geth.json \
                 --block-file fixtures/blocks/mainnet-26743249-reth.json \
                 --block-file fixtures/blocks/sepolia-12443005-geth.json";
    let rows = me.rows(files);
    let said: Vec<_> = rows
        .iter()
        .map(|row| (row.writes, row.generic.placed(), row.names.as_str()))
        .collect();
    assert_eq!(
        said,
        [
            (11, 5, "named and checked"),
            (217, 211, "named (unverified)"),
            (686, 646, "named and checked"),
        ]
    );
    let dark: Vec<u64> = rows.iter().map(|row| row.dark).collect();
    assert_eq!(dark, [10, 50, 77]);
    assert!(rows.iter().all(|row| row.snapshot.is_none()
        && row.named.is_none()
        && row.bytecode.is_none()
        && row.recipes.is_none()));

    me.text("ingest --answers fixtures/chains/hoodi-fork/sources");
    me.text("snapshot");
    let chain = Fork::at(NEXT);
    let line = format!("--keep {} --block 4219716 --block 4219718", fork(&chain));
    let rows = me.rows(&line);
    let kept = |number: u64| {
        let file = format!("tree/scores/560048/{number}.json");
        fs::read(me.0.0.join(file)).unwrap()
    };
    let first = [kept(4_219_716), kept(4_219_718)];
    assert_eq!(rows[0].names, "named (unverified)");
    assert_eq!(rows[1].names, "named and checked");
    assert!(rows.iter().all(|row| row.unread == 0));
    // Another run, with the blocks in the other order.
    me.rows(&format!(
        "--keep {} --block 4219718 --block 4219716",
        fork(&chain)
    ));
    assert_eq!([kept(4_219_716), kept(4_219_718)], first);

    // The list of what to look at next comes from the rows that were kept,
    // and a file browser leaves files of its own among them.
    fs::write(me.0.0.join("tree/scores/560048/.DS_Store"), [0, 1]).unwrap();
    let out = me.text(&format!("probe {} --worst 1 --block 4219717", fork(&chain)));
    assert_eq!(out.lines().count(), 2, "{out}");
}

#[test]
fn what_fails_a_check_is_told_from_what_is_missing() {
    let me = Operator::new();
    // Both names of the flag are read by one rule.
    for flag in ["--chain", "--network"] {
        let error = me.refused(&format!("score {flag} nowhere"), 2);
        assert!(
            error.contains("not one of mainnet, sepolia, hoodi"),
            "{error}"
        );
    }
    me.refused("probe --network hoodi --rpc none", 2);
    me.refused("snapshot --verify", 5);
    me.refused("score --block-file nowhere.json", 5);
    let error = me.refused(
        "score --block-file fixtures/mutants/fork/hoodi-4219717-without-commitment.json",
        4,
    );
    assert_eq!(
        error,
        "error: block 4219717 is after the hoodi fork, and its header commits to no change list\n"
    );

    // With no recipes, so that a new one does not change the snapshot.
    fs::create_dir_all(me.0.0.join("tree/recipes")).unwrap();
    me.text("ingest --answers fixtures/chains/hoodi-fork/sources");
    me.text("snapshot");
    me.text("snapshot --verify");
    // The stored mutant is this snapshot with one digit of the root of the
    // layouts changed.
    let file = me.0.0.join("tree/snapshots/1.json");
    let mutant = fixtures().join("mutants/registry/hoodi-fork-snapshot-root-digit.json");
    let (real, mutant) = (fs::read(&file).unwrap(), fs::read(mutant).unwrap());
    assert_eq!(real.len(), mutant.len());
    assert_eq!(real.iter().zip(&mutant).filter(|(a, b)| a != b).count(), 1);
    fs::write(&file, mutant).unwrap();
    for line in [
        "snapshot --verify",
        "score --block-file fixtures/blocks/hoodi-4318120-geth.json",
    ] {
        let error = me.refused(line, 4);
        assert!(error.contains("snapshots/1.json"), "{error}");
    }
}

#[test]
fn an_archive_goes_through_the_fork_and_agrees_with_another() {
    let [one, other] = [Operator::new(), Operator::new()];
    let chain = Fork::at(LAST_BEFORE);
    let line = format!("archive --once --from 4219716 {}", fork(&chain));
    let out = one.text(&line);
    assert!(
        out.contains("UNVERIFIED: the header commits to no change list"),
        "{out}"
    );
    chain.moves_to(NEXT);
    let out = one.text(&line);
    assert!(!out.contains("UNVERIFIED"), "{out}");
    assert!(
        out.ends_with("hoodi 4219716-4219718: 3 of 3 blocks, 0 behind the head, headers checked\n"),
        "{out}"
    );
    other.text(&line);
    let tree = other.0.0.join("tree");
    let compare = format!("compare {} --network hoodi", tree.display());
    assert_eq!(
        one.text(&compare),
        "4219716-4219718: 3 blocks are the same\n"
    );
    let file = tree.join(format!("blocks/560048/4219717-{FIRST_AFTER}.json"));
    fs::remove_file(file).unwrap();
    assert!(one.refused(&compare, 4).contains("1 blocks differ"));
    // Nobody has the blocks before the recording.
    let line = format!("archive --once --from 4219714 {}", fork(&chain));
    let error = one.refused(&line, 5);
    assert!(
        error.starts_with("error: 2 blocks are missing\nhint: nodes drop a Change List"),
        "{error}"
    );
    assert!(error.contains("--bal-rpc <bal-node>") && error.contains("of hoodi"));

    // An archive of another chain, and a range that is still to come.
    let compare = format!("compare {} --network mainnet", tree.display());
    let error = one.refused(&compare, 5);
    assert!(
        error.starts_with(
            "error: the two archives have no range of mainnet in common: the first has no \
             block of it, the second has no block of it\nhint: --network "
        ),
        "{error}"
    );
    let line = format!("archive --once --from 4219719 {}", fork(&chain));
    assert_eq!(
        one.refused(&line, 5),
        "error: no block of that range is settled yet: the last one of hoodi is 4219718, and the \
         head is 4219718\n"
    );
}

/// Filling a day takes minutes, and what was kept is only printed at the end.
#[test]
fn a_long_round_says_how_far_it_is() {
    let me = Operator::new();
    let chain = Fork::at(NEXT);
    let mut head = NEXT;
    for number in 0..70 {
        let tag = number.to_string();
        head = chain.chain.add_child(head, b"[]", &tag).unwrap();
    }
    chain.moves_to(head);
    let (code, out, error) = me.run(&format!("archive --once --from 4219716 {}", fork(&chain)));
    assert_eq!(code, 0, "{error}");
    assert!(out.contains("4219716-4219788: 73 of 73 blocks"), "{out}");
    // On a slow machine there are more of them, for some time goes by too.
    let mut before = 0;
    for line in error.lines().filter(|it| it.contains("blocks")) {
        let done = line.strip_prefix("hoodi: ").unwrap();
        let done = done.strip_suffix(" of 73 blocks, 0 missing").unwrap();
        let done: u64 = done.parse().unwrap();
        assert!(before < done && done <= before + 32, "{error}");
        before = done;
    }
    assert!((64..=73).contains(&before), "{error}");
}

/// Text of a contract's author on the operator's terminal: it starts no new
/// line there, moves no cursor and is not without end.
#[test]
fn a_name_from_outside_is_printed_as_text() {
    let me = Operator::new();
    let answers = fixtures().join("chains/hoodi-fork/sources");
    let file = fs::read_dir(&answers).unwrap().next().unwrap().unwrap();
    let long = "a".repeat(5_000);
    for (dir, label) in [
        ("one", "ok\u{1b}[2Jsnapshot 9\n0x00".to_owned()),
        ("two", long),
    ] {
        let mut answer: Value = serde_json::from_slice(&fs::read(file.path()).unwrap()).unwrap();
        answer["storageLayout"]["storage"][0]["label"] = label.into();
        let dir = me.0.0.join(dir);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(file.file_name()), answer.to_string()).unwrap();
        me.text(&format!("ingest --answers {}", dir.display()));
    }
    let out = me.text(&format!("ingest --answers {}", answers.display()));
    let twins = out.lines().find(|line| line.contains("no grade for"));
    let twins = twins.unwrap_or_else(|| panic!("{out}"));
    assert!(
        out.bytes()
            .all(|byte| byte == b'\n' || (b' '..=b'~').contains(&byte))
    );
    assert!(twins.len() < 600, "{twins}");
    let out = me.text(&format!(
        "ingest --answers {}",
        me.0.0.join("one").display()
    ));
    assert!(!out.contains('\u{1b}') && !out.contains("\n0x00"), "{out}");
}

/// A proof that is wrong is found by a call that reads the slot, long after
/// the account was looked up. That is a failed check, and a proof that is not
/// there is not one.
#[test]
fn a_wrong_proof_inside_a_call_is_a_failed_check() {
    let me = Operator::new();
    let chain = me.0.0.join("chain");
    copy(&fixtures().join("chains/mainnet-legacy"), &chain);
    let line = format!(
        "probe --network mainnet --rpc fixture:{0} --plan {0}/recording.json",
        chain.display()
    );
    let proof = fs::read_dir(chain.join("proofs"))
        .unwrap()
        .find_map(|file| {
            let file = file.unwrap().path();
            let is_weth = file
                .to_str()
                .unwrap()
                .ends_with("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2.json");
            is_weth.then_some(file)
        });
    let proof = proof.unwrap();
    let real = fs::read(&proof).unwrap();
    let mut wrong: Value = serde_json::from_slice(&real).unwrap();
    // The balance of an account, which only the call asks for.
    let slots = wrong["storageProof"].as_array_mut().unwrap();
    let slot = slots
        .iter_mut()
        .find(|slot| slot["key"].as_str().unwrap().starts_with("0x9cca97fb"))
        .unwrap();
    let last = slot["proof"].as_array_mut().unwrap().last_mut().unwrap();
    let mut text = last.as_str().unwrap().to_owned();
    let digit = if text.pop() == Some('0') { '1' } else { '0' };
    text.push(digit);
    *last = text.into();
    fs::write(&proof, wrong.to_string()).unwrap();
    me.refused(&line, 4);

    fs::remove_file(&proof).unwrap();
    let error = me.refused(&line, 5);
    assert_eq!(error, "error: 1 contracts were not probed\n");
    fs::write(&proof, real).unwrap();
    me.text(&line);
}

/// Which proxies are followed when a contract is probed is what the tree
/// says, as when it is scored.
#[test]
fn a_probe_uses_the_rules_of_the_tree() {
    let me = Operator::new();
    let line = "probe --network sepolia --rpc fixture:fixtures/chains/sepolia-proxies \
                --contract 0x341d185ab88f56e45ad59f0cb4ceeed0f1fb6582";
    let built_in = me.run(line);
    let rules = me.0.0.join("tree/rules");
    fs::create_dir_all(&rules).unwrap();
    let rules = rules.join("delegation.json");
    fs::write(&rules, r#"{"delegation":1,"rules":[]}"#).unwrap();
    // Its own code is one jump to the singleton and has no read function.
    assert!(me.text(line).contains("no known read function"));
    assert!(
        !built_in.1.contains("no known read function"),
        "{built_in:?}"
    );
    fs::write(&rules, "[]").unwrap();
    assert!(me.refused(line, 4).contains("rules/delegation.json"));
}

/// After a reorg the head can be below the last final block for a moment.
#[test]
fn a_head_below_the_range_is_no_error() {
    let me = Operator::new();
    let chain = Fork::at(NEXT);
    chain.chain.set_heads(LAST_BEFORE, NEXT);
    let out = me.text(&format!("archive --once {}", fork(&chain)));
    assert!(out.contains(" 0 behind the head"), "{out}");
}

/// The README shows a registry being made. Its examples run here in their
/// order, in one tree.
#[test]
fn the_examples_in_the_readme_are_what_is_printed() {
    let readme = fs::read_to_string(fixtures().join("../README.md")).unwrap();
    let me = Operator::new();
    let (mut count, mut refused) = (0, 0);
    for block in readme.split("```console\n").skip(1) {
        let block = block.split("```").next().unwrap();
        for example in block.split("$ ethm-registry ").skip(1) {
            let (line, wanted) = example.split_once('\n').unwrap();
            // One of them shows a layout being refused.
            let (code, out, error) = me.run(line);
            assert_eq!(out + &error, wanted, "{line}");
            refused += usize::from(code == 4);
            assert!(code == 0 || code == 4, "{line}: exit {code}");
            count += 1;
        }
    }
    assert_eq!((count, refused), (9, 1));
}
