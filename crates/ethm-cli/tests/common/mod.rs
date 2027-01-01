//! The real binary with a home of its own, on a recorded chain.

#![allow(dead_code, reason = "each test file uses a part of this")]

pub(crate) mod project;

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
};

use serde_json::{Value, json};

/// A proxy that is created in block 4,317,225 and upgraded in transaction 41
/// of block 4,317,229. The recording ends at 4,317,230.
pub(crate) const HOODI: (&str, &str) = ("hoodi", "fixtures/chains/hoodi-upgrade");
/// A beacon proxy and a Safe, at block 12,444,754.
pub(crate) const SEPOLIA: (&str, &str) = ("sepolia", "fixtures/chains/sepolia-proxies");
/// A token and Multicall3, over blocks 4,320,590 to 4,320,596.
pub(crate) const VIEWS: (&str, &str) = ("hoodi", "fixtures/chains/hoodi-views");
/// WETH, USDT, DAI and stETH at block 26,745,932, with no sources.
pub(crate) const LEGACY: (&str, &str) = ("mainnet", "fixtures/chains/mainnet-legacy");
/// `ens.eth`, at block 26,745,351. The header has no commitment yet.
pub(crate) const MAINNET: (&str, &str) = ("mainnet", "fixtures/chains/mainnet-ens");
/// `resolver.eth`, over blocks 12,456,322 to 12,456,324. The headers commit to
/// their Change Lists, and nothing in them wrote to the contract it stands for.
pub(crate) const SEPOLIA_ENS: (&str, &str) = ("sepolia", "fixtures/chains/sepolia-ens");
/// USDT, WETH and stETH with their sources, which give no layout, and an
/// Optimism proxy, at block 26,748,013.
pub(crate) const GETTERS: (&str, &str) = ("mainnet", "fixtures/chains/mainnet-getters");
/// The first block of Hoodi whose header commits to its Change List,
/// 4,219,717, with the one before it and the one after it.
pub(crate) const FORK: (&str, &str) = ("hoodi", "fixtures/chains/hoodi-fork");

pub(crate) const PROXY: &str = "0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d";

pub(crate) struct Ran {
    pub(crate) code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl Ran {
    /// Both streams, in the order a terminal shows them.
    pub(crate) fn shown(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }

    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("{error}: {}{}", self.stdout, self.stderr))
    }
}

pub(crate) fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub(crate) fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// A user of the binary with an empty home. The daemon stops and the home
/// goes when it is dropped.
pub(crate) struct User {
    pub(crate) home: PathBuf,
    program: PathBuf,
    pub(crate) chain: String,
    pub(crate) rpc: String,
}

impl User {
    pub(crate) fn on((chain, recording): (&str, &str)) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        // Short, because a socket path has at most 103 bytes.
        let home = std::env::temp_dir().join(format!(
            "ethm-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&home).unwrap();
        Self {
            home,
            program: env!("CARGO_BIN_EXE_ethm").into(),
            chain: chain.into(),
            rpc: format!("fixture:{recording}"),
        }
    }

    /// The same, on a copy of the recording that a test may change.
    pub(crate) fn on_copy(chain: (&str, &str)) -> (Self, PathBuf) {
        let mut user = Self::on(chain);
        let chain_copy = user.home.join("chain");
        copy(&root().join(chain.1), &chain_copy);
        user.rpc = format!("fixture:{}", chain_copy.display());
        (user, chain_copy)
    }

    /// Runs another file as `ethm` from now on.
    pub(crate) fn use_program(&mut self, program: &Path) {
        self.program = program.into();
    }

    /// A command from the workspace root, so the paths it prints are the
    /// ones a reader can use. Nothing of the caller's own setup reaches it.
    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .current_dir(root())
            .env_clear()
            .env("ETHM_HOME", &self.home)
            .env("ETHM_NETWORK", &self.chain)
            .env(format!("ETHM_RPC_{}", self.chain.to_uppercase()), &self.rpc)
            .stdin(Stdio::null());
        command
    }

    pub(crate) fn run(&self, args: &[&str]) -> Ran {
        let output = self.command(args).output().unwrap();
        Ran {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }

    /// Runs what a reader would type after `$ `, split at spaces. A word can
    /// be in single quotes, which a shell needs around brackets.
    pub(crate) fn line(&self, line: &str) -> Ran {
        let words = line.split_whitespace().skip(1);
        let args: Vec<&str> = words.map(|word| word.trim_matches('\'')).collect();
        self.run(&args)
    }

    /// The text of an answer that has to succeed.
    pub(crate) fn text(&self, args: &[&str]) -> String {
        let ran = self.run(args);
        assert_eq!(ran.code, 0, "{args:?}: {}", ran.shown());
        ran.stdout
    }
}

impl Drop for User {
    fn drop(&mut self) {
        let _ = self.command(&["daemon", "stop"]).output();
        let _ = fs::remove_dir_all(&self.home);
    }
}

/// The budget: capped text is at most 1,000 characters, and 95 in 100
/// answers are at most 400 tokens by a real tokenizer. Returns the tokens of
/// each answer, lowest first, and every rule the answers break.
pub(crate) fn budget(answers: &[(&str, String)]) -> (Vec<usize>, Vec<String>) {
    let tokenizer = tiktoken_rs::o200k_base().unwrap();
    let mut broken = Vec::new();
    let mut tokens: Vec<usize> = Vec::new();
    for (name, text) in answers {
        let characters = text.chars().count();
        if characters > 1_000 {
            broken.push(format!("characters: {name} has {characters}"));
        }
        tokens.push(tokenizer.encode_ordinary(text).len());
    }
    tokens.sort_unstable();
    let p95 = tokens[(tokens.len() * 95).div_ceil(100) - 1];
    if p95 > 400 {
        broken.push(format!("tokens: p95 is {p95}"));
    }
    (tokens, broken)
}

/// A client of `ethm mcp`, over the pipes a host uses.
pub(crate) struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    asked: u64,
}

impl Mcp {
    /// Sends one line as it is.
    pub(crate) fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
    }

    /// The next message. Whatever the server prints has to be one.
    pub(crate) fn next(&mut self) -> Value {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        assert!(
            line.trim_end()
                .bytes()
                .all(|byte| (b' '..=b'~').contains(&byte)),
            "{line:?}"
        );
        serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}: {line:?}"))
    }

    /// The whole answer to one request.
    pub(crate) fn ask(&mut self, method: &str, params: &Value) -> Value {
        self.asked += 1;
        let id = self.asked;
        self.send(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string(),
        );
        let reply = self.next();
        assert_eq!(
            (&reply["jsonrpc"], &reply["id"]),
            (&json!("2.0"), &json!(id))
        );
        reply
    }

    /// The result of a tool.
    pub(crate) fn call(&mut self, tool: &str, arguments: &Value) -> Value {
        let params = json!({ "name": tool, "arguments": arguments });
        let reply = self.ask("tools/call", &params);
        assert!(reply["result"].is_object(), "{reply}");
        reply["result"].clone()
    }

    /// Closes stdin, as a host does, and waits for the end.
    pub(crate) fn end(mut self) -> i32 {
        drop(self.stdin.take());
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "");
        self.child.wait().unwrap().code().unwrap()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The text of a tool's result: its one piece of content.
pub(crate) fn said(result: &Value) -> &str {
    let parts = result["content"].as_array().unwrap();
    match parts.as_slice() {
        [_] => {}
        // A call that asked for a new session is told its name.
        [_, name] => assert!(
            name["text"].as_str().unwrap().starts_with("session new-"),
            "{result}"
        ),
        _ => panic!("{result}"),
    }
    assert_eq!(result["content"][0]["type"], "text");
    result["content"][0]["text"].as_str().unwrap()
}

impl User {
    pub(crate) fn mcp(&self, flags: &[&str]) -> Mcp {
        let mut child = self
            .command(&[&["mcp"], flags].concat())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Mcp {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            asked: 0,
        }
    }
}

pub(crate) fn tokens(text: &str) -> usize {
    tiktoken_rs::o200k_base()
        .unwrap()
        .encode_ordinary(text)
        .len()
}
