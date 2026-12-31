//! The day a chain forks, as a user of `ethm` sees it: one daemon, running
//! since before the fork, that nobody touches. And the registry that names a
//! block with no other source.

mod common;

use std::{fs, path::Path};

use common::{FORK, User, root};
use ethm_registry::{LocalTree, ingest_answers, seal};
use serde_json::json;

const LAST_BEFORE: &str = "0x553c36f941bb091b72634d1bdb723ab0ce5e22e8d6c49c0a03268441e45936a8";
const FIRST_AFTER: &str = "0x1ce1785636f6cdaaf0daf4a5e5e8a0103b7dfc91b5d89f3683d809c3fb82aa35";
const NEXT: &str = "0x52b367e664936854347091aee7660d38a899b0e8ef91cd6436c46ae44e66a854";
/// 4,219,717 with a header that leaves out what the fork added.
const MUTANT: &str = "fixtures/mutants/fork/hoodi-4219717-without-commitment.json";
/// A token that is written to in 4,219,716.
const TOKEN: &str = "0x4d0bd81f772b980ba7f07b6ce8b23d71a86e4b25";

const BANNER: &str = "UNVERIFIED: this pre-fork header commits to no Change List";

fn head(chain: &Path, hash: &str) {
    let head = json!({ "latest": hash, "finalized": hash });
    fs::write(chain.join("HEAD"), head.to_string()).unwrap();
}

/// A user on a copy of the recording whose sources are only in a registry.
fn user() -> (User, std::path::PathBuf, String) {
    let (user, chain) = User::on_copy(FORK);
    let dir = user.home.join("registry");
    let tree = LocalTree::new(&dir);
    ingest_answers(&chain.join("sources"), &tree).unwrap();
    seal(&tree).unwrap();
    fs::remove_dir_all(chain.join("sources")).unwrap();
    (user, chain, dir.to_str().unwrap().into())
}

fn pid(user: &User) -> String {
    let status = user.text(&["daemon", "status"]);
    let (_, rest) = status.split_once("pid ").unwrap();
    rest.split(' ').next().unwrap().into()
}

#[test]
fn a_running_daemon_goes_through_the_fork_alone() {
    let (user, chain, registry) = user();
    let show = |what: &str| user.run(&["show", what, "--registry", &registry]);

    head(&chain, LAST_BEFORE);
    let before = show("latest");
    assert_eq!(before.code, 0, "{}", before.shown());
    let text = before.stdout;
    assert!(text.contains("hoodi block 4,219,716"), "{text}");
    assert!(text.contains(BANNER), "{text}");
    assert!(text.contains("named 4 (33%)"), "{text}");
    assert!(!text.contains("  chain "), "{text}");
    let contract = show(TOKEN);
    assert_eq!(contract.code, 0, "{}", contract.shown());
    let daemon = pid(&user);

    for (hash, number) in [(FIRST_AFTER, "4,219,717"), (NEXT, "4,219,718")] {
        head(&chain, hash);
        let after = show("latest");
        assert_eq!(after.code, 0, "{}", after.shown());
        let (first, rest) = after.stdout.split_once('\n').unwrap();
        assert!(first.contains(number), "{first}");
        assert!(first.ends_with(" · checked"), "{first}");
        assert!(rest.contains("  chain "), "{rest}");
        assert!(!after.stdout.contains("UNVERIFIED"), "{}", after.stdout);
    }
    assert!(show("latest").stdout.contains("chain hash build"));
    // What was not checked before the fork is still not checked after it.
    assert!(show("4219716").stdout.contains(BANNER));
    assert_eq!(pid(&user), daemon);
}

#[test]
fn a_block_after_the_fork_with_no_commitment_stops_the_answer() {
    let (user, chain, _) = user();
    head(&chain, LAST_BEFORE);
    user.text(&["show", "latest"]);

    let file = root().join(MUTANT);
    let mutant: serde_json::Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let hash = mutant["block_hash"].as_str().unwrap();
    fs::write(
        chain.join(format!("blocks/{hash}.json")),
        mutant.to_string(),
    )
    .unwrap();
    head(&chain, hash);
    let wanted = "block 4219717 is after the hoodi fork, and its header commits to no change list";
    for args in [
        &["show", "latest"][..],
        &["tail"],
        &["show", "4219717"],
        &["diff", MUTANT],
    ] {
        let ran = user.run(args);
        assert_eq!(ran.code, 4, "{args:?}: {}", ran.shown());
        assert!(ran.shown().contains(wanted), "{args:?}: {}", ran.shown());
        assert_eq!(ran.stdout, "", "{args:?}");
    }
}

/// A whole block and a tail are named from the snapshot alone. With no
/// registry they are not, for nobody asks another service about each of the
/// contracts of a block.
#[test]
fn a_registry_names_a_block_nobody_asked_a_contract_of() {
    let (user, _, registry) = user();
    let alone = user.text(&["show", "4219718"]);
    assert!(alone.contains("named 0 (0%)"), "{alone}");
    let with = user.text(&["show", "4219718", "--registry", &registry]);
    assert!(with.contains("named 2 (40%)"), "{with}");
    assert!(with.contains("_balances["), "{with}");
    let tail = user.text(&["tail", "--from", "4219716", "--registry", &registry]);
    assert!(tail.contains("named 6 (26%)"), "{tail}");

    // The same registry from the environment.
    let mut command = user.command(&["show", "4219718"]);
    let output = command.env("ETHM_REGISTRY", &registry).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("named 2 (40%)"));

    let status = user.text(&["daemon", "status"]);
    let line = format!("  layouts {registry} · registry snapshot 1 0x");
    assert!(status.contains(&line), "{status}");
}

#[test]
fn a_registry_that_is_gone_or_damaged() {
    let (user, _, registry) = user();
    let nowhere = user.home.join("nowhere");
    let ran = user.run(&["show", "4219718", "--registry", nowhere.to_str().unwrap()]);
    assert_eq!(ran.code, 0, "{}", ran.shown());
    assert!(ran.stdout.contains("named 0 (0%)"), "{}", ran.stdout);
    assert!(ran.stdout.contains("has no snapshot"), "{}", ran.stdout);

    // One byte of a layout, in a file the snapshot has the hash of.
    let layouts = Path::new(&registry).join("layouts");
    for file in fs::read_dir(layouts).unwrap() {
        let file = file.unwrap().path();
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, text.replacen("_balances", "_balancez", 1)).unwrap();
    }
    let ran = user.run(&["show", "4219718", "--registry", &registry]);
    assert_eq!(ran.code, 4, "{}", ran.shown());
    assert!(ran.stderr.contains("layouts/0x"), "{}", ran.shown());
}
