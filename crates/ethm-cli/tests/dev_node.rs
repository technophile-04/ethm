//! `ethm` on a local fork, whose node has no Change Lists.

mod common;
#[path = "../../ethm-state/tests/common/replay.rs"]
mod replay;

use common::User;
use replay::{DevNode, WETH};

fn user(node: &DevNode) -> User {
    let mut user = User::on(("mainnet", ""));
    user.rpc = node.url().into();
    user
}

/// What is read from Change Lists cannot be answered. The reader is told why,
/// and what does work, and not to try another block.
#[test]
fn what_takes_change_lists_says_that_the_node_has_none() {
    for refuses in [false, true] {
        let node = DevNode::start();
        if refuses {
            node.refuse_lists();
        }
        let user = user(&node);
        for asked in [
            &["tail"][..],
            &["tail", WETH],
            &["diff", WETH, "--last", "1"],
            &["show", "latest"],
        ] {
            let ran = user.run(&[asked, &["--beacon", "none"]].concat());
            let said = ran.shown();
            assert_eq!(ran.code, 5, "{asked:?}: {said}");
            assert!(
                said.contains("does not serve Change Lists (EIP-7928)"),
                "{said}"
            );
            let works = "`ethm show <contract>`, `ethm why` and `ethm source` read live state";
            assert!(said.contains(works), "{said}");
            assert!(!said.contains("newer block"), "{said}");
        }
        let ran = user.run(&["tail", "--beacon", "none", "--json"]);
        assert_eq!(
            ran.json()["error"]["code"],
            "not_available",
            "{}",
            ran.shown()
        );
    }
}

/// The same node by another name, or read by one who named a beacon node.
#[test]
fn a_wrong_proof_is_exit_4_for_anyone_but_a_dev_node() {
    let checkpoint = format!("0x{}", "01".repeat(32));
    let away = [
        "--beacon",
        "http://127.0.0.1:9",
        "--checkpoint",
        &checkpoint,
    ];
    for (client, beacon) in [
        ("Geth/v1.17.0", &["--beacon", "none"][..]),
        ("anvil/v1.11.0", &away),
    ] {
        let node = DevNode::start();
        node.call_itself(Some(client));
        let ran = user(&node).run(&[&["source", WETH], beacon].concat());
        assert_eq!(ran.code, 4, "{client}: {}", ran.shown());
        let wanted = "the proof does not show the claimed account under the root";
        assert!(ran.stderr.contains(wanted), "{client}: {}", ran.shown());
        assert_eq!(ran.stdout, "", "{client}");
    }
}
