//! Somebody builds a contract: a Foundry project, a node on this machine and
//! an upgrade between two commands.

mod common;

use std::fs;

use common::project::Developer;

const OWNER: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";
const NOBODY: &str = "0x00000000000000000000000000000000deadbeef";

/// Every one of these is somewhere in the text.
fn says(text: &str, all: &[&str]) {
    for one in all {
        assert!(text.contains(one), "{one:?} is not in\n{text}");
    }
}

#[test]
fn an_upgrade_is_seen_by_the_next_command() {
    let it = Developer::start();

    says(
        &it.text("show CounterProxy"),
        &[
            "local CounterProxy 0xe7f1…0512 @c1 at block 2 · rpc · local abi",
            "erc1967 proxy → Counter 0x5fbd…0aa3",
            "source   Counter · built on this machine · solc 0.8.30",
            "count() 5",
        ],
    );
    let abi = it.text("source CounterProxy --abi");
    says(
        &abi,
        &[
            "read     2  count()(uint256) · owner()(address)",
            "write    2  add(uint256) · initialize(address)",
            "events   1  Added(address,uint256)",
            "errors   1  NotOwner(address)",
        ],
    );
    let before = it.text("source CounterProxy --fn add");
    says(
        &before,
        &["src/Counter.sol · lines ", "|         count += amount;"],
    );
    let missing = it.run("source CounterProxy --fn setStep");
    assert_eq!(missing.code, 5, "{}", missing.shown());
    assert_eq!(it.run("call CounterProxy step").code, 2);

    it.upgrade();

    says(
        &it.text("show CounterProxy"),
        &[
            "at block 4 · rpc · local abi",
            "erc1967 proxy → CounterV2 0xcf7e…0fc9",
            "source   CounterV2 · built on this machine",
            "step() 2",
        ],
    );
    says(
        &it.text("source CounterProxy --abi"),
        &[
            "read     3  count()(uint256) · owner()(address) · step()(uint256)",
            "add(uint256) · add(uint256,uint256)",
        ],
    );
    // All that are called so, with the one that runs before what it replaces.
    let after = it.text("source CounterProxy --fn add");
    says(
        &after,
        &[
            "function add(uint256 amount) external override onlyOwner {",
            "function add(uint256 amount, uint256 times) external onlyOwner {",
        ],
    );
    let (ours, theirs) = (after.find("CounterV2.sol"), after.find("/Counter.sol"));
    assert!(ours < theirs, "{after}");
    says(&it.text("call CounterProxy step"), &["2", "local abi"]);
    says(
        &it.text("diff CounterProxy --last 2"),
        &["Counter 0x5fbd…0aa3", "CounterV2 0xcf7e…0fc9", "1 Upgraded"],
    );
    says(
        &it.text("tail CounterProxy"),
        &["Upgraded implementation CounterV2 0xcf7e…0fc9"],
    );
    says(&it.text("logs CounterProxy"), &["Stepped", "Added"]);
}

#[test]
fn what_would_happen_is_said_with_the_names_of_the_project() {
    let it = Developer::start();
    it.upgrade();
    let sim = |from: &str, call: &str| it.text(&format!("sim CounterProxy {call} --from {from}"));

    says(
        &sim(OWNER, "add(uint256,uint256) 2 3"),
        &[
            "would succeed",
            "local abi",
            "events   1 Added",
            "the node's run and the run here agree",
        ],
    );
    says(
        &sim(NOBODY, "add(uint256) 1"),
        &[
            "would revert",
            "reverts  NotOwner(caller 0x0000…beef)",
            "by the code of CounterV2",
        ],
    );
    // A function of the proxy itself, and a write by the compiler's layout.
    says(
        &sim(OWNER, "upgradeTo Counter --writes"),
        &[
            "1 Upgraded",
            "erc1967.implementation  0xcf7e…0fc9 → 0x5fbd…0aa3",
        ],
    );
    says(
        &sim(OWNER, "add(uint256) 1 --writes"),
        &["count ", "the node's run and the run here agree"],
    );
}

/// An Anvil that was started again has another chain at the same address, and
/// nothing would say so.
#[test]
fn nothing_of_the_node_is_kept_between_commands() {
    let it = Developer::start();
    it.text("show CounterProxy");
    // A command asks from more than one thread, so the order says nothing.
    let asked = |line: &str| {
        it.node.asked();
        it.text(line);
        let mut asked = it.node.asked();
        asked.sort();
        asked
    };
    for line in ["show CounterProxy", "call CounterProxy count"] {
        let (first, again) = (asked(line), asked(line));
        assert_eq!(first, again, "{line}");
        for needed in ["eth_getBlockByNumber", "eth_getCode", "eth_call"] {
            assert!(again.iter().any(|it| it == needed), "{line}: {again:?}");
        }
    }
    let told = it.user.home.join("told");
    let kept = fs::read_dir(told).into_iter().flatten().count();
    assert_eq!(kept, 0);
}

/// The source that runs is what was compiled, and the editor is ahead of it.
#[test]
fn a_file_that_was_edited_since_the_build_is_not_shown_as_what_runs() {
    let it = Developer::start();
    it.upgrade();
    let file = it.project.join("src/CounterV2.sol");
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("amount + step", "amount - step")).unwrap();

    let files = it.text("source CounterProxy");
    says(&files, &["1 file", "  src/Counter.sol  "]);
    says(
        &files,
        &["not the text that was compiled any more, so it is left out: src/CounterV2.sol"],
    );
    let missing = it.run("source CounterProxy --fn setStep");
    assert_eq!(missing.code, 5);
    says(&missing.stderr, &["left out: src/CounterV2.sol"]);
    // The ABI is in the build, and it still is what runs.
    says(&it.text("source CounterProxy --abi"), &["setStep(uint256)"]);
}

#[test]
fn the_source_is_written_where_it_was_asked_for() {
    let it = Developer::start();
    it.upgrade();
    let wrote = it.text("source CounterProxy --to copy");
    says(
        &wrote,
        &[
            "wrote    2 files",
            "in copy",
            "  src/",
            "    Counter.sol",
            "    CounterV2.sol",
        ],
    );
    for name in ["Counter.sol", "CounterV2.sol"] {
        let of = |directory: &str| fs::read(it.project.join(directory).join(name)).unwrap();
        assert_eq!(of("copy/src"), of("src"), "{name}");
    }
    // The same again changes nothing, and what somebody changed stays.
    it.text("source CounterProxy --to copy");
    fs::write(it.project.join("copy/src/Counter.sol"), "mine").unwrap();
    let refused = it.run("source CounterProxy --to copy");
    assert_eq!(refused.code, 2, "{}", refused.shown());
    let mine = fs::read_to_string(it.project.join("copy/src/Counter.sol"));
    assert_eq!(mine.unwrap(), "mine");
}

/// The text of an answer that is turned down is still there to read, and
/// nothing of it is on the disk.
#[test]
fn a_source_that_a_policy_turns_down_is_written_nowhere() {
    let it = Developer::start();
    it.upgrade();
    let to = it.project.join("copy");
    for form in ["", " --json"] {
        let line = format!("source CounterProxy --strict --to copy{form}");
        let refused = it.run(&line);
        assert_eq!(refused.code, 3, "{}", refused.shown());
        says(&refused.stdout, &["src/CounterV2.sol"]);
        assert!(!refused.stdout.contains("wrote "), "{}", refused.stdout);
        assert!(!to.exists(), "{line}");
    }
    let object = it.run("source CounterProxy --strict --to copy --json");
    assert!(object.json()["data"]["written_to"].is_null());
    it.text("source CounterProxy --to copy");
    assert!(to.join("src/CounterV2.sol").is_file());
}

/// The project is found from any directory in it, and from outside nothing is
/// known of it.
#[test]
fn the_project_is_the_one_around_the_directory() {
    let it = Developer::start();
    let args = ["show", "CounterProxy"];
    let inside = it.run_in(&it.project.join("src"), &args);
    assert_eq!(inside.code, 0, "{}", inside.shown());
    says(&inside.stdout, &["local abi"]);
    let outside = it.run_in(&it.user.home, &args);
    assert_eq!(outside.code, 2, "{}", outside.shown());
}

#[test]
fn json_has_the_source_apart_as_untrusted_text() {
    let it = Developer::start();
    it.upgrade();
    let answer = it.run("source CounterProxy --fn setStep --json").json();
    let found = &answer["data"]["untrusted"]["found"][0];
    assert_eq!(found["path"], "src/CounterV2.sol", "{answer}");
    let text = found["text"].as_str().unwrap();
    assert!(text.contains("step = step_;"), "{text}");
}
