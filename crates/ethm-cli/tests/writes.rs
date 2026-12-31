//! What `tail` and `diff` say of storage writes beside what a node tells, with
//! a node that is served here: it has the blocks of a recorded chain.

mod common;
#[path = "../../ethm-providers/src/served.rs"]
mod served;

use std::fs;

use alloy_primitives::{Address, B256, U256, hex};
use common::{HOODI, PROXY, User, copy, root};
use ethm_state::{BackendError, BlockId, Chain, FixtureBackend, StateBackend};
use serde_json::{Value, json};
use served::Served;

/// The fields of a header, in the order of its RLP.
const FIELDS: [&str; 23] = [
    "parentHash",
    "sha3Uncles",
    "miner",
    "stateRoot",
    "transactionsRoot",
    "receiptsRoot",
    "logsBloom",
    "difficulty",
    "number",
    "gasLimit",
    "gasUsed",
    "timestamp",
    "extraData",
    "mixHash",
    "nonce",
    "baseFeePerGas",
    "withdrawalsRoot",
    "blobGasUsed",
    "excessBlobGas",
    "parentBeaconBlockRoot",
    "requestsHash",
    "blockAccessListHash",
    "slotNumber",
];
/// Those that are numbers.
const NUMBERS: [&str; 9] = [
    "difficulty",
    "number",
    "gasLimit",
    "gasUsed",
    "timestamp",
    "baseFeePerGas",
    "blobGasUsed",
    "excessBlobGas",
    "slotNumber",
];

/// The strings of an RLP list that has nothing else.
fn strings(rlp: &[u8]) -> Vec<&[u8]> {
    // Where a payload starts, and how long it is.
    let head = |at: usize| {
        let first = usize::from(rlp[at]);
        let long = |bytes: usize| {
            let size = &rlp[at + 1..][..bytes];
            let size = size.iter().fold(0, |all, it| all << 8 | usize::from(*it));
            (at + 1 + bytes, size)
        };
        match first {
            0..0x80 => (at, 1),
            0x80..0xb8 => (at + 1, first - 0x80),
            0xb8..0xc0 => long(first - 0xb7),
            0xc0..0xf8 => (at + 1, first - 0xc0),
            _ => long(first - 0xf7),
        }
    };
    let mut at = head(0).0;
    let mut all = Vec::new();
    while at < rlp.len() {
        let (start, size) = head(at);
        at = start + size;
        all.push(&rlp[start..at]);
    }
    all
}

/// The recorded chain as a node answers for it.
struct Recorded(FixtureBackend);

impl Recorded {
    fn hash(&self, block: &Value) -> Option<B256> {
        let id = match block {
            Value::Object(by) => return self.hash(&by["blockHash"]),
            Value::String(name) if name == "latest" => return self.0.heads().ok().map(|it| it.0),
            Value::String(name) if name == "finalized" => {
                return self.0.heads().ok().map(|it| it.1);
            }
            Value::String(name) if name.len() == 66 => return name.parse().ok(),
            number => BlockId::Number(serde_json::from_value::<U256>(number.clone()).ok()?.to()),
        };
        let rlp = self.0.header(id).ok()?;
        Some(alloy_primitives::keccak256(rlp))
    }

    fn header(&self, hash: B256) -> Option<Value> {
        let rlp = self.0.header(BlockId::Hash(hash)).ok()?;
        let fields = FIELDS.iter().zip(strings(&rlp)).map(|(name, bytes)| {
            let value = match NUMBERS.contains(name) {
                true => json!(U256::from_be_slice(bytes)),
                false => json!(hex::encode_prefixed(bytes)),
            };
            ((*name).to_owned(), value)
        });
        let mut header: serde_json::Map<String, Value> = fields.collect();
        header.insert("hash".into(), json!(hash));
        Some(Value::Object(header))
    }

    fn proof(&self, account: &Value, slots: &Value, at: &Value) -> Option<Value> {
        let account: Address = serde_json::from_value(account.clone()).ok()?;
        let slots: Vec<U256> = serde_json::from_value(slots.clone()).ok()?;
        let proof = self.0.proof(account, &slots, self.hash(at)?).ok()?;
        serde_json::from_slice(&proof).ok()
    }

    /// None is for what the recording does not have.
    fn answer(&self, method: &str, params: &Value) -> Option<Value> {
        let part = |bytes: Vec<u8>| serde_json::from_slice::<Value>(&bytes).ok();
        let whole = |hash| self.0.block(hash);
        Some(match method {
            "eth_chainId" => json!("0x88bb0"),
            "eth_getBlockByNumber" | "eth_getBlockByHash" => {
                let hash = self.hash(&params[0])?;
                let mut block = self.header(hash)?;
                let transactions = whole(hash).ok().and_then(|it| part(it.transactions));
                block["transactions"] = transactions.unwrap_or_else(|| json!([]));
                block
            }
            "eth_getBlockReceipts" => part(whole(self.hash(&params[0])?).ok()?.receipts)?,
            "eth_getBlockAccessList" => part(self.0.change_list(self.hash(&params[0])?).ok()?)?,
            "eth_getLogs" => self.logs(&params[0])?,
            "eth_getProof" => self.proof(&params[0], &params[1], &params[2])?,
            "eth_getCode" => {
                let proof = self.proof(&params[0], &json!([]), &params[1])?;
                let hash = serde_json::from_value(proof["codeHash"].clone()).unwrap();
                let code: Result<_, BackendError> = self.0.code(hash, Address::ZERO, B256::ZERO);
                json!(code.unwrap_or_default())
            }
            "eth_getStorageAt" => json!(B256::ZERO),
            "eth_getBalance" | "eth_getTransactionCount" => json!("0x0"),
            _ => return None,
        })
    }

    fn logs(&self, filter: &Value) -> Option<Value> {
        let end = |name: &str| -> u64 {
            let end: U256 = serde_json::from_value(filter[name].clone()).unwrap();
            end.to()
        };
        let mut found = Vec::new();
        for block in end("fromBlock")..=end("toBlock") {
            let receipts = self.answer("eth_getBlockReceipts", &json!([U256::from(block)]))?;
            for receipt in receipts.as_array()? {
                let mut logs = receipt["logs"].as_array()?.clone();
                let addresses = filter["address"].as_array();
                let topics = filter["topics"].as_array().into_iter().flatten();
                let topics: Vec<_> = topics.map(Value::as_array).enumerate().collect();
                logs.retain(|it| addresses.is_none_or(|all| all.contains(&it["address"])));
                logs.retain(|it| {
                    let has = |at: usize, any: &Vec<Value>| any.contains(&it["topics"][at]);
                    let mut each = topics.iter();
                    each.all(|(at, any)| any.is_none_or(|any| any.is_empty() || has(*at, any)))
                });
                found.extend(logs);
            }
        }
        Some(json!(found))
    }
}

struct Node {
    user: User,
    beacon: Served,
    abi: String,
}

/// A user of the node. The beacon node beside it is one that nobody should ask.
fn node() -> Node {
    let chain = FixtureBackend::open(root().join(HOODI.1), Chain::Hoodi).unwrap();
    let chain = Recorded(chain);
    let rpc = Served::by(move |_, body| {
        let asked: Value = serde_json::from_slice(body).unwrap();
        let one = |call: &Value| {
            let said = chain.answer(call["method"].as_str().unwrap(), &call["params"]);
            match said {
                Some(result) => json!({ "jsonrpc": "2.0", "id": call["id"], "result": result }),
                None => {
                    let error = json!({ "code": 3, "message": "execution reverted" });
                    json!({ "jsonrpc": "2.0", "id": call["id"], "error": error })
                }
            }
        };
        let said = match asked.as_array() {
            Some(all) => all.iter().map(one).collect(),
            None => one(&asked),
        };
        (200, said.to_string())
    });
    let mut user = User::on(HOODI);
    user.rpc = rpc.url;
    // What the contracts are called is at hand, so no repository is asked.
    let sources = user.home.join("cache/hoodi/sources");
    copy(&root().join(HOODI.1).join("sources"), &sources);
    let abi = json!([{ "type": "event", "name": "Upgraded", "anonymous": false, "inputs": [
        { "name": "implementation", "type": "address", "indexed": true }
    ] }, { "type": "function", "name": "upgradeTo", "stateMutability": "nonpayable",
        "inputs": [{ "name": "implementation", "type": "address" }], "outputs": [] }]);
    let file = user.home.join("abi.json");
    fs::write(&file, abi.to_string()).unwrap();
    Node {
        user,
        beacon: Served::by(|_, _| (500, String::new())),
        abi: file.display().to_string(),
    }
}

impl Node {
    fn run(&self, line: &[&str]) -> common::Ran {
        let more = [
            "--last",
            "3",
            "--abi",
            &self.abi,
            "--beacon",
            &self.beacon.url,
        ];
        let ran = self.user.run(&[line, &more].concat());
        assert_eq!(ran.code, 0, "{}", ran.shown());
        assert_eq!(self.beacon.paths(), [""; 0], "the beacon chain was asked");
        ran
    }
}

/// Words of the cards that prove, which say nothing to who asked for no proof.
fn is_plain(text: &str) {
    for word in ["UNVERIFIED", "named 0", "located", "dark", "checked"] {
        assert!(!text.contains(word), "{word}: {text}");
    }
}

#[test]
fn a_tail_counts_the_writes_of_each_block_and_waits_for_no_beacon_chain() {
    let node = node();
    let text = node.run(&["tail", PROXY]).stdout;
    assert!(text.contains("\nwrites   1 in block 4,317,229\n"), "{text}");
    is_plain(&text);
    let writes = &node.run(&["tail", PROXY, "--json"]).json()["data"]["writes"];
    let blocks = json!([{ "number": "4317229", "writes": 1 }]);
    assert_eq!(*writes, json!({ "blocks": blocks, "is_proven": false }));
}

#[test]
fn a_diff_has_the_writes_that_have_a_name() {
    let node = node();
    let text = node.run(&["diff", PROXY]).stdout;
    assert!(
        text.contains("\nwrites   1, 1 place changed\n  erc1967.implementation  0x98cb"),
        "{text}"
    );
    is_plain(&text);
    let answer = node.run(&["diff", PROXY, "--json"]).json();
    let writes = &answer["data"]["writes"];
    assert_eq!(
        (&writes["writes"], &writes["places"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(writes["is_proven"], false);
    assert_eq!(writes["named"].as_array().unwrap().len(), 1);
}
