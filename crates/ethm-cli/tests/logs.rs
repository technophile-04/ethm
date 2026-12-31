//! `logs --verify` against a node that is served here: a real block of mainnet
//! as it was recorded, and the same block with something wrong in it.

mod common;
#[path = "../../ethm-providers/src/served.rs"]
mod served;

use std::{fs, thread, time::Duration};

use common::{Ran, User, root};
use serde_json::{Value, json};
use served::Served;

/// The block: its header, its transactions and its receipts.
const BLOCK: &str = "fixtures/blocks/mainnet-26743249-reth.json";
const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
const TRANSFER: &str = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

fn block() -> Value {
    serde_json::from_str(&fs::read_to_string(root().join(BLOCK)).unwrap()).unwrap()
}

/// The logs of the token in the block.
fn transfers(block: &Value) -> Vec<Value> {
    let logs = block["receipts"].as_array().unwrap().iter();
    let logs = logs.flat_map(|it| it["logs"].as_array().unwrap());
    let is_it = |it: &&Value| it["address"] == USDC && it["topics"][0] == TRANSFER;
    logs.filter(is_it).cloned().collect()
}

/// A user of a node that has this one block. Its headers are vouched for by
/// nobody.
struct Node {
    user: User,
    served: Served,
    abi: String,
}

fn node(block: Value) -> Node {
    node_that_takes(Duration::ZERO, block)
}

/// A node that takes so long to find logs.
fn node_that_takes(time: Duration, block: Value) -> Node {
    let mut whole = block["header"].clone();
    whole["transactions"] = block["transactions"].clone();
    let served = Served::by(move |_, body| {
        let asked: Value = serde_json::from_slice(body).unwrap();
        let one = |call: &Value| {
            let of = |all: &str, name: &str| {
                let mut all = block[all].as_array().unwrap().iter();
                json!(all.find(|it| it[name] == call["params"][0]))
            };
            let result = match call["method"].as_str().unwrap() {
                "eth_chainId" => json!("0x1"),
                "eth_getBlockByNumber" | "eth_getBlockByHash" => whole.clone(),
                // It knows its block by the hash that it says it has.
                "eth_getBlockReceipts" => match call["params"][0].as_str() {
                    Some(hash) if hash.len() > 60 && hash != block["header"]["hash"] => Value::Null,
                    _ => block["receipts"].clone(),
                },
                "eth_getTransactionByHash" => of("transactions", "hash"),
                "eth_getTransactionReceipt" => of("receipts", "transactionHash"),
                "eth_getLogs" => {
                    thread::sleep(time);
                    json!(transfers(&block))
                }
                "eth_getCode" => json!("0x60"),
                "eth_getStorageAt" => json!(format!("0x{:064x}", 0)),
                "eth_getBalance" | "eth_getTransactionCount" => json!("0x0"),
                _ => {
                    let error = json!({ "code": 3, "message": "execution reverted" });
                    return json!({ "jsonrpc": "2.0", "id": call["id"], "error": error });
                }
            };
            json!({ "jsonrpc": "2.0", "id": call["id"], "result": result })
        };
        let said = match asked.as_array() {
            Some(all) => all.iter().map(one).collect(),
            None => one(&asked),
        };
        (200, said.to_string())
    });
    let mut user = User::on(("mainnet", ""));
    user.rpc = served.url.clone();
    let input = |name: &str, ty: &str, indexed: bool| json!({ "name": name, "type": ty, "indexed": indexed });
    let abi = json!([{ "type": "event", "name": "Transfer", "anonymous": false, "inputs": [
        input("from", "address", true), input("to", "address", true), input("value", "uint256", false)
    ] }]);
    // With an ABI at hand nobody else is asked for one.
    let file = user.home.join("abi.json");
    fs::write(&file, abi.to_string()).unwrap();
    let abi = file.display().to_string();
    Node { user, served, abi }
}

impl Node {
    fn logs(&self, more: &[&str]) -> Ran {
        let line = [
            "logs", "USDC", "Transfer", "--last", "1", "--beacon", "none", "--abi", &self.abi,
        ];
        self.user.run(&[&line, more].concat())
    }

    /// How often the node was asked for logs, which only its word is good for.
    fn asked_for_logs(&self) -> usize {
        let bodies = self.served.bodies().into_iter();
        let is_it = |it: &Vec<u8>| String::from_utf8_lossy(it).contains("eth_getLogs");
        bodies.filter(is_it).count()
    }
}

/// The receipts lead to the header, and nobody vouches for the header. So the
/// answer is what the node says still, and it says why.
#[test]
fn receipts_that_match_their_header_are_an_answer() {
    let block = block();
    let count = transfers(&block).len();
    let node = node(block);
    let told = node.logs(&["--json"]);
    assert_eq!(told.code, 0, "{}", told.shown());
    assert_eq!(told.json()["data"]["count"], count);
    let asked = node.asked_for_logs();
    assert!(asked > 0);

    let checked = node.logs(&["--verify", "--json"]);
    assert_eq!(checked.code, 0, "{}", checked.shown());
    let checked = checked.json();
    assert_eq!(checked["data"]["count"], count);
    assert_eq!(checked["trust"]["values"], "rpc");
    let notes = checked["trust"]["notes"].to_string();
    assert!(notes.contains("nobody signed"), "{notes}");
    // Which logs there are is not left to the node.
    assert_eq!(node.asked_for_logs(), asked);
    assert_eq!(node.logs(&["--strict"]).code, 3);
}

/// The card of a contract does not wait for a node that is slow to find logs,
/// and says how to have them.
#[test]
fn events_that_come_late_are_a_command_away() {
    let show = |time| {
        let node = node_that_takes(time, block());
        let line = ["show", "USDC", "--beacon", "none", "--abi", &node.abi];
        node.user.text(&line)
    };
    let late = show(Duration::from_secs(5));
    assert!(late.contains("not there in time"), "{late}");
    assert!(late.contains("next     ethm logs @c1 --last 50"), "{late}");
    let there = show(Duration::ZERO);
    assert!(there.contains("\nrecent   last 10 blocks: "), "{there}");
    assert!(
        there.contains("ethm logs @c1 Transfer --last 50 --net"),
        "{there}"
    );
}

/// `--block` is a whole question by itself, and the end of a longer one.
#[test]
fn a_block_that_is_named_alone_is_all_that_is_read() {
    let block = block();
    let number = block["header"]["number"].as_str().unwrap();
    let number = u64::from_str_radix(&number[2..], 16).unwrap();
    let node = node(block);
    let blocks = |more: &[&str]| {
        let line = [
            "logs", "USDC", "Transfer", "--json", "--beacon", "none", "--abi", &node.abi,
        ];
        let ran = node.user.run(&[&line, more].concat());
        assert_eq!(ran.code, 0, "{}", ran.shown());
        ran.json()["data"]["blocks"].clone()
    };
    let at = number.to_string();
    let one = blocks(&["--last", "1"]);
    assert_eq!((&one["from"], &one["to"]), (&json!(at), &json!(at)));
    for named in [at.as_str(), "latest"] {
        assert_eq!(blocks(&["--block", named]), one, "{named}");
    }
    let ten = blocks(&["--block", &at, "--last", "10"]);
    assert_eq!(ten["from"], json!((number - 9).to_string()));
}

/// What a list has no room for is a handle away.
#[test]
fn an_event_of_a_list_is_inspected_by_its_handle() {
    let block = block();
    let newest = transfers(&block).pop().unwrap();
    let node = node(block);
    let list = node.logs(&["--top", "1"]);
    assert!(list.stdout.contains("\n@e1 "), "{}", list.shown());
    let inspect = |more: &[&str]| {
        let line = ["inspect", "@e1", "--beacon", "none"];
        node.user.run(&[&line, more].concat())
    };
    let event = inspect(&["--json"]);
    assert_eq!(event.code, 0, "{}", event.shown());
    let event = event.json();
    let place = &event["refs"]["@e1"];
    assert_eq!(place["tx"], newest["transactionHash"]);
    assert_eq!(place["block"], newest["blockHash"]);
    // Its receipts lead to a header that nobody signed.
    let notes = event["trust"]["notes"].to_string();
    assert!(notes.contains("nobody signed"), "{notes}");
    assert_eq!(inspect(&["--strict"]).code, 3);
    let text = inspect(&[]).stdout;
    // All of its data, also what no ABI says.
    assert!(
        text.contains(newest["topics"][1].as_str().unwrap()),
        "{text}"
    );
    assert!(!text.contains("--max-chars"), "{text}");
}

/// The node lists an event that the receipts of its block do not have.
#[test]
fn an_event_that_does_not_match_its_block_is_no_answer() {
    let mut wrong = block();
    first_transfer(&mut wrong)["data"] = json!(format!("0x{:064x}", 1));
    let node = node(wrong);
    let list = node.logs(&[]);
    assert!(list.stdout.contains("\n@e1 "), "{}", list.shown());
    for more in [&[][..], &["--strict"]] {
        let line = ["inspect", "@e1", "--beacon", "none"];
        let ran = node.user.run(&[&line, more].concat());
        assert_eq!((ran.code, &*ran.stdout), (4, ""), "{}", ran.stderr);
    }
}

type Change = fn(&mut Value);

/// A receipt that does not lead to its header is no missing proof. The logs
/// that the node says there are do not go in its place.
#[test]
fn receipts_that_do_not_match_are_no_answer() {
    let changes: [(&str, Change); 5] = [
        // Then the header hashes to a block that nobody has, and that is no
        // block that is missing.
        ("the root in the header", |block| {
            block["header"]["receiptsRoot"] = json!(format!("0x{:064x}", 1));
        }),
        ("an amount", |block| {
            let log = first_transfer(block);
            log["data"] = json!(format!("0x{:064x}", 1));
        }),
        ("an account", |block| {
            let log = first_transfer(block);
            log["topics"][2] = log["topics"][1].clone();
        }),
        ("a log that is not there", |block| {
            let receipts = block["receipts"].as_array_mut().unwrap();
            let mut logs = receipts
                .iter_mut()
                .map(|it| it["logs"].as_array_mut().unwrap());
            logs.find(|it| !it.is_empty()).unwrap().pop();
        }),
        ("a receipt that is not there", |block| {
            block["receipts"].as_array_mut().unwrap().pop();
        }),
    ];
    for (what, change) in changes {
        let mut wrong = block();
        change(&mut wrong);
        let node = node(wrong);
        for policy in ["--verify", "--strict"] {
            let ran = node.logs(&[policy]);
            assert_eq!(
                (ran.code, ran.stdout.as_str()),
                (4, ""),
                "{what}: {}",
                ran.stderr
            );
        }
        let ran = node.logs(&["--verify", "--json"]).json();
        assert_eq!(ran["error"]["code"], "check_failed", "{what}");
        assert!(ran.get("data").is_none(), "{what}: {ran}");
        assert_eq!(node.asked_for_logs(), 0, "{what}");
    }
}

fn first_transfer(block: &mut Value) -> &mut Value {
    let receipts = block["receipts"].as_array_mut().unwrap();
    let mut logs = receipts
        .iter_mut()
        .flat_map(|it| it["logs"].as_array_mut().unwrap());
    logs.find(|it| it["address"] == USDC && it["topics"][0] == TRANSFER)
        .unwrap()
}

#[test]
fn only_so_many_blocks_are_checked() {
    let node = node(block());
    let ran = node.user.run(&[
        "logs", "USDC", "--last", "65", "--verify", "--beacon", "none", "--abi", &node.abi,
    ]);
    assert_eq!(ran.code, 2, "{}", ran.shown());
    assert!(ran.stderr.contains("at most 64 blocks"), "{}", ran.stderr);
}
