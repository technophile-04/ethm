//! The jobs as an operator runs them: the binary, on recorded chains, and
//! what it says with its exit code.

mod common;

use std::{
    fs,
    process::{Command, Stdio},
};

use common::{FIRST_AFTER, Fork, LAST_BEFORE, NEXT, Scratch, fixtures};
use ethm_registry::Row;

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

    // The list of what to look at next comes from the rows that were kept.
    let out = me.text(&format!("probe {} --worst 1 --block 4219717", fork(&chain)));
    assert_eq!(out.lines().count(), 2, "{out}");
}

#[test]
fn what_fails_a_check_is_told_from_what_is_missing() {
    let me = Operator::new();
    me.refused("score --network nowhere", 2);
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
    assert_eq!(one.refused(&line, 5), "error: 2 blocks are missing\n");
}

/// The README shows a registry being made. Its examples run here in their
/// order, in one tree.
#[test]
fn the_examples_in_the_readme_are_what_is_printed() {
    let readme = fs::read_to_string(fixtures().join("../README.md")).unwrap();
    let me = Operator::new();
    let mut count = 0;
    for block in readme.split("```console\n").skip(1) {
        let block = block.split("```").next().unwrap();
        for example in block.split("$ ethm-registry ").skip(1) {
            let (line, wanted) = example.split_once('\n').unwrap();
            assert_eq!(me.text(line), wanted, "{line}");
            count += 1;
        }
    }
    assert_eq!(count, 5);
}
