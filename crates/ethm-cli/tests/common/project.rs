//! A Foundry project and the node on this machine that it was deployed to.
//!
//! The node answers over HTTP on loopback, as Anvil does, with what Anvil said
//! once before an upgrade and once after it. `cargo xtask record-rpc`
//! recorded it from the project in `fixtures/artifacts/upgrade`.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
};

use ethm_providers::{ChainRpc, MULTICALL3, ReplayRpc, RpcCall, RpcError};
use serde_json::{Value, json};

use super::{Ran, User, copy, root};

const PROJECT: &str = "fixtures/artifacts/upgrade";

/// A node on this machine.
pub(crate) struct Node {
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
    pub(crate) fn asked(&self) -> Vec<String> {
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
            // The recordings have none, and it is no part of what is tested.
            "eth_getProof" => Err(RpcError::Refused {
                code: -32601,
                message: "method not found".into(),
                data: None,
                status: None,
            }),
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
pub(crate) struct Developer {
    pub(crate) user: User,
    pub(crate) project: PathBuf,
    pub(crate) node: Node,
}

impl Developer {
    /// Just after the first script ran.
    pub(crate) fn start() -> Self {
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
    pub(crate) fn upgrade(&self) {
        let script = "broadcast/Upgrade.s.sol";
        copy(
            &root().join(PROJECT).join(script),
            &self.project.join(script),
        );
        self.node.becomes("local-upgraded");
    }

    pub(crate) fn run_in(&self, directory: &Path, args: &[&str]) -> Ran {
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

    pub(crate) fn run(&self, line: &str) -> Ran {
        let words = line.split_whitespace();
        let args: Vec<&str> = words.map(|word| word.trim_matches('\'')).collect();
        self.run_in(&self.project, &args)
    }

    pub(crate) fn text(&self, line: &str) -> String {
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
