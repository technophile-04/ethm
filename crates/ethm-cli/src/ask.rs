//! From arguments to a question, and from its answer to output.

use std::{
    env,
    error::Error,
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf, absolute},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};

use alloy_primitives::{B256, U256};
use ethm_core::{Class, Fact};
use ethm_daemon::{
    Answer, Baseline, Build, Client, ConnectError, Cursor, Failed, FailedKind, GivenFile,
    GivenLayout, Home, Query, Question, Read, RegistryAt, Reply, Request, Shown, SlotVerdict,
    SourceWant, Tail, Target, Thing, Verb, Why,
};
use ethm_providers::{BlockRef, ChainId, GivenAbi, MAINNET, NodeChoice};
use ethm_query::{CallText, Calls, Function};
use ethm_registry::{Pinned, Registry};
use ethm_state::{BlockId, Chain, Endpoints};
use serde_json::{Value, json};

use crate::{
    args::{self, Globals, Reading},
    cards, emit,
    failure::{Failure, Reported},
    json,
    line::{self, Line},
    scope::{self, Scope},
    text::{self, Limits},
    told, why,
};

/// How long one question of a followed `tail` waits for a new block.
const FOLLOW: Duration = Duration::from_secs(30);
/// How long a followed `tail` waits after a node failed, and how often in a
/// row it does before it gives up.
const RETRY: Duration = Duration::from_secs(3);
const RETRIES: u32 = 10;
/// How long a question to a node may take when nobody says otherwise.
const TOLD: Duration = Duration::from_secs(10);

/// The largest batch. It has room for the most calls, each with much in it.
const BATCH: u64 = 4 << 20;

/// One session of a daemon, for one command.
pub(crate) struct Ask<'a> {
    globals: &'a Globals,
    started: Instant,
    /// The chain that was named. Without one it is the node's.
    named: Option<ChainId>,
    /// The chain of what was proven last.
    chain: Chain,
    session: String,
    client: Client,
    /// Why the head of the last answer is not the newest trusted one.
    problem: Option<String>,
    /// The answer in both its forms, when it is kept and not printed.
    kept: Option<Kept>,
}

/// An answer that was not printed: the text a terminal shows, and the object
/// `--json` prints with the handles of that text in its `refs`.
#[derive(Default)]
pub(crate) struct Kept {
    pub(crate) text: String,
    pub(crate) object: Value,
    /// Whether a question got its answer, so that there are handles to ask
    /// about.
    pub(crate) has_answer: bool,
}

fn variable(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// The chain in `ETHM_CHAIN`, or in `ETHM_NETWORK`, its older name.
fn chain_of_environment() -> Result<Option<ChainId>, Failure> {
    let named = |name| Some((name, variable(name)?));
    let Some((name, value)) = named("ETHM_CHAIN").or_else(|| named("ETHM_NETWORK")) else {
        return Ok(None);
    };
    let chain = value.parse();
    chain
        .map(Some)
        .map_err(|error| Failure::usage(format!("{name}: {error}")))
}

/// The endpoint in the flag, or in `ETHM_<what>_<NETWORK>`.
fn endpoint(flag: Option<&String>, what: &str, chain: Chain) -> Option<String> {
    let name = format!("ETHM_{what}_{}", chain.name().to_uppercase());
    flag.cloned().or_else(|| variable(&name))
}

/// The project a user is in, if any: the nearest directory with the settings
/// of Foundry or Hardhat.
fn project() -> Option<PathBuf> {
    const SETTINGS: [&str; 5] = [
        "foundry.toml",
        "hardhat.config.ts",
        "hardhat.config.js",
        "hardhat.config.cjs",
        "hardhat.config.mjs",
    ];
    let here = env::current_dir().ok()?;
    let has_settings = |dir: &&Path| SETTINGS.iter().any(|file| dir.join(file).is_file());
    here.ancestors().find(has_settings).map(Path::to_path_buf)
}

/// The block as the told path names it.
fn block_ref(block: BlockId) -> BlockRef {
    match block {
        BlockId::Latest => BlockRef::Latest,
        BlockId::Finalized => BlockRef::Finalized,
        BlockId::Number(number) => BlockRef::Number(number),
        BlockId::Hash(hash) => BlockRef::Hash(hash),
    }
}

/// The calls of a batch: the lines of a file, or of stdin when it is `-`.
fn batch(file: &Path) -> Result<Vec<Result<CallText, String>>, Failure> {
    let mut bytes = Vec::new();
    let read = match file.as_os_str() == "-" {
        true => io::stdin().take(BATCH + 1).read_to_end(&mut bytes),
        false => fs::File::open(file).and_then(|it| it.take(BATCH + 1).read_to_end(&mut bytes)),
    };
    read.map_err(|error| Failure::missing(format!("{}: {error}", file.display())))?;
    if bytes.len() as u64 > BATCH {
        return Err(Failure::usage(format!(
            "the batch is longer than {} MB: ask in several",
            BATCH >> 20
        )));
    }
    // Bytes that are no text are a problem of the line they are on.
    let calls = CallText::read_all(&String::from_utf8_lossy(&bytes));
    if calls.is_empty() {
        return Err(Failure::usage(
            "there is no call in the batch: write one on each line, such as `USDC decimals()(uint8)`"
                .into(),
        ));
    }
    Ok(calls)
}

/// A recording's path from the root: the daemon runs in another directory.
fn recording(url: String) -> Result<String, Failure> {
    match url.strip_prefix("fixture:") {
        Some(dir) => Ok(format!("fixture:{}", from_root(dir)?)),
        None => Ok(url),
    }
}

/// The registry to use: a URL as it is, or a path from the root. The root in
/// the environment is that of the registry there, and not of another one.
fn registry(globals: &Globals) -> Result<Option<RegistryAt>, Failure> {
    let (at, root) = match (&globals.registry, variable("ETHM_REGISTRY")) {
        (Some(at), _) => (at.clone(), None),
        (None, Some(at)) => (at, variable("ETHM_REGISTRY_ROOT")),
        (None, None) if globals.registry_root.is_some() => {
            return Err(Failure::usage(
                "--registry-root is for a registry: name it with --registry".into(),
            ));
        }
        (None, None) => return Ok(None),
    };
    let root = match (globals.registry_root, root) {
        (Some(root), _) => Some(root),
        (None, Some(root)) => Some(
            root.parse()
                .map_err(|_| Failure::usage("ETHM_REGISTRY_ROOT is not a hash".into()))?,
        ),
        (None, None) => None,
    };
    let is_url = at.starts_with("http://") || at.starts_with("https://");
    let at = if is_url { at } else { from_root(&at)? };
    Ok(Some(RegistryAt { at, root }))
}

/// The registry of `--registry` as it is now, read by this process.
pub(crate) fn pinned(globals: &Globals) -> Result<Arc<Pinned>, Failure> {
    let RegistryAt { at, root } = registry(globals)?
        .ok_or_else(|| Failure::usage("name the registry with --registry".into()))?;
    let (home, _) = here()?;
    Ok(Registry::open(&at, root, &home.registry())?.pinned()?)
}

fn from_root(dir: &str) -> Result<String, Failure> {
    let dir = absolute(dir).map_err(|error| Failure::missing(format!("{dir}: {error}")))?;
    dir.into_os_string()
        .into_string()
        .map_err(|_| Failure::usage("the path of a directory is not UTF-8".into()))
}

/// The user's directories and this build, for a line to the daemon.
fn here() -> Result<(Home, Build), Failure> {
    let problem = |error: std::io::Error| Failure::from(ethm_daemon::ConnectError::from(error));
    Ok((
        Home::from_env().map_err(problem)?,
        Build::this().map_err(problem)?,
    ))
}

/// The files of `--abi`, as bytes.
fn abis(files: &[PathBuf]) -> Result<Vec<GivenFile>, Failure> {
    let read = |file: &PathBuf| {
        let bytes = GivenAbi::bytes(file).map_err(|error| match error.source() {
            Some(source) => Failure::missing(format!("{error}: {source}")),
            None => Failure::usage(error.to_string()),
        })?;
        Ok(GivenFile {
            name: file.display().to_string(),
            bytes: bytes.into(),
        })
    };
    files.iter().map(read).collect()
}

/// The files of `--layout`, as bytes.
fn given(files: &[PathBuf]) -> Result<Vec<GivenLayout>, Failure> {
    let read = |file: &Path| {
        fs::read(file).map_err(|error| Failure::missing(format!("{}: {error}", file.display())))
    };
    files
        .iter()
        .map(|file| {
            let beside = file.with_extension("envelope.json");
            Ok(GivenLayout {
                file: read(file)?.into(),
                envelope: beside
                    .exists()
                    .then(|| read(&beside))
                    .transpose()?
                    .map(Into::into),
            })
        })
        .collect()
}

impl<'a> Ask<'a> {
    pub(crate) fn new(globals: &'a Globals) -> Result<Self, Failure> {
        let started = Instant::now();
        let named = match globals.chain {
            Some(chain) => Some(chain),
            None => chain_of_environment()?,
        };
        let idle = match (globals.idle_timeout, variable("ETHM_IDLE_TIMEOUT_MS")) {
            (Some(idle), _) => Some(idle),
            (None, Some(ms)) => Some(Duration::from_millis(ms.parse().map_err(|_| {
                Failure::usage("ETHM_IDLE_TIMEOUT_MS is not a number of milliseconds".into())
            })?)),
            (None, None) => None,
        };
        let (home, build) = here()?;
        let until = globals.timeout.map(|within| started + within);
        let client = Client::connect(home, build, idle, until);
        Ok(Self {
            globals,
            started,
            named,
            chain: Chain::Mainnet,
            session: globals
                .session
                .clone()
                .or_else(|| variable("ETHM_SESSION"))
                .unwrap_or_else(|| "default".into()),
            client: client.map_err(|error| failed(error, globals.timeout))?,
            problem: None,
            kept: None,
        })
    }

    /// Answers one question and gives the answer back, with nothing on
    /// stdout. It is empty when the question has none.
    pub(crate) fn keep(globals: &'a Globals, reading: Reading) -> (Kept, Result<(), Failure>) {
        let mut ask = match Self::new(globals) {
            Ok(ask) => ask,
            Err(failure) => return (Kept::default(), Err(failure)),
        };
        ask.kept = Some(Kept::default());
        let answered = ask.answer(reading);
        let failed =
            answered.map_err(|(Reported::Before(failure) | Reported::After(failure))| failure);
        (ask.kept.unwrap_or_default(), failed)
    }

    /// Answers one question.
    pub(crate) fn answer(&mut self, reading: Reading) -> Result<(), Reported> {
        match reading {
            Reading::Show {
                target,
                writes,
                check_slot,
                named,
                given,
            } => self.show(&Showing {
                target: &target,
                writes,
                check_slots: check_slot,
                layouts: &given.layout,
                abis: &named.abi,
                is_whole: false,
            }),
            Reading::Call {
                target,
                function,
                args,
                from,
                unit,
                batch: file,
                named,
            } => {
                let calls = match (target, file) {
                    (_, Some(file)) => self.within(move || batch(&file))?,
                    (Some(target), None) => vec![Ok(CallText {
                        target,
                        function: function.map(|signature| Function { signature, args }),
                    })],
                    (None, None) => return Err(Failure::usage("call what?".into()).into()),
                };
                let calls = Calls {
                    calls,
                    from,
                    units: unit,
                };
                self.call(calls, &named.abi)
            }
            Reading::Tail {
                contracts,
                from,
                follow,
                only,
                given,
            } => self.tail(&contracts, from, only, follow, &given.layout),
            Reading::Diff { tx: Some(_), .. } => Err(Failure::usage(
                "--tx is for a recorded block; `ethm show <hash> --writes` has those of a transaction".into(),
            )
            .into()),
            Reading::Diff {
                target,
                range,
                last,
                tx: None,
                given,
            } => self.diff(&target, range.as_deref(), last, &given.layout),
            Reading::Inspect { target, given } => self.inspect(&target, &given.layout),
            Reading::Why {
                target,
                function,
                args,
                given,
            } => self.why(&target, function.as_deref(), &args, &given.layout),
            Reading::Source {
                contract,
                file,
                abi,
                layout,
                lines,
            } => {
                let want = match (file, abi, layout) {
                    (Some(file), ..) => SourceWant::File(file),
                    (None, true, _) => SourceWant::Abi,
                    (None, false, true) => SourceWant::Layout,
                    (None, false, false) => SourceWant::Files,
                };
                self.source(&contract, want, lines)
            }
        }
    }

    // --- What is told ---

    /// The node to ask, by the one order for all commands.
    fn node(&self) -> Result<NodeChoice, Failure> {
        let from_root = |url: String| recording(url.clone()).unwrap_or(url);
        let rpc = self.globals.rpc.clone().map(from_root);
        let node = NodeChoice::new(self.named, rpc.as_deref(), |name| {
            variable(name).map(from_root)
        });
        node.map_err(|error| Failure::usage(error.to_string()))
    }

    /// The time that is left of the command. One that has no limit of its own
    /// has the `usual` one from now on.
    fn left(&self, usual: Option<Duration>) -> Option<Duration> {
        let within = self.globals.timeout;
        within.map_or(usual, |it| Some(it.saturating_sub(self.started.elapsed())))
    }

    /// Does what can take for ever, such as reading a pipe, for as long as the
    /// command has time.
    fn within<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let (send, done) = mpsc::channel();
        thread::spawn(move || send.send(work()));
        let done = match self.left(None) {
            Some(left) => done.recv_timeout(left),
            None => done.recv().map_err(Into::into),
        };
        done.map_err(|error| match (error, self.globals.timeout) {
            (mpsc::RecvTimeoutError::Timeout, Some(within)) => Failure::late(within),
            _ => unexpected(),
        })?
    }

    /// Sends a request that has to be answered in the time that is left.
    fn send(&mut self, request: &Request, usual: Option<Duration>) -> Result<Reply, Failure> {
        let left = self.left(usual);
        match self.client.ask_within(request, left) {
            Ok(Reply::Failed(failed)) => Err(failed.into()),
            Ok(reply) => Ok(reply),
            Err(error) => Err(failed(error, self.globals.timeout.or(usual))),
        }
    }

    /// The handles of things that are printed.
    fn mint(&mut self, chain: ChainId, things: Vec<Thing>) -> Result<Vec<String>, Failure> {
        let minted = self.client.mint(&self.session, chain, things);
        minted.map_err(|error| failed(error, self.globals.timeout))
    }

    fn query(
        &mut self,
        question: Question,
        at: BlockId,
        files: &[PathBuf],
    ) -> Result<Told, Failure> {
        let node = self.node()?;
        let is_recorded = node.url().starts_with("fixture:");
        // The node that is asked about any chain says nothing about mainnet.
        let of_mainnet = |name: &str| variable(name).filter(|_| name != "ETH_RPC_URL");
        let files = files.to_vec();
        let abis = match files.is_empty() {
            true => Vec::new(),
            false => self.within(move || abis(&files))?,
        };
        let query = Query {
            session: self.session.clone(),
            node,
            ens: NodeChoice::new(Some(ChainId(MAINNET.chain_id)), None, of_mainnet).ok(),
            at: block_ref(at),
            abis,
            project: project(),
            within_ms: self.left(Some(TOLD)).map(|it| it.as_millis() as u64),
            question,
        };
        match self.send(&Request::Ask(Box::new(query)), Some(TOLD))? {
            Reply::Told(answer) => Ok(*answer),
            _ => Err(unexpected()),
        }
        .map(|answer| Told {
            answer,
            is_recorded,
        })
    }

    /// Prints an answer that a node gave, in the form asked for.
    fn tell(&mut self, told: &Told) -> Result<(), Reported> {
        let answer = &told.answer;
        let asks_proof = self.globals.strict.is_some();
        let refusal =
            told::unanswered(answer).or_else(|| told::refusal(answer).filter(|_| asks_proof));
        let cap = (!self.globals.all).then_some(self.globals.most_chars());
        let lines = told::card(answer, told.ago(), cap);
        let is_json = self.globals.json && self.kept.is_none();
        let things = match is_json {
            true => told::things(answer),
            false => line::things(&lines),
        };
        let handles = self.mint(answer.chain, things.clone())?;
        let object = || told::object(answer, refusal.as_ref(), &things, &handles);
        if self.kept.is_some() {
            self.kept = Some(Kept {
                text: line::write(&lines, &handles, false),
                object: object(),
                has_answer: true,
            });
        } else if is_json {
            emit(&json::line(&object()));
        } else {
            emit(&line::write(
                &lines,
                &handles,
                self.globals.color.decorate(),
            ));
        }
        refusal.map_or(Ok(()), |failure| Err(Reported::After(failure)))
    }

    fn call(&mut self, calls: Calls, abis: &[PathBuf]) -> Result<(), Reported> {
        if self.globals.delta {
            return Err(Failure::usage(
                "`call` compares nothing: `ethm why` with a View says what moved it".into(),
            )
            .into());
        }
        let at = self.globals.block.unwrap_or(BlockId::Latest);
        let mut told = self.query(Question::Call(calls), at, abis)?;
        if self.wants_proof() {
            let note = match Chain::of(told.answer.chain) {
                Some(_) => "not proven: `ethm why` runs a call on proven state".into(),
                None => Failure::no_proof(told.answer.chain).message,
            };
            told.answer.trust.notes.push(note);
        }
        self.tell(&told)
    }

    fn show(&mut self, showing: &Showing<'_>) -> Result<(), Reported> {
        let (target, block) = args::target(showing.target)?;
        if let (Some(_), Some(_)) = (block, self.globals.block) {
            return Err(twice().into());
        }
        let is_write = matches!(&target, Target::Handle(handle) if handle.starts_with("@w"));
        let only_proven = is_write
            || showing.writes
            || !showing.check_slots.is_empty()
            || !showing.layouts.is_empty();
        if only_proven && !showing.abis.is_empty() {
            return Err(Failure::usage(
                "--abi names what a node says, and what is proven is named by --layout".into(),
            )
            .into());
        }
        let mut note = None;
        if only_proven || self.wants_proof() {
            match self.show_proven(target.clone(), block, showing) {
                // What cannot be proven is still answered, and it says so.
                Err(Reported::Before(failure))
                    if !only_proven && failure.code == "not_available" =>
                {
                    note = Some(format!("not proven: {}", failure.message));
                }
                ended => return ended,
            }
        } else if self.globals.delta {
            return Err(Failure::usage(
                "--delta is for what is proven: `ethm inspect <contract> --delta`, or `ethm show <block> --writes --delta`".into(),
            )
            .into());
        }
        let question = match target {
            Target::Block => Question::Block,
            _ => Question::Show(showing.target.into()),
        };
        let at = block.or(self.globals.block).unwrap_or(BlockId::Latest);
        let mut told = self.query(question, at, showing.abis)?;
        told.answer.trust.notes.extend(note);
        self.tell(&told)
    }

    fn wants_proof(&self) -> bool {
        self.globals.verify || self.globals.strict.is_some()
    }

    // --- What is proven ---

    /// The chain to prove something on. A node that was named without its
    /// chain says which one it is on, and so does a recording of one. Only the
    /// recording of a whole chain does not.
    fn provable(&mut self) -> Result<Chain, Failure> {
        let named = match self.named {
            Some(named) => named,
            None => {
                let node = self.node()?;
                let is_given = self.globals.rpc.is_some() || variable("ETH_RPC_URL").is_some();
                let recorded = node.url().strip_prefix("fixture:");
                if !is_given || recorded.is_some_and(|it| Path::new(it).is_dir()) {
                    ChainId(MAINNET.chain_id)
                } else {
                    match self.send(&Request::ChainOf(node), None)? {
                        Reply::ChainOf(chain) => chain,
                        _ => return Err(unexpected()),
                    }
                }
            }
        };
        self.named = Some(named);
        Chain::of(named).ok_or_else(|| Failure::no_proof(named))
    }

    fn prove(
        &mut self,
        verb: Verb,
        block: Option<BlockId>,
        files: &[PathBuf],
    ) -> Result<Answer, Failure> {
        self.chain = self.provable()?;
        let read = self.read(verb, block, files)?;
        match self.send(&Request::Read(Box::new(read)), None)? {
            Reply::Answer { answer, problem } => {
                self.problem = problem;
                Ok(answer)
            }
            _ => Err(unexpected()),
        }
    }

    fn read(&self, verb: Verb, block: Option<BlockId>, files: &[PathBuf]) -> Result<Read, Failure> {
        let globals = self.globals;
        let rpc = endpoint(globals.rpc.as_ref(), "RPC", self.chain)
            .or_else(|| variable("ETH_RPC_URL"))
            .map(recording)
            .transpose()?;
        if let (Some(_), Some(_)) = (block, globals.block) {
            return Err(twice());
        }
        Ok(Read {
            session: self.session.clone(),
            chain: self.chain,
            endpoints: Endpoints {
                rpc,
                bal_rpc: endpoint(globals.bal_rpc.as_ref(), "BAL_RPC", self.chain),
                beacon: endpoint(globals.beacon.as_ref(), "BEACON", self.chain),
                checkpoint: globals.checkpoint,
            },
            registry: registry(globals)?,
            layouts: given(files)?,
            block: block.or(globals.block).unwrap_or(BlockId::Latest),
            delta: match (globals.delta, globals.full) {
                (false, _) => Baseline::Ignore,
                (true, false) => Baseline::Since,
                (true, true) => Baseline::Reset,
            },
            verb,
        })
    }

    /// The limits of the answer that was just given: what is wrong with its
    /// head takes room too.
    fn limits(&self) -> Limits {
        let note: usize = self.head_note().iter().map(|line| line.width() + 1).sum();
        let cap = self.globals.most_chars().saturating_sub(note);
        Limits {
            cap: (!self.globals.all).then_some(cap),
            only: None,
        }
    }

    /// Who inspects something wants to check it, so nothing is left out unless
    /// they say how long it may be.
    fn limits_of_whole(&self) -> Limits {
        let limits = self.limits();
        Limits {
            cap: self.globals.max_chars.and(limits.cap),
            ..limits
        }
    }

    fn head_note(&self) -> Option<Line> {
        text::head_note(self.problem.as_deref()?).into()
    }

    /// Prints lines, with a handle for each thing they show.
    fn print(&mut self, lines: &[Line]) -> Result<(), Failure> {
        let things = line::things(lines);
        let handles = self.mint(self.chain.into(), things)?;
        emit(&line::write(lines, &handles, self.globals.color.decorate()));
        Ok(())
    }

    fn print_json(&mut self, answer: Value, things: Vec<Thing>) -> Result<(), Failure> {
        let handles = self.mint(self.chain.into(), things.clone())?;
        let answer = json::with_problem(answer, self.problem.as_deref());
        emit(&json::line(&json::with_refs(
            self.chain.into(),
            answer,
            &things,
            &handles,
        )));
        Ok(())
    }

    /// Prints one answer in the form asked for. A policy turns down an
    /// answer that is whole. So does a check that failed, and a program gets
    /// only the error then: it may not look at `ok`.
    fn finish(
        &mut self,
        lines: impl FnOnce() -> Vec<Line>,
        answer: impl FnOnce(Option<&Failure>) -> Value,
        things: impl FnOnce() -> Vec<Thing>,
        refusal: Option<Failure>,
    ) -> Result<(), Reported> {
        let with_note = |mut lines: Vec<Line>, note: Option<Line>| {
            let after_first = 1.min(lines.len());
            lines.splice(after_first..after_first, note);
            lines
        };
        if self.kept.is_some() {
            let lines = with_note(lines(), self.head_note());
            let things = line::things(&lines);
            let handles = self.mint(self.chain.into(), things.clone())?;
            let object = json::with_problem(answer(refusal.as_ref()), self.problem.as_deref());
            self.kept = Some(Kept {
                text: line::write(&lines, &handles, false),
                object: json::with_refs(self.chain.into(), object, &things, &handles),
                has_answer: true,
            });
        } else if self.globals.json {
            match &refusal {
                Some(failure) if failure.withholds() => {
                    emit(&json::line(&json::error(failure)));
                }
                refusal => self.print_json(answer(refusal.as_ref()), things())?,
            }
        } else {
            let lines = with_note(lines(), self.head_note());
            self.print(&lines)?;
        }
        refusal.map_or(Ok(()), |failure| Err(Reported::After(failure)))
    }

    fn show_proven(
        &mut self,
        target: Target,
        block: Option<BlockId>,
        showing: &Showing<'_>,
    ) -> Result<(), Reported> {
        let verb = Verb::Show {
            target,
            check_slots: showing.check_slots.clone(),
        };
        let Answer::Shown(shown) = self.prove(verb, block, showing.layouts)? else {
            return Err(unexpected().into());
        };
        let (chain, strict) = (self.chain, self.globals.strict);
        let limits = match showing.is_whole {
            true => self.limits_of_whole(),
            false => self.limits(),
        };
        match shown {
            Shown::Contract(card) => {
                let mismatch = card
                    .slot_checks
                    .iter()
                    .find(|check| check.verdict != SlotVerdict::Match);
                let refusal = if let Some(check) = mismatch {
                    Some(Failure::slot_mismatch(format!(
                        "{}: {}",
                        cards::named(&card),
                        cards::slot_check(check)
                    )))
                } else {
                    scope::card_refusal(&card, strict)
                };
                let things = || {
                    let running = card.identity.running().map(|(account, _)| account);
                    let mut things = vec![Thing::Account(card.account)];
                    things.extend(
                        running
                            .filter(|running| *running != card.account)
                            .map(Thing::Account),
                    );
                    things
                };
                self.finish(
                    || cards::card(chain, &card, limits.cap),
                    |refusal| json::card(chain, &card, refusal),
                    things,
                    refusal,
                )
            }
            Shown::Changes(changes) => {
                let scope = Scope::changes(chain, &changes);
                self.finish(
                    || text::changes(&scope, &changes, limits),
                    |refusal| json::changes(&scope, &changes, refusal),
                    || handled(&scope.facts, transaction_of(&scope)),
                    scope::refusal([&scope], strict),
                )
            }
        }
    }

    fn diff(
        &mut self,
        target: &str,
        range: Option<&str>,
        last: Option<u64>,
        files: &[PathBuf],
    ) -> Result<(), Reported> {
        let (contract, block) = args::target(target)?;
        if block.is_some() || matches!(contract, Target::Block | Target::Transaction(_)) {
            return Err(Failure::usage(
                "`diff` compares a contract at two blocks; `ethm show <block> --writes` has what one block wrote".into(),
            )
            .into());
        }
        let (after, to) = range.map(args::range).transpose()?.unwrap_or_default();
        let verb = Verb::Diff {
            contract,
            after,
            last,
        };
        let Answer::Diff(range) = self.prove(verb, to, files)? else {
            return Err(unexpected().into());
        };
        let (chain, limits) = (self.chain, self.limits());
        let refusal = scope::refusal([&Scope::range(chain, &range)], self.globals.strict);
        let facts: Vec<&Fact> = range.facts.iter().collect();
        self.finish(
            || text::range(chain, &range, limits),
            |refusal| json::range(chain, &range, refusal),
            || handled(&facts, range.by.iter().copied()),
            refusal,
        )
    }

    fn inspect(&mut self, text: &str, files: &[PathBuf]) -> Result<(), Reported> {
        let (target, _) = args::target(text)?;
        let is_contract = match &target {
            Target::Account(_) | Target::Name(_) | Target::Label(_) => true,
            Target::Handle(handle) => handle.starts_with("@c"),
            Target::Transaction(_) => false,
            Target::Block => {
                return Err(Failure::usage(
                    "`inspect` takes a contract, a transaction or a handle, and `ethm show <block> --writes` has what a block wrote".into(),
                )
                .into());
            }
        };
        if is_contract {
            let showing = Showing {
                target: text,
                writes: true,
                check_slots: Vec::new(),
                layouts: files,
                abis: &[],
                is_whole: true,
            };
            return self.show_proven(target, None, &showing);
        }
        let verb = Verb::Inspect { target };
        let Answer::Inspected(found) = self.prove(verb, None, files)? else {
            return Err(unexpected().into());
        };
        let (chain, cap) = (self.chain, self.limits_of_whole().cap);
        self.finish(
            || cards::inspected(chain, text, &found, cap),
            |refusal| json::inspected(chain, &found, refusal),
            Vec::new,
            scope::inspect_refusal(&found, self.globals.strict),
        )
    }

    fn source(
        &mut self,
        contract: &str,
        want: SourceWant,
        lines: Option<(usize, usize)>,
    ) -> Result<(), Reported> {
        let (contract, block) = args::target(contract)?;
        if block.is_some() {
            return Err(
                Failure::usage("`source` takes a contract, and --block a block".into()).into(),
            );
        }
        let verb = Verb::Source { contract, want };
        let Answer::Source(found) = self.prove(verb, None, &[])? else {
            return Err(unexpected().into());
        };
        let (chain, cap) = (self.chain, self.limits().cap);
        self.finish(
            || cards::source(chain, &found, cap, lines),
            |refusal| json::source(chain, &found, lines, refusal),
            Vec::new,
            scope::source_refusal(found.block, self.globals.strict),
        )
    }

    fn why(
        &mut self,
        target: &str,
        function: Option<&str>,
        args: &[String],
        files: &[PathBuf],
    ) -> Result<(), Reported> {
        let (contract, block) = args::target(target)?;
        if block.is_some() {
            return Err(Failure::usage(
                "`why` takes a contract with one of its functions, and --block a block".into(),
            )
            .into());
        }
        let question = match (contract, function) {
            (contract, Some(function)) => Why::Call {
                contract,
                signature: function.into(),
                args: args.to_vec(),
            },
            (Target::Handle(handle), None) => Why::Handle(handle),
            (_, None) => {
                return Err(Failure::usage(format!(
                    "why what? Give one of its functions, such as `ethm why {target} 'totalSupply()(uint256)'`, or a handle such as @v1 or @w1"
                ))
                .into());
            }
        };
        let strict = self.globals.strict;
        let answer = self.prove(Verb::Why(question), None, files)?;
        let chain = self.chain;
        match answer {
            Answer::Viewed(viewed) => {
                let cap = self.limits().cap;
                self.finish(
                    || why::viewed(chain, &viewed, cap),
                    |refusal| json::viewed(chain, &viewed, refusal),
                    || why::things(&viewed),
                    scope::viewed_refusal(&viewed, strict),
                )
            }
            Answer::Written(written) => self.finish(
                || why::written(chain, &written),
                |refusal| json::written(chain, &written, refusal),
                || {
                    let by = written.by.as_ref();
                    let mut things = vec![Thing::Account(written.fact.account)];
                    things.extend(by.map(|by| Thing::Transaction(by.hash)));
                    things.push(Thing::Write(written.fact.clone()));
                    things
                },
                scope::written_refusal(&written, strict),
            ),
            _ => Err(unexpected().into()),
        }
    }

    fn tail(
        &mut self,
        contracts: &[String],
        from: Option<u64>,
        only: Option<args::Only>,
        follow: bool,
        files: &[PathBuf],
    ) -> Result<(), Reported> {
        let contracts: Vec<Target> = contracts
            .iter()
            .map(|contract| match args::target(contract)? {
                (target, None) => Ok(target),
                _ => Err(Failure::usage(
                    "`tail` takes contracts, and --from the first block".into(),
                )),
            })
            .collect::<Result<_, _>>()?;
        if follow && self.globals.timeout.is_some() {
            return Err(Failure::usage("--follow never ends, so not --timeout".into()).into());
        }
        if follow && self.globals.block.is_some() {
            return Err(Failure::usage("--follow has no last block, so not --block".into()).into());
        }
        let question = |from: Option<u64>, after: Option<Cursor>, wait: Duration| Verb::Tail {
            contracts: contracts.clone(),
            from,
            after,
            wait_ms: wait.as_millis() as u64,
        };
        let only = only.map(Into::into);
        let Answer::Tail(first) = self.prove(question(from, None, Duration::ZERO), None, files)?
        else {
            return Err(unexpected().into());
        };
        if !follow {
            return self.tail_once(*first, only);
        }
        let mut tail = first;
        let mut failures = 0;
        self.say_problem(None);
        loop {
            // The first look always says where it starts. After it, a look
            // that found nothing says nothing.
            for one in block_by_block(&tail) {
                // Checked first: a program gets no line of a block whose
                // layout is shown wrong.
                let refusal = scope::refusal(&self.scopes(&one), self.globals.strict);
                let withheld = refusal.as_ref().is_some_and(Failure::withholds);
                if !(withheld && self.globals.json) {
                    self.tail_events(one, only)?;
                }
                if let Some(failure) = refusal {
                    self.say(&failure);
                    return Err(Reported::After(failure));
                }
            }
            let after = tail.head;
            tail = loop {
                let before = self.problem.clone();
                let next = self.prove(question(None, Some(after), FOLLOW), None, files);
                self.say_problem(before.as_deref());
                match next {
                    Ok(Answer::Tail(next)) if next.blocks.is_empty() && next.reorg.is_none() => {
                        failures = 0;
                    }
                    Ok(Answer::Tail(next)) => {
                        failures = 0;
                        break next;
                    }
                    Ok(_) => return Err(unexpected().into()),
                    // A node that is down for a moment is no reason to stop
                    // watching. What does not verify is.
                    Err(failure) if failure.exit == 5 && failures < RETRIES => {
                        failures += 1;
                        self.say(&failure);
                        thread::sleep(RETRY);
                    }
                    Err(failure) => {
                        self.say(&failure);
                        return Err(Reported::After(failure));
                    }
                }
            };
        }
    }

    /// Says what went wrong in the middle of a followed `tail`.
    fn say(&self, failure: &Failure) {
        if self.globals.json {
            let event = json::event("error", json::error(failure)["error"].clone());
            emit(&json::line(&event));
        } else {
            eprintln!("!! {}", failure.message);
        }
    }

    /// Says in a followed `tail` that the head has another problem than
    /// `before`, or none any more.
    fn say_problem(&self, before: Option<&str>) {
        let now = self.problem.as_deref();
        if now == before {
            return;
        }
        if self.globals.json {
            emit(&json::line(&json::problem(now)));
        } else if let Some(note) = self.head_note() {
            emit(&line::write(&[note], &[], self.globals.color.decorate()));
        }
    }

    fn scopes<'t>(&self, tail: &'t Tail) -> Vec<Scope<'t>> {
        tail.blocks
            .iter()
            .map(|block| Scope::tail(self.chain, block, tail))
            .collect()
    }

    fn tail_once(&mut self, tail: Tail, only: Option<Class>) -> Result<(), Reported> {
        let chain = self.chain;
        let refusal = scope::refusal(&self.scopes(&tail), self.globals.strict);
        let limits = Limits {
            only,
            ..self.limits()
        };
        let part = only.map(|class| scope::only(tail.clone(), class));
        let part = part.as_ref().unwrap_or(&tail);
        self.finish(
            || text::tail(chain, &tail, limits),
            |refusal| json::tail(chain, part, refusal),
            || tail_things(part),
            refusal,
        )
    }

    /// Prints what a followed `tail` found in one block.
    fn tail_events(&mut self, tail: Tail, only: Option<Class>) -> Result<(), Failure> {
        if !self.globals.json {
            let limits = Limits {
                only,
                ..self.limits()
            };
            return self.print(&text::tail(self.chain, &tail, limits));
        }
        // Text leaves out the same writes line by line, since it counts them
        // for each contract.
        let tail = match only {
            Some(class) => scope::only(tail, class),
            None => tail,
        };
        let writes = tail
            .blocks
            .iter()
            .flat_map(|block| json::named(&block.facts))
            .map(|fact| Thing::Write(Box::new(fact.clone())))
            .collect();
        let handles = self.mint(self.chain.into(), writes)?;
        let lines = json::events(&tail, handles);
        emit(&lines.iter().map(json::line).collect::<String>());
        Ok(())
    }
}

/// What `show` was asked for.
struct Showing<'a> {
    target: &'a str,
    writes: bool,
    check_slots: Vec<(U256, String)>,
    layouts: &'a [PathBuf],
    abis: &'a [PathBuf],
    /// Whether nothing is left out when nobody says how long it may be.
    is_whole: bool,
}

/// An answer that a node gave.
struct Told {
    answer: ethm_query::Answer,
    is_recorded: bool,
}

impl Told {
    /// How many seconds ago its block was. A recording has no now.
    fn ago(&self) -> Option<u64> {
        let time = self.answer.at?.time.filter(|_| !self.is_recorded)?;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        Some(now.ok()?.as_secs().saturating_sub(time))
    }
}

fn twice() -> Failure {
    Failure::usage("the block is given twice: in the target and in --block".into())
}

/// The same `tail` as one answer per block, each with its own room, so a
/// reader sees whole blocks however many came at once.
fn block_by_block(tail: &Tail) -> Vec<Tail> {
    if tail.blocks.is_empty() {
        return vec![tail.clone()];
    }
    let blocks = tail.blocks.iter().enumerate();
    blocks
        .map(|(position, block)| Tail {
            blocks: vec![block.clone()],
            reorg: tail.reorg.filter(|_| position == 0),
            skipped: tail.skipped.filter(|_| position == 0),
            ..tail.clone()
        })
        .collect()
}

fn transaction_of<'a>(scope: &'a Scope) -> impl Iterator<Item = Option<B256>> + 'a {
    let transactions = match scope.span {
        scope::Span::Block(transactions) => transactions,
        scope::Span::Range(_) => &[],
    };
    scope.facts.iter().map(|fact| {
        transactions
            .get(fact.at.idx.checked_sub(1)? as usize)
            .copied()
    })
}

/// What gets a handle in a JSON answer: every contract, and the first writes
/// with their transactions.
fn handled(facts: &[&Fact], by: impl IntoIterator<Item = Option<B256>>) -> Vec<Thing> {
    let mut things = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for fact in facts.iter().filter(|fact| fact.storage().is_some()) {
        if seen.insert(fact.account.into_word()) {
            things.push(Thing::Account(fact.account));
        }
    }
    let mut left = json::named(facts.iter().copied()).count();
    for (fact, by) in facts.iter().zip(by) {
        if left == 0 {
            break;
        }
        if fact.storage().is_none() {
            continue;
        }
        left -= 1;
        if let Some(hash) = by
            && seen.insert(hash)
        {
            things.push(Thing::Transaction(hash));
        }
        things.push(Thing::Write(Box::new((*fact).clone())));
    }
    things
}

fn tail_things(tail: &Tail) -> Vec<Thing> {
    let facts: Vec<&Fact> = tail.blocks.iter().flat_map(|block| &block.facts).collect();
    let by = tail.blocks.iter().flat_map(|block| {
        block.facts.iter().map(|fact| {
            let transactions = block.transactions.as_ref()?;
            transactions
                .get(fact.at.idx.checked_sub(1)? as usize)
                .copied()
        })
    });
    handled(&facts, by)
}

/// Why the daemon gave no answer. `within` is the time there was for it.
fn failed(error: ConnectError, within: Option<Duration>) -> Failure {
    match (error, within) {
        (ConnectError::Late(_), Some(within)) => Failure::late(within),
        (error, _) => error.into(),
    }
}

fn unexpected() -> Failure {
    Failed {
        kind: FailedKind::Internal,
        message: "the daemon answered another question".into(),
    }
    .into()
}

/// What `ethm daemon status` says. Asking starts nothing.
pub(crate) fn status_of_daemon(decorate: bool) -> Result<Kept, Failure> {
    let (home, build) = here()?;
    let status = match Client::running(home, build)? {
        None => None,
        Some(mut client) => match client.ask(&Request::Status)? {
            Reply::Status(status) => Some(status),
            Reply::Failed(failed) => return Err(failed.into()),
            _ => return Err(unexpected()),
        },
    };
    let lines = match &status {
        Some(status) => cards::status(status),
        None => vec!["no daemon runs · the next command starts one".into()],
    };
    Ok(Kept {
        text: line::write(&lines, &[], decorate),
        object: json::status(status.as_deref()),
        has_answer: true,
    })
}

/// `ethm daemon status`.
pub(crate) fn status(globals: &Globals) -> Result<(), Failure> {
    let status = status_of_daemon(globals.color.decorate())?;
    emit(&if globals.json {
        json::line(&status.object)
    } else {
        status.text
    });
    Ok(())
}

/// `ethm daemon stop`.
pub(crate) fn stop(globals: &Globals) -> Result<(), Failure> {
    let (home, build) = here()?;
    let ran = match Client::running(home, build)? {
        None => false,
        Some(mut client) => match client.ask(&Request::Stop)? {
            Reply::Stopped => true,
            Reply::Failed(failed) => return Err(failed.into()),
            _ => return Err(unexpected()),
        },
    };
    if globals.json {
        emit(&json::line(&json::done(json!({ "stopped": ran }))));
    } else {
        emit(if ran {
            "stopped · sessions are kept\n"
        } else {
            "no daemon runs\n"
        });
    }
    Ok(())
}
