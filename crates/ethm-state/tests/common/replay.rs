//! A dev node that answers what a real Anvil fork answered.
//!
//! `fixtures/dev-node/record.py` made the recording. A test chooses the phase,
//! and what the node calls itself.

#![allow(dead_code, reason = "each crate uses a part of this")]

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    process,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

use serde_json::{Value, json};

#[path = "../../src/served.rs"]
mod served;

const RECORDED: &str = include_str!("../../../../fixtures/dev-node/anvil-weth.json");

/// WETH, whose balance is its supply and whose slot 2 holds its decimals.
pub(crate) const WETH: &str = "0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2";

/// The fork as it was recorded first.
pub(crate) const START: usize = 1;
/// After somebody put 5 ETH in, in a new block.
pub(crate) const DEPOSITED: usize = 2;
/// After slot 2 was set from 18 to 8, in no block.
pub(crate) const SET: usize = 3;

/// What an RPC filter in front of a node says to a method it does not know.
pub(crate) const REFUSED: i64 = -32601;

type Then = Box<dyn FnOnce() + Send>;

struct Now {
    phase: usize,
    /// What it calls itself. `None` is a node that does not say.
    client: Option<String>,
    refuses_lists: bool,
    /// What it answers in place of what was recorded, by how the question
    /// starts.
    instead: Vec<(String, String)>,
    /// What happens once a method was answered and before the answer is sent.
    then: Option<(&'static str, Then)>,
}

/// A directory nothing else uses, which goes away with this value. A session
/// makes the one it is kept in private, so that must not be the directory for
/// all temporary files.
pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ethm-dev-node-{}-{next}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct DevNode {
    /// Where its readers keep what they read. It lives as long as the node.
    pub(crate) cache: Scratch,
    served: served::Served,
    now: Arc<Mutex<Now>>,
}

/// What was answered to each question in each phase.
fn recorded() -> Vec<BTreeMap<String, Value>> {
    let recorded: Value = serde_json::from_str(RECORDED).unwrap();
    let phases = recorded["phases"].as_array().unwrap();
    let answers = |phase: &Value| serde_json::from_value(phase["answers"].clone()).unwrap();
    phases.iter().map(answers).collect()
}

impl DevNode {
    /// The fork at its start, under its own name.
    pub(crate) fn start() -> Self {
        let now = Arc::new(Mutex::new(Now {
            phase: START,
            client: Some("anvil/v1.11.0".into()),
            refuses_lists: false,
            instead: Vec::new(),
            then: None,
        }));
        let after = now.clone();
        let (state, phases) = (now.clone(), recorded());
        let answer = move |call: &Value| {
            let now = state.lock().unwrap();
            let method = call["method"].as_str().unwrap();
            let refused =
                json!({ "error": { "code": REFUSED, "message": "Method is not allowed" } });
            let found = match (method, &now.client) {
                ("web3_clientVersion", Some(client)) => json!({ "result": client }),
                ("web3_clientVersion", None) => refused,
                ("eth_getBlockAccessList", _) if now.refuses_lists => refused,
                _ => {
                    let asked = format!("{method} {}", call["params"]);
                    let instead = now.instead.iter().rev();
                    let mut instead = instead.filter(|(start, _)| asked.starts_with(start));
                    if let Some((_, result)) = instead.next() {
                        return json!({ "jsonrpc": "2.0", "id": call["id"], "result": result });
                    }
                    // Its proofs are recorded in a phase of their own.
                    let kept = phases[now.phase].get(&asked).or(phases[0].get(&asked));
                    match kept {
                        Some(kept) => kept.clone(),
                        // Most of its proofs fail, and not all were asked for.
                        None if method == "eth_getProof" => {
                            json!({ "error": { "code": -32603, "message": "no proof" } })
                        }
                        None => panic!("not recorded: {asked}"),
                    }
                }
            };
            let mut found = found;
            found["jsonrpc"] = "2.0".into();
            found["id"] = call["id"].clone();
            found
        };
        let served = served::Served::by(move |_, body| {
            let said = match serde_json::from_slice(body).unwrap() {
                Value::Array(calls) => calls.iter().map(&answer).collect(),
                call => answer(&call),
            };
            // Others can ask it in the meantime, so nothing is locked.
            let is_now = |then: &mut (&str, _)| String::from_utf8_lossy(body).contains(then.0);
            let then = after.lock().unwrap().then.take_if(is_now);
            if let Some((_, then)) = then {
                then();
            }
            (200, said.to_string())
        });
        let cache = Scratch::new();
        Self { cache, served, now }
    }

    pub(crate) fn url(&self) -> &str {
        &self.served.url
    }

    pub(crate) fn go(&self, phase: usize) {
        self.now.lock().unwrap().phase = phase;
    }

    pub(crate) fn call_itself(&self, client: Option<&str>) {
        self.now.lock().unwrap().client = client.map(str::to_owned);
    }

    /// Gives WETH other code.
    pub(crate) fn runs(&self, code: &str) {
        self.instead(
            format!("eth_getCode [\"{}\"", WETH.to_lowercase()),
            code.into(),
        );
    }

    /// Sets a slot of WETH.
    pub(crate) fn stores(&self, slot: u64, value: u64) {
        let start = format!(
            "eth_getStorageAt [\"{}\",\"{slot:#066x}\"",
            WETH.to_lowercase()
        );
        self.instead(start, format!("{value:#066x}"));
    }

    fn instead(&self, start: String, result: String) {
        self.now.lock().unwrap().instead.push((start, result));
    }

    /// Does this once, after `method` was answered and before anyone has the
    /// answer.
    pub(crate) fn then(&self, method: &'static str, then: impl FnOnce() + Send + 'static) {
        self.now.lock().unwrap().then = Some((method, Box::new(then)));
    }

    pub(crate) fn refuse_lists(&self) {
        self.now.lock().unwrap().refuses_lists = true;
    }

    /// How often a method was asked for.
    pub(crate) fn asked(&self, method: &str) -> usize {
        let calls =
            self.served.bodies().into_iter().flat_map(|body| {
                match serde_json::from_slice(&body).unwrap() {
                    Value::Array(calls) => calls,
                    call => vec![call],
                }
            });
        calls.filter(|call| call["method"] == method).count()
    }
}
