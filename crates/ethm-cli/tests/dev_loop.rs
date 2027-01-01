//! Somebody builds a contract: a Foundry project, a node on this machine and
//! an upgrade between two commands.
//!
//! The node answers over HTTP on loopback, as Anvil does, with what Anvil said
//! once before the upgrade and once after it. `cargo xtask record-rpc`
//! recorded it from the project in `fixtures/artifacts/upgrade`.

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
};

use common::{Ran, User, copy, root};
use ethm_providers::{ChainRpc, MULTICALL3, ReplayRpc, RpcCall, RpcError};
use serde_json::{Value, json};

const PROJECT: &str = "fixtures/artifacts/upgrade";
const OWNER: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";
const NOBODY: &str = "0x00000000000000000000000000000000deadbeef";

/// A node on this machine.
struct Node {
    url: String,
    now: Arc<Mutex<ReplayRpc>>,
    asked: Arc<Mutex<Vec<String>>>,
}

fn recording(name: &str) -> ReplayRpc {
    ReplayRpc::open(&root().join(format!("fixtures/rpc/{name}.json.gz"))).unwrap()
}

impl Node {
    fn start(name: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let now = Arc::new(Mutex::new(recording(name)));
        let asked = Arc::new(Mutex::default());
        let node = Self {
            url,
            now: now.clone(),
            asked: asked.clone(),
        };
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let _ = answer(stream, &now, &asked);
            }
        });
        node
    }

    /// What another transaction did to the chain.
    fn becomes(&self, name: &str) {
        *self.now.lock().unwrap() = recording(name);
    }

    /// The methods that were asked since the last look.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

fn answer(
    stream: TcpStream,
    now: &Mutex<ReplayRpc>,
    asked: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let (mut line, mut length) = (String::new(), 0);
    while stream.read_line(&mut line)? > 2 {
        let (name, value) = line.split_once(':').unwrap_or_default();
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse().unwrap();
        }
        line.clear();
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    let body: Value = serde_json::from_slice(&body)?;
    let one = |call: &Value| {
        let method = call["method"].as_str().unwrap();
        asked.lock().unwrap().push(method.into());
        let call_of = RpcCall {
            // The name lives as long as the calls of a client do.
            method: method.to_owned().leak(),
            params: call["params"].clone(),
        };
        let now = now.lock().unwrap();
        let said = match method {
            "eth_chainId" => Ok(json!(format!("{:#x}", now.recording().chain_id))),
            // Nothing is there on this chain. Which calls are folded before a
            // command knows it is a race of its threads.
            "eth_call" if call["params"][0]["to"] == json!(MULTICALL3) => Ok(json!("0x")),
            _ => now.send(&[call_of]).remove(0).map(|it| json!(it)),
        };
        let (key, said) = match said {
            Ok(said) => ("result", said),
            Err(RpcError::Refused {
                code,
                message,
                data,
                ..
            }) => (
                "error",
                json!({ "code": code, "message": message, "data": data }),
            ),
            Err(error) => panic!("{method} {}: {error}", call["params"]),
        };
        json!({ "jsonrpc": "2.0", "id": call["id"], key: said })
    };
    let said = match &body {
        Value::Array(calls) => calls.iter().map(one).collect(),
        call => one(call),
    };
    let said = said.to_string();
    let stream = stream.get_mut();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{said}",
        said.len()
    )?;
    stream.flush()
}

/// Somebody in the directory of their project, who names no chain: the node in
/// `ETH_RPC_URL` is theirs.
struct Developer {
    user: User,
    project: PathBuf,
    node: Node,
}

impl Developer {
    /// Just after the first script ran.
    fn start() -> Self {
        let user = User::on(("local", "unused"));
        let project = user.home.join("project");
        copy(&root().join(PROJECT), &project);
        fs::remove_dir_all(project.join("broadcast/Upgrade.s.sol")).unwrap();
        Self {
            node: Node::start("local-deployed"),
            user,
            project,
        }
    }

    /// Runs the second script.
    fn upgrade(&self) {
        let script = "broadcast/Upgrade.s.sol";
        copy(
            &root().join(PROJECT).join(script),
            &self.project.join(script),
        );
        self.node.becomes("local-upgraded");
    }

    fn run_in(&self, directory: &Path, args: &[&str]) -> Ran {
        let output = self
            .user
            .command(args)
            .current_dir(directory)
            .env_remove("ETHM_NETWORK")
            .env_remove("ETHM_RPC_LOCAL")
            .env("ETH_RPC_URL", &self.node.url)
            .output()
            .unwrap();
        Ran {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    fn run(&self, line: &str) -> Ran {
        let args: Vec<&str> = line.split_whitespace().collect();
        self.run_in(&self.project, &args)
    }

    fn text(&self, line: &str) -> String {
        let ran = self.run(line);
        assert_eq!(ran.code, 0, "{line}: {}", ran.shown());
        assert!(
            ran.stdout.chars().count() <= 1_000,
            "{line}: {}",
            ran.stdout
        );
        ran.stdout
    }
}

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
    for line in ["show CounterProxy", "call CounterProxy count"] {
        it.node.asked();
        it.text(line);
        let first = it.node.asked();
        it.text(line);
        let again = it.node.asked();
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
