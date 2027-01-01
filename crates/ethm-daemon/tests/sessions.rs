//! P11: what a session is told does not depend on the other sessions.
//!
//! Several clients with a session each talk to one daemon at the same time,
//! while the chain grows and is reorganised under them. Each must be told,
//! byte for byte, what it is told when it has a daemon to itself.

use std::{
    fs,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::{
        Arc, Barrier,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, address};
use ethm_daemon::{Build, Client, ConnectError, Home, Read, Reply, Request, serve};
use ethm_providers::BlockRef;
use ethm_query::{
    BlockAt, SourceWant,
    proven::{Answer, Baseline, Question, Target, Thing, Verb, Why},
};
use ethm_state::{Chain, Endpoints, FixtureBackend};
use serde_json::json;

const PROXY: Address = address!("d5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d");
const SECOND: Address = address!("33bea512f3cecd1327fbfdc95e1b96449cbaac66");
const SESSIONS: usize = 5;
/// How many questions each session asks before the head moves.
const STEPS: usize = 5;
const SEEDS: u64 = 12;

struct Numbers(u64);

impl Numbers {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below as u64) as usize
    }
}

/// A directory that goes when the test ends. Its name is short, because a
/// socket path has at most 103 bytes.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ethm-s{}-{number}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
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

/// A chain with two branches after its recorded head.
struct Branches {
    dir: PathBuf,
    backend: FixtureBackend,
    heads: [B256; 4],
    finalized: B256,
}

impl Branches {
    fn new(dir: PathBuf) -> Self {
        let recorded = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/chains");
        copy(&recorded.join("hoodi-upgrade"), &dir);
        let backend = FixtureBackend::open(&dir, Chain::Hoodi).unwrap();
        let (latest, finalized) = backend.heads().unwrap();
        // Slot 0x65 is one that the recording proves at every block a
        // question here can compare with.
        let child = |parent, value: u64, tag| {
            let list = json!([{
                "address": PROXY,
                "storageChanges": [{
                    "slot": "0x65",
                    "slotChanges": [{ "blockAccessIndex": "0x0", "postValue": format!("{value:#x}") }],
                }],
                "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": [],
            }]);
            backend
                .add_child(parent, &serde_json::to_vec(&list).unwrap(), tag)
                .unwrap()
        };
        let one = child(latest, 1, "one");
        let two = child(one, 2, "two");
        let other = child(latest, 3, "other");
        Self {
            dir,
            backend,
            // It grows by two blocks, and then both are undone.
            heads: [latest, one, two, other],
            finalized,
        }
    }

    fn head(&self, phase: usize) {
        self.backend.set_heads(self.heads[phase], self.finalized);
    }
}

fn build() -> Build {
    Build {
        id: "a test".into(),
        // Nothing starts a daemon here but the test.
        program: "/nothing".into(),
    }
}

/// Runs `work` with a daemon that has nothing in memory or on disk.
fn with_daemon<T>(work: impl FnOnce(&Home) -> T) -> T {
    let scratch = Scratch::new();
    let home = Home::at(&scratch.0);
    let daemon = thread::spawn({
        let home = home.clone();
        move || serve(home, &build().id).unwrap()
    });
    let until = Instant::now() + Duration::from_secs(20);
    let mut first = loop {
        match Client::running(home.clone(), build()) {
            Ok(Some(client)) => break client,
            _ => assert!(Instant::now() < until, "the daemon does not answer"),
        }
        thread::sleep(Duration::from_millis(1));
    };
    let result = work(&home);
    first.ask(&Request::Stop).unwrap();
    daemon.join().unwrap();
    result
}

/// One session's reader. It asks what its numbers say, and what it was told.
struct Reader {
    client: Client,
    session: String,
    rpc: String,
    numbers: Numbers,
    handles: Vec<String>,
    told: Vec<String>,
}

impl Reader {
    fn new(home: &Home, chain: &Branches, session: String, seed: u64) -> Self {
        Self {
            client: Client::connect(home.clone(), build(), None, None).unwrap(),
            session,
            rpc: format!("fixture:{}", chain.dir.display()),
            numbers: Numbers(seed),
            handles: Vec::new(),
            told: Vec::new(),
        }
    }

    fn step(&mut self) {
        let contract =
            [Target::Account(PROXY), Target::Account(SECOND)][self.numbers.next(2)].clone();
        let verb = match self.numbers.next(10) {
            0 | 1 => Verb::Show {
                target: contract,
                check_slots: Vec::new(),
            },
            2 | 3 => Verb::Tail {
                contracts: [vec![], vec![contract]][self.numbers.next(2)].clone(),
                from: [None, Some(BlockRef::Number(4_317_228).into())][self.numbers.next(2)],
                last: None,
                moves: true,
                after: None,
                wait_ms: 0,
            },
            4 => Verb::Diff {
                contract,
                after: [None, Some(BlockRef::Number(4_317_226).into())][self.numbers.next(2)],
                last: None,
            },
            5 => Verb::Source {
                contract,
                want: SourceWant::Files,
            },
            // The blocks added here write what the first one reads, and the
            // upgrade in the recording moves the second.
            6 => Verb::Why(Why::Call {
                contract: Target::Account(PROXY),
                signature: ["pendingOwner", "impl"][self.numbers.next(2)].into(),
                args: Vec::new(),
            }),
            asks => {
                let Some(count) = self.handles.len().checked_sub(1) else {
                    return;
                };
                let handle = self.handles[self.numbers.next(count + 1)].clone();
                match asks {
                    7 => Verb::Why(Why::Handle(handle)),
                    _ => Verb::Inspect {
                        target: Target::Handle(handle),
                    },
                }
            }
        };
        let delta = [
            Baseline::Ignore,
            Baseline::Since,
            Baseline::Since,
            Baseline::Reset,
        ];
        let read = Read {
            session: self.session.clone(),
            endpoints: Endpoints {
                rpc: Some(self.rpc.clone()),
                ..Endpoints::default()
            },
            registry: None,
            is_beside: false,
            question: Question {
                chain: Chain::Hoodi,
                layouts: Vec::new(),
                block: BlockAt::default(),
                delta: delta[self.numbers.next(4)],
                verb,
            },
        };
        let asked = format!("{:?} {:?}", read.question.delta, read.question.verb);
        let reply = self.client.ask(&Request::Read(Box::new(read))).unwrap();
        // What a reader prints gets a handle.
        let printed: Vec<Thing> = match &reply {
            Reply::Answer {
                answer: Answer::Tail(tail),
                ..
            } => tail
                .blocks
                .iter()
                .flat_map(|block| {
                    let writes = block.facts.iter().filter(|fact| fact.storage().is_some());
                    writes.map(|fact| Thing::Write(Box::new(fact.clone())))
                })
                .collect(),
            Reply::Answer {
                answer: Answer::Shown(_),
                ..
            } => vec![Thing::Account(PROXY)],
            Reply::Answer {
                answer: Answer::Viewed(viewed),
                ..
            } => vec![Thing::View(Box::new(viewed.call.clone().into()))],
            _ => Vec::new(),
        };
        let handles = self
            .client
            .mint(&self.session, Chain::Hoodi.into(), printed, Vec::new())
            .unwrap();
        self.told.push(format!(
            "{asked}\n{}\n{handles:?}",
            serde_json::to_string(&reply).unwrap()
        ));
        self.handles.extend(handles);
    }
}

/// What each of `readers` is told, all of them at once on one daemon.
fn together(
    chain: &Branches,
    seed: u64,
    readers: &[usize],
    name: impl Fn(usize) -> String,
) -> Vec<Vec<String>> {
    chain.head(0);
    let turn = Arc::new(Barrier::new(readers.len() + 1));
    with_daemon(|home| {
        thread::scope(|scope| {
            let running: Vec<_> = readers
                .iter()
                .map(|number| {
                    let seed = (seed + 1) * 1_000 + *number as u64;
                    let mut reader = Reader::new(home, chain, name(*number), seed);
                    let turn = turn.clone();
                    scope.spawn(move || {
                        for _ in 0..chain.heads.len() {
                            turn.wait();
                            (0..STEPS).for_each(|_| reader.step());
                            turn.wait();
                        }
                        reader.told
                    })
                })
                .collect();
            for phase in 0..chain.heads.len() {
                chain.head(phase);
                turn.wait();
                turn.wait();
            }
            running.into_iter().map(|run| run.join().unwrap()).collect()
        })
    })
}

#[test]
fn what_a_session_is_told_does_not_depend_on_the_others() {
    let everyone: Vec<usize> = (0..SESSIONS).collect();
    let own = |number| format!("agent-{number}");
    let (mut answers, mut reorgs, mut told_apart) = (0, 0, 0);
    let mut views = 0;
    for seed in 0..SEEDS {
        let scratch = Scratch::new();
        let chain = Branches::new(scratch.0.join("chain"));
        let at_once = together(&chain, seed, &everyone, own);
        let alone: Vec<Vec<String>> = everyone
            .iter()
            .flat_map(|number| together(&chain, seed, &[*number], own))
            .collect();
        for (number, (at_once, alone)) in at_once.iter().zip(&alone).enumerate() {
            for (at_once, alone) in at_once.iter().zip(alone) {
                assert_eq!(at_once, alone, "seed {seed}, session {number}");
                answers += 1;
                reorgs += usize::from(
                    at_once.contains("ref_reorged") || at_once.contains("\"reorged\":true"),
                );
                let view = at_once.contains("\"viewed\"");
                views += usize::from(view && !at_once.contains("\"moves\":[]"));
            }
            assert_eq!(at_once.len(), alone.len());
        }
        // Stored mutant: every reader in one session. If this check could
        // not tell that from sessions of their own, it would show nothing.
        if seed < 3 {
            told_apart +=
                usize::from(together(&chain, seed, &everyone, |_| "shared".into()) != alone);
        }
    }
    println!(
        "{answers} answers compared, {reorgs} of them about a reorg and {views} about a View that moved"
    );
    assert!(
        answers > 500 && reorgs > 10 && views > 10,
        "{answers} answers, {reorgs} reorgs, {views} Views"
    );
    assert_eq!(told_apart, 3, "a shared session was not noticed");
}

/// Connections that say nothing hold up neither the daemon's threads nor, once
/// one of them is gone, the next reader.
#[test]
fn connections_over_the_limit_wait_for_a_place() {
    with_daemon(|home| {
        // <home>/cache/hoodi
        let cache = home.chain(Chain::Hoodi);
        let socket = cache.ancestors().nth(2).unwrap().join("run/ethm.sock");
        // The first client of `with_daemon` has a place too.
        let mut silent: Vec<UnixStream> = (0..127)
            .map(|_| UnixStream::connect(&socket).unwrap())
            .collect();
        let (send, served) = mpsc::channel();
        let (home, hurried) = (home.clone(), home.clone());
        let reader = thread::spawn(move || {
            let client = Client::connect(home, build(), None, None);
            send.send(client.is_ok()).unwrap();
        });
        // One who has no time for that is told so when it is over.
        let soon = Instant::now() + Duration::from_millis(100);
        let late = Client::connect(hurried, build(), None, Some(soon));
        assert!(matches!(late, Err(ConnectError::Late(_))), "{late:?}");
        assert!(soon.elapsed() < Duration::from_secs(2));
        assert!(served.recv_timeout(Duration::from_millis(300)).is_err());
        silent.pop();
        assert_eq!(served.recv_timeout(Duration::from_secs(9)), Ok(true));
        reader.join().unwrap();
    });
}
