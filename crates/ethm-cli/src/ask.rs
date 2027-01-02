//! From arguments to a question, and from its answer to output.

use std::{
    env,
    error::Error,
    fs,
    io::{self, Read as _},
    panic::resume_unwind,
    path::{Path, PathBuf, absolute},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};

use alloy_primitives::{B256, U256};
use ethm_core::{Class, Fact};
use ethm_daemon::{
    Build, Client, ConnectError, GivenFile, Home, Query, Question, Read, RegistryAt, Reply, Request,
};
use ethm_providers::{BlockRef, ChainId, GivenAbi, MAINNET, NodeChoice, Pinned};
use ethm_query::proven::{
    self, Answer, Baseline, Cursor, GivenLayout, Shown, SlotVerdict, TAIL, Tail, Target, Thing,
    Verb, Why,
};
use ethm_query::{
    BlockAt, BlocksAsked, CallText, Calls, Data, DiffAsked, Does, Function, Last, LogsAsked,
    LogsForm, ResolvedName, SimAsked, SourcePart, SourceWant, TailAsked, TxText, USUAL_HISTORY,
    WhyAsked,
};
use ethm_query::{Failed, FailedKind};
use ethm_registry::Registry;
use ethm_state::{Chain, Endpoints};
use serde_json::{Value, json};

use crate::{
    args::{self, Chains, Globals, Reading},
    cards, emit, export,
    failure::{Failure, Reported},
    json,
    line::{self, Line},
    scope::{self, Scope},
    source::Form,
    text::{self, Limits},
    told::{self, Writes},
    why,
    words::Room,
};

/// How long one question of a followed `tail` waits for a new block.
const FOLLOW: Duration = Duration::from_secs(30);
/// How long a followed `tail` waits after a node failed, and how often in a
/// row it does before it gives up.
const RETRY: Duration = Duration::from_secs(3);
const RETRIES: u32 = 10;
/// How long a question to a node may take when nobody says otherwise.
const TOLD: Duration = Duration::from_secs(10);
/// The same for more than the usual few transactions of a wallet.
const HISTORY: Duration = Duration::from_secs(30);
/// The same for a run on proven state.
const PROVEN: Duration = Duration::from_secs(60);
/// How long an answer that is told waits for what was written in its blocks.
const WRITES: Duration = Duration::from_millis(1_500);

/// How many events or groups `logs` prints when nobody says, and how many
/// accounts each way.
const ROWS: usize = 10;
const NET: usize = 5;

/// The largest batch. It has room for the most calls, each with much in it.
const BATCH: u64 = 4 << 20;

/// Writes the files of a source where they were asked for. What a policy turns
/// down is only printed, and then it was written nowhere.
fn saved<'a>(
    part: &mut SourcePart,
    form: Form<'a>,
    to: Option<&Path>,
    refusal: Option<&Failure>,
) -> Result<Form<'a>, Failure> {
    match to {
        Some(directory) if refusal.is_none() => export::save(part, directory)?,
        _ => {
            return Ok(Form {
                saved: None,
                ..form
            });
        }
    }
    Ok(form)
}

/// `show`, on each of the chains that are named. All of them are asked at the
/// same time, and printed in the order that they are named in, so that a handle
/// has the same number each time. One that does not answer takes nothing from
/// the others.
pub(crate) fn show(globals: &Globals, reading: Reading) -> Result<(), Reported> {
    let named = match &globals.chain {
        Some(named) => Some(named.clone()),
        None => chains_of_environment()?,
    };
    let Some(chains) = named.as_ref().and_then(Chains::several) else {
        return Ask::new(globals)?.answer(reading);
    };
    if globals.rpc.is_some() {
        return Err(Failure::usage(
            "a node is on one chain: name one with --chain, or leave out --rpc".into(),
        )
        .into());
    }
    // What is wrong with the question is so on every chain, and nobody has to be
    // asked for it.
    if let Some(showing) = Showing::of(&reading) {
        showing.checked(globals)?;
    }
    let each = chains.iter().map(|chain| Globals {
        chain: Some((*chain).into()),
        // An object has all.
        all: globals.all || globals.json,
        ..globals.clone()
    });
    let each: Vec<Globals> = each.collect();
    let asked: Vec<_> = thread::scope(|scope| {
        let one = |globals| {
            let reading = reading.clone();
            scope.spawn(move || -> Result<_, Reported> {
                let mut ask = Ask::new(globals)?;
                ask.ahead = ask.look_ahead(&reading)?;
                Ok((ask, reading))
            })
        };
        let all: Vec<_> = each.iter().map(one).collect();
        all.into_iter().map(|it| it.join()).collect()
    });
    let (mut objects, mut failures) = (Vec::new(), Vec::new());
    for (at, (chain, asked)) in chains.iter().zip(asked).enumerate() {
        if at > 0 && !globals.json {
            emit("\n");
        }
        let asked = asked.unwrap_or_else(|panic| resume_unwind(panic));
        let (kept, ended) = match asked {
            Err(failed) => (None, Err(failed)),
            Ok((mut ask, reading)) => {
                ask.kept = globals.json.then(Kept::default);
                let ended = ask.answer(reading);
                (ask.kept, ended)
            }
        };
        let failure = ended.err().map(|it| match it {
            Reported::Before(failure) | Reported::After(failure) => failure,
        });
        let object = kept.filter(|it| it.has_answer).map(|it| it.object);
        let error = || failure.as_ref().map(json::error).unwrap_or_default();
        let mut object = object.unwrap_or_else(error);
        // Each one says which it is of, in whatever form its answer is.
        object["chain"] = told::chain(*chain);
        objects.push(object);
        failures.extend(failure.map(|it| it.on(*chain)));
    }
    if globals.json {
        emit(&json::line(&json!({
            "ok": failures.is_empty(),
            "ethm": env!("CARGO_PKG_VERSION"),
            "verb": "show",
            "chains": objects,
        })));
    }
    // The gravest one says how it ended, whatever order the chains are in. The
    // others go before it.
    let gravest = (0..failures.len()).min_by_key(|at| failures[*at].rank());
    let gravest = gravest.map(|at| failures.remove(at));
    for failure in failures.iter().filter(|_| !globals.json) {
        eprintln!("{}", failure.text());
    }
    gravest.map_or(Ok(()), |failure| Err(Reported::After(failure)))
}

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
    /// The ENS names that the last answer has addresses from. The handles of
    /// those accounts keep them.
    resolved: Vec<ResolvedName>,
    /// The answer in both its forms, when it is kept and not printed.
    kept: Option<Kept>,
    /// What a node said before it is the turn of this answer to be printed.
    ahead: Option<Told>,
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

/// The chains in `ETHM_CHAIN`, or in `ETHM_NETWORK`, its older name.
fn chains_of_environment() -> Result<Option<Chains>, Failure> {
    let named = |name| Some((name, variable(name)?));
    let Some((name, value)) = named("ETHM_CHAIN").or_else(|| named("ETHM_NETWORK")) else {
        return Ok(None);
    };
    let chains = value.parse();
    chains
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

/// What is in a file, or in stdin when it is `-`.
fn bounded(file: &Path) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    let read = match file.as_os_str() == "-" {
        true => io::stdin().take(BATCH + 1).read_to_end(&mut bytes),
        false => fs::File::open(file).and_then(|it| it.take(BATCH + 1).read_to_end(&mut bytes)),
    };
    read.map_err(|error| Failure::missing(format!("{}: {error}", file.display())))?;
    if bytes.len() as u64 > BATCH {
        return Err(Failure::usage(format!(
            "{} is longer than {} MB: ask in several",
            file.display(),
            BATCH >> 20
        )));
    }
    Ok(bytes)
}

/// The transactions of a bundle: the lines of a file, or of stdin.
fn bundle(file: &Path) -> Result<Vec<TxText>, Failure> {
    let bytes = bounded(file)?;
    TxText::read_all(&String::from_utf8_lossy(&bytes)).map_err(Failure::usage)
}

/// The calls of a batch: the lines of a file, or of stdin when it is `-`.
fn batch(file: &Path) -> Result<Vec<Result<CallText, String>>, Failure> {
    let bytes = bounded(file)?;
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
pub(crate) fn pinned(globals: &Globals) -> Result<Arc<ethm_registry::Pinned>, Failure> {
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
    let all = GivenAbi::bytes(files).map_err(|error| match error.source() {
        Some(source) => Failure::missing(format!("{error}: {source}")),
        None => Failure::usage(error.to_string()),
    })?;
    let given = files.iter().zip(all).map(|(file, bytes)| GivenFile {
        name: file.display().to_string(),
        bytes: bytes.into(),
    });
    Ok(given.collect())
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
        let named = match &globals.chain {
            Some(chain) => Some(chain.one()?),
            None => chains_of_environment()?.map(|it| it.one()).transpose()?,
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
            resolved: Vec::new(),
            kept: None,
            ahead: None,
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
            Reading::Show { .. } => match Showing::of(&reading) {
                Some(showing) => self.show(&showing),
                None => Err(unexpected().into()),
            },
            Reading::Call {
                target,
                function,
                args,
                from,
                unit,
                batch: file,
                calls: lines,
                named,
            } => {
                let calls = match (target, file) {
                    (_, Some(file)) => self.within(move || batch(&file))?,
                    (Some(target), None) => vec![Ok(CallText {
                        target,
                        function: function.map(|signature| Function { signature, args }),
                    })],
                    (None, None) if lines.is_empty() => {
                        return Err(Failure::usage("call what?".into()).into());
                    }
                    (None, None) => lines.iter().map(|it| CallText::read(it)).collect(),
                };
                let calls = Calls {
                    calls,
                    from,
                    units: unit,
                };
                self.call(calls, &named.abi)
            }
            Reading::Sim {
                target,
                function,
                args,
                from,
                value,
                to,
                data,
                tx,
                bundle: file,
                overrides,
                writes,
                named,
            } => {
                let hex = |it: String| ethm_query::hex(&it).map_err(Failure::usage);
                let one = |does| {
                    Ok(vec![TxText {
                        does,
                        from: None,
                        value,
                    }])
                };
                let transactions = match (file, tx, target) {
                    (Some(file), ..) => self.within(move || bundle(&file)),
                    (None, Some(raw), _) => one(Does::Raw(hex(raw)?)),
                    (None, None, Some(target)) => one(Does::Call(CallText {
                        target,
                        function: function.map(|signature| Function { signature, args }),
                    })),
                    (None, None, None) => match (to, data) {
                        (Some(target), None) => one(Does::Call(CallText {
                            target,
                            function: None,
                        })),
                        (to, data) => one(Does::Data {
                            to,
                            data: hex(data.unwrap_or_else(|| "0x".into()))?,
                        }),
                    },
                }?;
                let overrides = overrides.into_iter().map(|it| self.with_code(it));
                let asked = SimAsked {
                    transactions,
                    from,
                    overrides: overrides.collect::<Result<_, _>>()?,
                };
                self.sim(&asked, writes, &named.abi)
            }
            Reading::Logs {
                what,
                last,
                from,
                to,
                fields,
                involving,
                group,
                net,
                tx,
                top,
                by,
                named,
            } => {
                let form = match (net, tx) {
                    (true, _) => LogsForm::Net,
                    (_, true) => LogsForm::Groups(vec!["tx".into()]),
                    _ if !group.is_empty() => LogsForm::Groups(group),
                    _ => LogsForm::Events,
                };
                let mut blocks = BlocksAsked { last, from, to };
                // A block that is named by itself is all that is meant.
                if self.globals.block.is_some() && blocks == BlocksAsked::default() {
                    blocks.last = Some(Last::Blocks(1));
                }
                let asked = LogsAsked {
                    what,
                    blocks,
                    fields,
                    involving,
                    form,
                    by,
                    // An object has all, and text says how many it goes without.
                    most: top.or(match self.globals.all || self.globals.json {
                        true => None,
                        false if net => Some(NET),
                        false => Some(ROWS),
                    }),
                };
                self.logs(asked, &named.abi)
            }
            Reading::Tail {
                contracts,
                last,
                from,
                to,
                follow,
                writes,
                only,
                named,
                given,
            } => self.tail(&Tailing {
                contracts: &contracts,
                blocks: BlocksAsked { last, from, to },
                only_writes: writes || only.is_some() || !given.layout.is_empty(),
                only: only.map(Into::into),
                follow,
                abis: &named.abi,
                layouts: &given.layout,
            }),
            Reading::Diff { tx: Some(_), .. } => Err(Failure::usage(
                "--tx is for a recorded block; `ethm show <hash> --writes` has those of a transaction".into(),
            )
            .into()),
            Reading::Diff {
                target,
                range,
                last,
                writes,
                tx: None,
                named,
                given,
            } => {
                let (after, to) = match &range {
                    Some(range) => args::range(range)?,
                    None => (None, None),
                };
                self.diff(&Diffing {
                    target: &target,
                    after,
                    last,
                    to,
                    only_writes: writes || !given.layout.is_empty(),
                    abis: &named.abi,
                    layouts: &given.layout,
                })
            }
            Reading::Inspect { target, given } => self.inspect(&target, &given.layout),
            Reading::Why {
                target,
                function,
                args,
                last,
                named,
                given,
            } => self.why(&Asking {
                target: &target,
                function: function.as_deref(),
                args: &args,
                last,
                abis: &named.abi,
                layouts: &given.layout,
            }),
            Reading::Source {
                contract,
                file,
                abi,
                function,
                layout,
                lines,
                to,
            } => {
                let want = match (file, function) {
                    (Some(file), _) => SourceWant::File(file),
                    (_, Some(name)) => SourceWant::Function(name),
                    _ if abi => SourceWant::Abi,
                    _ if layout => SourceWant::Layout,
                    _ if to.is_some() => SourceWant::Whole,
                    _ => SourceWant::Files,
                };
                self.source(&contract, &want, lines, to.as_deref())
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
        let resolved = self.resolved.clone();
        let minted = self.client.mint(&self.session, chain, things, resolved);
        minted.map_err(|error| failed(error, self.globals.timeout))
    }

    fn query(
        &mut self,
        question: Question,
        at: BlockAt,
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
        // Waiting for a block is not answering.
        let usual = match &question {
            Question::Tail { wait_ms, .. } => TOLD + Duration::from_millis(*wait_ms),
            // Proofs are more to send and to check.
            Question::Call {
                proofs: Some(_), ..
            }
            | Question::Sim {
                proofs: Some(_), ..
            }
            | Question::Simulation {
                proofs: Some(_), ..
            } => PROVEN,
            Question::Show {
                history: Some(history),
                ..
            } if *history > USUAL_HISTORY => HISTORY,
            _ => TOLD,
        };
        // Nothing else asks about a simulation by its handle.
        let is_inspect = matches!(question, Question::Simulation { .. });
        let query = Query {
            session: self.session.clone(),
            node,
            ens: NodeChoice::new(Some(ChainId(MAINNET.chain_id)), None, of_mainnet).ok(),
            at,
            abis,
            project: project(),
            within_ms: self.left(Some(usual)).map(|it| it.as_millis() as u64),
            question,
        };
        let Reply::Told(answer) = self.send(&Request::Ask(Box::new(query)), Some(usual))? else {
            return Err(unexpected());
        };
        self.resolved.clone_from(&answer.resolved);
        Ok(Told {
            answer: *answer,
            is_recorded,
            writes: None,
            lists_writes: false,
            is_inspect,
            lines: None,
            saved: None,
        })
    }

    /// What an answer that a node gave is turned down for.
    fn refusal(&self, answer: &ethm_query::Answer) -> Option<Failure> {
        let strict = self.globals.strict;
        told::unanswered(answer).or_else(|| told::refusal(answer, strict?))
    }

    /// Prints an answer that a node gave, in the form asked for.
    fn tell(&mut self, told: &Told) -> Result<(), Reported> {
        let cap = (!self.globals.all).then_some(self.globals.most_chars());
        self.tell_within(told, cap)
    }

    /// Prints an answer in at most `cap` characters, or all of it.
    fn tell_within(&mut self, told: &Told, cap: Option<usize>) -> Result<(), Reported> {
        let answer = &told.answer;
        let refusal = self.refusal(answer);
        let extra = told::Extra {
            ago: told.ago(),
            writes: told.writes.as_ref(),
            lists_writes: told.lists_writes,
            is_inspect: told.is_inspect,
            form: Form {
                lines: told.lines,
                saved: told.saved.as_deref(),
            },
        };
        let lines = told::card(answer, extra, cap);
        let is_json = self.globals.json && self.kept.is_none();
        let things = match is_json {
            true => told::things(answer, extra),
            false => line::things(&lines),
        };
        let handles = self.mint(answer.chain, things.clone())?;
        let object = || told::object(answer, extra, refusal.as_ref(), &things, &handles);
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
        let at = self.globals.block.unwrap_or_default();
        let question = |proofs| Question::Call {
            asked: calls.clone(),
            proofs,
        };
        let proven = self.proven_first(self.if_asked(), abis, |it| {
            let chain = it.provable()?;
            let proofs = it.endpoints(chain)?;
            let proven = it.query(question(Some(proofs)), at, abis)?;
            it.tell(&proven)
        })?;
        let Some(note) = proven.note() else {
            return Ok(());
        };
        let mut told = self.query(question(None), at, abis)?;
        told.answer.trust.notes.extend(note);
        self.tell(&told)
    }

    // --- What would happen ---

    /// An override with the code of the file that it names. Hex stays as it is.
    fn with_code(&self, it: String) -> Result<String, Failure> {
        let Some((account, file)) = code_in_a_file(&it) else {
            return Ok(it);
        };
        let (account, file) = (account.to_owned(), PathBuf::from(file.trim()));
        self.within(move || {
            let code = bounded(&file)?;
            let code = String::from_utf8_lossy(&code);
            let digits = code.trim().trim_start_matches("0x");
            Ok(format!("code:{account}=0x{digits}"))
        })
    }

    fn sim(&mut self, asked: &SimAsked, writes: bool, abis: &[PathBuf]) -> Result<(), Reported> {
        if self.globals.delta {
            return Err(Failure::usage("`sim` compares nothing with a look before".into()).into());
        }
        let at = self.globals.block.unwrap_or_default();
        let cap = (!self.globals.all).then_some(self.globals.most_chars());
        let question = |proofs| Question::Sim {
            asked: asked.clone(),
            proofs,
        };
        self.simulate(self.if_asked(), &question, at, abis, writes, cap)
    }

    /// Runs it on proven state where that is asked for and can be had, and on
    /// what a node says otherwise.
    fn simulate(
        &mut self,
        proof: Proof,
        question: &dyn Fn(Option<Endpoints>) -> Question,
        at: BlockAt,
        abis: &[PathBuf],
        writes: bool,
        cap: Option<usize>,
    ) -> Result<(), Reported> {
        let proven = self.proven_first(proof, abis, |it| {
            let chain = it.provable()?;
            let proofs = it.endpoints(chain)?;
            let mut proven = it.query(question(Some(proofs)), at, abis)?;
            proven.lists_writes = writes;
            it.tell_within(&proven, cap)
        })?;
        let Some(note) = proven.note() else {
            return Ok(());
        };
        let mut told = self.query(question(None), at, abis)?;
        told.answer.trust.notes.extend(note);
        told.lists_writes = writes;
        self.tell_within(&told, cap)
    }

    fn logs(&mut self, asked: LogsAsked, abis: &[PathBuf]) -> Result<(), Reported> {
        if self.globals.delta {
            return Err(Failure::usage(
                "`logs` keeps no place: `ethm tail` has what is new since the last look".into(),
            )
            .into());
        }
        let at = self.globals.block.unwrap_or_default();
        let question = |proofs| Question::Logs {
            asked: asked.clone(),
            proofs,
        };
        let proven = self.proven_first(self.if_asked(), abis, |it| {
            let chain = it.provable()?;
            let proofs = it.endpoints(chain)?;
            let proven = it.query(question(Some(proofs)), at, abis)?;
            it.tell(&proven)
        })?;
        let Some(note) = proven.note() else {
            return Ok(());
        };
        let mut told = self.query(question(None), at, abis)?;
        told.answer.trust.notes.extend(note);
        self.tell(&told)
    }

    /// Whether only writes can be meant: `--delta` compares them, and so does
    /// the recording of a whole chain, which has nothing of what nodes tell.
    fn has_only_writes(&self) -> Result<bool, Failure> {
        if self.globals.delta {
            return Ok(true);
        }
        let node = self.node()?;
        let recorded = node.url().strip_prefix("fixture:");
        Ok(recorded.is_some_and(|it| Path::new(it).is_dir()))
    }

    /// How far a question that a node can answer has to be proven.
    fn if_asked(&self) -> Proof {
        if_asked(self.globals)
    }

    /// How far `inspect` proves what a handle names. Who does not insist hears
    /// what a node says where a chain has no proof.
    fn of_handle(&self) -> Proof {
        match self.globals.strict {
            Some(_) => Proof::Only,
            None => Proof::First,
        }
    }

    /// Answers with proof what is asked for so, and says what the told answer
    /// has to say in its place where a chain has none.
    ///
    /// A proof that is there and does not hold is no answer, and nothing that
    /// is only told goes in its place.
    fn proven_first(
        &mut self,
        proof: Proof,
        abis: &[PathBuf],
        prove: impl FnOnce(&mut Self) -> Result<(), Reported>,
    ) -> Result<Proven, Reported> {
        if proof == Proof::Only && !abis.is_empty() {
            return Err(Failure::usage(
                "--abi names what a node says, and what is proven is named by --layout".into(),
            )
            .into());
        }
        if proof == Proof::None {
            return Ok(Proven::NotAsked);
        }
        match prove(self) {
            // What cannot be proven is still answered, and it says so.
            Err(Reported::Before(failure))
                if proof == Proof::First && failure.code == "not_available" =>
            {
                Ok(Proven::Without(format!("not proven: {}", failure.message)))
            }
            ended => ended.map(|()| Proven::Answered),
        }
    }

    /// What the contracts of an answer wrote in its blocks, by their Change
    /// Lists. It comes over another line to the daemon, and an answer that is
    /// there does not wait long for it, and not at all for the beacon chain.
    ///
    /// The last block is named by its hash: a head that is at hand can be some
    /// blocks behind it.
    fn writes(&self, told: &mut Told) -> Option<Writes> {
        let chain = Chain::of(told.answer.chain)?;
        let account = |it: &ethm_query::Subject| Target::Account(it.account.address);
        let (last, count, verb) = match &told.answer.data {
            Data::Tail(it) if it.has_change_lists && !it.targets.is_empty() => {
                let count = it.blocks.count();
                let verb = Verb::Tail {
                    contracts: it.targets.iter().map(account).collect(),
                    from: None,
                    last: Some(count),
                    moves: false,
                    after: None,
                    wait_ms: 0,
                };
                (it.last.hash, count, verb)
            }
            Data::Diff(it) if it.has_change_lists => {
                let count = it.to.number - it.from.number;
                let verb = Verb::Diff {
                    contract: Target::Account(it.after.account.address),
                    after: None,
                    last: Some(count),
                };
                (it.to.hash, count, verb)
            }
            _ => return None,
        };
        // A longer range is a question of its own.
        if count == 0 || count > TAIL {
            return None;
        }
        let mut read = self.read_on(chain, verb, None, &[]).ok()?;
        read.question.block = BlockRef::Hash(last).into();
        read.is_beside = true;
        let within = self.left(Some(WRITES)).map(|it| it.min(WRITES));
        let until = within.map(|it| Instant::now() + it);
        let (home, build) = here().ok()?;
        let mut line = Client::connect(home, build, None, until).ok()?;
        match line.ask_within(&Request::Read(Box::new(read)), within) {
            Ok(Reply::Answer { answer, .. }) => Writes::of(answer),
            // What does not pass is not left out in silence.
            Ok(Reply::Failed(failed)) if failed.kind == FailedKind::Check => {
                let note = format!(
                    "its Change Lists did not pass their check: {}",
                    failed.message
                );
                told.answer.trust.notes.push(note);
                None
            }
            _ => None,
        }
    }

    fn show(&mut self, showing: &Showing<'_>) -> Result<(), Reported> {
        let (target, block, proof) = showing.checked(self.globals)?;
        let proven = self.proven_first(proof, showing.abis, |it| {
            it.show_proven(target.clone(), block, showing)
        })?;
        let Some(note) = proven.note() else {
            return Ok(());
        };
        let mut told = self.shown(showing)?;
        told.answer.trust.notes.extend(note);
        self.tell(&told)
    }

    /// What a node says of a target of `show`, before it is printed. None when
    /// it has to be proven: that is asked and printed in one.
    fn look_ahead(&mut self, reading: &Reading) -> Result<Option<Told>, Failure> {
        let Some(showing) = Showing::of(reading) else {
            return Ok(None);
        };
        match showing.checked(self.globals)? {
            (_, _, Proof::None) => self.shown(&showing).map(Some),
            _ => Ok(None),
        }
    }

    /// What a node says of it.
    fn shown(&mut self, showing: &Showing<'_>) -> Result<Told, Failure> {
        if let Some(ahead) = self.ahead.take() {
            return Ok(ahead);
        }
        let (target, block) = args::target(showing.target)?;
        let question = match target {
            Target::Block => Question::Block,
            _ => Question::Show {
                target: showing.target.into(),
                history: showing.history,
            },
        };
        let at = block.or(self.globals.block).unwrap_or_default();
        self.query(question, at, showing.abis)
    }

    fn wants_proof(&self) -> bool {
        self.if_asked() != Proof::None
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
        block: Option<BlockAt>,
        files: &[PathBuf],
    ) -> Result<Answer, Failure> {
        self.chain = self.provable()?;
        let read = self.read_on(self.chain, verb, block, files)?;
        match self.send(&Request::Read(Box::new(read)), None)? {
            Reply::Answer { answer, problem } => {
                self.problem = problem;
                self.resolved = answer.resolved();
                Ok(answer)
            }
            _ => Err(unexpected()),
        }
    }

    /// Where the parts of a proof come from.
    fn endpoints(&self, chain: Chain) -> Result<Endpoints, Failure> {
        let globals = self.globals;
        let rpc = endpoint(globals.rpc.as_ref(), "RPC", chain)
            .or_else(|| variable("ETH_RPC_URL"))
            .map(recording)
            .transpose()?;
        Ok(Endpoints {
            rpc,
            bal_rpc: endpoint(globals.bal_rpc.as_ref(), "BAL_RPC", chain),
            beacon: endpoint(globals.beacon.as_ref(), "BEACON", chain),
            checkpoint: globals.checkpoint,
        })
    }

    fn read_on(
        &self,
        chain: Chain,
        verb: Verb,
        block: Option<BlockAt>,
        files: &[PathBuf],
    ) -> Result<Read, Failure> {
        let globals = self.globals;
        if let (Some(_), Some(_)) = (block, globals.block) {
            return Err(twice());
        }
        Ok(Read {
            session: self.session.clone(),
            endpoints: self.endpoints(chain)?,
            registry: registry(globals)?,
            is_beside: false,
            question: proven::Question {
                chain,
                layouts: given(files)?,
                block: block.or(globals.block).unwrap_or_default(),
                delta: match (globals.delta, globals.full) {
                    (false, _) => Baseline::Ignore,
                    (true, false) => Baseline::Since,
                    (true, true) => Baseline::Reset,
                },
                verb,
            },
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
    /// only the error then: it may not look at `ok`. That is so for one chain
    /// among several too, and what it does not get has no handle.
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
        let is_whole = self.globals.all;
        let lines = || match is_whole {
            true => line::in_full(lines()),
            false => lines(),
        };
        let withheld = refusal.as_ref().filter(|it| it.withholds());
        if let Some(failure) = withheld.filter(|_| self.globals.json) {
            let object = json::error(failure);
            match &mut self.kept {
                None => emit(&json::line(&object)),
                Some(kept) => kept.object = object,
            }
        } else if self.kept.is_some() {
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
            self.print_json(answer(refusal.as_ref()), things())?;
        } else {
            let lines = with_note(lines(), self.head_note());
            self.print(&lines)?;
        }
        refusal.map_or(Ok(()), |failure| Err(Reported::After(failure)))
    }

    fn show_proven(
        &mut self,
        target: Target,
        block: Option<BlockAt>,
        showing: &Showing<'_>,
    ) -> Result<(), Reported> {
        let verb = Verb::Show {
            target,
            check_slots: showing.check_slots.to_vec(),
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
                    scope::refusal([&scope], None, strict),
                )
            }
        }
    }

    fn diff(&mut self, diffing: &Diffing<'_>) -> Result<(), Reported> {
        let (contract, block) = args::target(diffing.target)?;
        if block.is_some() || matches!(contract, Target::Block | Target::Transaction(_)) {
            return Err(Failure::usage(
                "`diff` compares a contract at two blocks; `ethm show <block> --writes` has what one block wrote".into(),
            )
            .into());
        }
        if diffing.to.is_some() && self.globals.block.is_some() {
            return Err(twice().into());
        }
        let proof = match diffing.only_writes || self.has_only_writes()? {
            true => Proof::Only,
            false => self.if_asked(),
        };
        let proven =
            self.proven_first(proof, diffing.abis, |it| it.diff_proven(contract, diffing))?;
        let Some(note) = proven.note() else {
            return Ok(());
        };
        let asked = DiffAsked {
            target: diffing.target.into(),
            after: diffing.after,
            last: diffing.last,
            to: diffing.to,
        };
        let at = self.globals.block.unwrap_or_default();
        let mut told = self.query(Question::Diff(asked), at, diffing.abis)?;
        told.answer.trust.notes.extend(note);
        told.writes = self.writes(&mut told);
        self.tell(&told)
    }

    fn diff_proven(&mut self, contract: Target, diffing: &Diffing<'_>) -> Result<(), Reported> {
        let verb = Verb::Diff {
            contract,
            after: diffing.after,
            last: count(diffing.last)?,
        };
        let Answer::Diff(range) = self.prove(verb, diffing.to, diffing.layouts)? else {
            return Err(unexpected().into());
        };
        let (chain, limits) = (self.chain, self.limits());
        let scope = Scope::range(chain, &range);
        let refusal = scope::refusal([&scope], range.name.as_deref(), self.globals.strict);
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
        if matches!(&target, Target::Handle(handle) if handle.starts_with("@e")) {
            return self.inspect_event(text);
        }
        if matches!(&target, Target::Handle(handle) if handle.starts_with("@s")) {
            let cap = self.limits_of_whole().cap;
            let question = |proofs| Question::Simulation {
                handle: text.into(),
                proofs,
            };
            let at = BlockAt::default();
            return self.simulate(self.of_handle(), &question, at, &[], true, cap);
        }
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
                history: None,
                writes: true,
                check_slots: &[],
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

    /// An event is in a receipt, and that is held against the header of its
    /// block. Who does not insist on that hears what the node says where a
    /// chain has no proof.
    fn inspect_event(&mut self, handle: &str) -> Result<(), Reported> {
        let cap = self.limits_of_whole().cap;
        let question = |proofs| Question::Event {
            handle: handle.into(),
            proofs,
        };
        let proven = self.proven_first(self.of_handle(), &[], |it| {
            let chain = it.provable()?;
            let proofs = it.endpoints(chain)?;
            let proven = it.query(question(Some(proofs)), BlockAt::default(), &[])?;
            it.tell_within(&proven, cap)
        })?;
        let Some(note) = proven.note() else {
            return Ok(());
        };
        let mut told = self.query(question(None), BlockAt::default(), &[])?;
        told.answer.trust.notes.extend(note);
        self.tell_within(&told, cap)
    }

    /// The source of the code that a contract runs. Which code that is can be
    /// proven, and the source of it is somebody's claim either way.
    fn source(
        &mut self,
        contract: &str,
        want: &SourceWant,
        lines: Option<(usize, usize)>,
        to: Option<&Path>,
    ) -> Result<(), Reported> {
        let (target, block) = args::target(contract)?;
        if block.is_some() {
            return Err(
                Failure::usage("`source` takes a contract, and --block a block".into()).into(),
            );
        }
        if self.globals.delta && to.is_some() {
            return Err(Failure::usage(
                "--to writes all of a source, and --delta leaves out what you have".into(),
            )
            .into());
        }
        let proof = match self.has_only_writes()? {
            true => Proof::Only,
            false => self.if_asked(),
        };
        let directory = to.map(|it| it.display().to_string());
        let form = Form {
            lines,
            saved: directory.as_deref(),
        };
        let proven = self.proven_first(proof, &[], |it| {
            let verb = Verb::Source {
                contract: target,
                want: want.clone(),
            };
            let Answer::Source(mut found) = it.prove(verb, None, &[])? else {
                return Err(unexpected().into());
            };
            let refusal = scope::source_refusal(&found, it.globals.strict);
            let form = saved(&mut found.part, form, to, refusal.as_ref())?;
            let (chain, cap) = (it.chain, it.limits().cap);
            it.finish(
                || cards::source(chain, &found, cap, form),
                |refusal| json::source(chain, &found, form, refusal),
                Vec::new,
                refusal,
            )
        })?;
        let Some(note) = proven.note() else {
            return Ok(());
        };
        let question = Question::Source {
            contract: contract.into(),
            want: want.clone(),
        };
        let at = self.globals.block.unwrap_or_default();
        let mut told = self.query(question, at, &[])?;
        told.answer.trust.notes.extend(note);
        let refusal = self.refusal(&told.answer);
        if let Data::Source(found) = &mut told.answer.data {
            let form = saved(&mut found.part, form, to, refusal.as_ref())?;
            told.saved = form.saved.map(str::to_owned);
        }
        told.lines = lines;
        self.tell(&told)
    }

    /// Which of the two paths says why. Only Change Lists have the writes that
    /// moved something, so they are asked first where a chain has them.
    fn why(&mut self, asking: &Asking<'_>) -> Result<(), Reported> {
        let target = asking.target;
        let (what, _) = args::target(target)?;
        let is_handle = |of: &str| matches!(&what, Target::Handle(it) if it.starts_with(of));
        let at = self.globals.block.unwrap_or_default();
        // A recorded chain has only what is proven, and the proven path says
        // what it takes in place of a transaction.
        let is_transaction = matches!(what, Target::Transaction(_)) || is_handle("@tx");
        let asked = if is_transaction && !self.has_only_writes()? {
            if asking.function.is_some() || asking.last.is_some() {
                return Err(Failure::usage(
                    "why a transaction reverted takes nothing but the transaction".into(),
                )
                .into());
            }
            WhyAsked::Transaction(target.into())
        } else {
            let is_view = is_handle("@v") || asking.function.is_some();
            let only_proven = !is_view || !asking.layouts.is_empty() || self.has_only_writes()?;
            let proof = match only_proven {
                true => Proof::Only,
                false if asking.last.is_some() && !self.wants_proof() => Proof::None,
                false if self.wants_proof() || self.has_change_lists() => Proof::First,
                false => Proof::None,
            };
            if asking.last.is_some() && proof != Proof::None {
                return Err(Failure::usage(
                    "--last is for what a node says: what is proven is of one block, which --block names".into(),
                )
                .into());
            }
            let proven = self.proven_first(proof, asking.abis, |it| {
                it.why_proven(target, asking.function, asking.args, asking.layouts)
            })?;
            let Some(note) = proven.note() else {
                return Ok(());
            };
            let asked = WhyAsked::View {
                call: CallText {
                    target: target.into(),
                    function: asking.function.map(|signature| Function {
                        signature: signature.into(),
                        args: asking.args.to_vec(),
                    }),
                },
                blocks: BlocksAsked {
                    last: asking.last,
                    ..BlocksAsked::default()
                },
            };
            let mut told = self.query(Question::Why(asked), at, asking.abis)?;
            told.answer.trust.notes.extend(note);
            return self.tell(&told);
        };
        let mut told = self.query(Question::Why(asked), at, asking.abis)?;
        if self.wants_proof() {
            let note = "not proven: a transaction is replayed on what the node says";
            told.answer.trust.notes.push(note.into());
        }
        self.tell(&told)
    }

    /// Whether the blocks of the chain have Change Lists by now.
    fn has_change_lists(&mut self) -> bool {
        let Ok(chain) = self.provable() else {
            return false;
        };
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let fork = ChainId::from(chain).profile().fork_time;
        now.is_ok_and(|now| fork.is_some_and(|fork| fork <= now.as_secs()))
    }

    fn why_proven(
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
            Answer::Written(written) => {
                let room = Room::of(self.limits().cap);
                self.finish(
                    || why::written(chain, &written, room),
                    |refusal| json::written(chain, &written, refusal),
                    || {
                        let by = written.by.as_ref();
                        let mut things = vec![Thing::Account(written.fact.account)];
                        things.extend(by.map(|by| Thing::Transaction(by.hash)));
                        things.push(Thing::Write(written.fact.clone()));
                        things
                    },
                    scope::written_refusal(&written, strict),
                )
            }
            _ => Err(unexpected().into()),
        }
    }

    fn tail(&mut self, tailing: &Tailing<'_>) -> Result<(), Reported> {
        if tailing.follow && self.globals.timeout.is_some() {
            return Err(Failure::usage("--follow never ends, so not --timeout".into()).into());
        }
        if tailing.follow && (self.globals.block.is_some() || tailing.blocks.to.is_some()) {
            return Err(Failure::usage(
                "--follow has no last block, so not --to and not --block".into(),
            )
            .into());
        }
        if tailing.blocks.to.is_some() && self.globals.block.is_some() {
            return Err(twice().into());
        }
        let proof = match tailing.only_writes || self.has_only_writes()? {
            true => Proof::Only,
            false => self.if_asked(),
        };
        let proven = self.proven_first(proof, tailing.abis, |it| it.tail_proven(tailing))?;
        let Some(note) = proven.note() else {
            return Ok(());
        };
        let question = |since: Option<Pinned>, wait: Duration| Question::Tail {
            asked: TailAsked {
                targets: tailing.contracts.to_vec(),
                blocks: match since {
                    Some(_) => BlocksAsked::default(),
                    None => tailing.blocks,
                },
                since,
            },
            wait_ms: wait.as_millis() as u64,
        };
        let at = self.globals.block.unwrap_or_default();
        let mut told = self.query(question(None, Duration::ZERO), at, tailing.abis)?;
        loop {
            let Data::Tail(card) = &told.answer.data else {
                return Err(unexpected().into());
            };
            let last = card.last;
            told.answer.trust.notes.extend(note.clone());
            told.writes = self.writes(&mut told);
            self.tell(&told)?;
            if !tailing.follow {
                return Ok(());
            }
            // After the first look, one that found no new block says nothing.
            told = self.again(|it| {
                let next = it.query(question(Some(last), FOLLOW), at, tailing.abis)?;
                let is_new = matches!(&next.answer.data, Data::Tail(it) if it.blocks.count() > 0 || it.is_reorg);
                Ok(is_new.then_some(next))
            })?;
        }
    }

    /// Asks until there is something to print. A node that is down for a moment
    /// is no reason to stop watching. What does not verify is.
    fn again<T>(
        &mut self,
        mut ask: impl FnMut(&mut Self) -> Result<Option<T>, Failure>,
    ) -> Result<T, Reported> {
        let mut failures = 0;
        loop {
            match ask(self) {
                Ok(Some(found)) => return Ok(found),
                Ok(None) => failures = 0,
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
        }
    }

    fn tail_proven(&mut self, tailing: &Tailing<'_>) -> Result<(), Reported> {
        let contracts: Vec<Target> = tailing
            .contracts
            .iter()
            .map(|contract| match args::target(contract)? {
                (target, None) => Ok(target),
                _ => Err(Failure::usage(
                    "`tail` takes contracts, and --from the first block".into(),
                )),
            })
            .collect::<Result<_, _>>()?;
        let last = count(tailing.blocks.last)?;
        let question = |after: Option<Cursor>, wait: Duration| Verb::Tail {
            contracts: contracts.clone(),
            from: tailing.blocks.from.filter(|_| after.is_none()),
            last: last.filter(|_| after.is_none()),
            moves: true,
            after,
            wait_ms: wait.as_millis() as u64,
        };
        let (only, files) = (tailing.only, tailing.layouts);
        let first = self.prove(question(None, Duration::ZERO), tailing.blocks.to, files)?;
        let Answer::Tail(first) = first else {
            return Err(unexpected().into());
        };
        if !tailing.follow {
            return self.tail_once(*first, only);
        }
        let mut tail = first;
        self.say_problem(None);
        loop {
            // The first look always says where it starts. After it, a look
            // that found nothing says nothing.
            for one in block_by_block(&tail) {
                // Checked first: a program gets no line of a block whose
                // layout is shown wrong.
                let refusal = self.refusal_of_tail(&one);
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
            tail = self.again(|it| {
                let before = it.problem.clone();
                let next = it.prove(question(Some(after), FOLLOW), None, files);
                it.say_problem(before.as_deref());
                match next? {
                    Answer::Tail(next) if next.blocks.is_empty() && next.reorg.is_none() => {
                        Ok(None)
                    }
                    Answer::Tail(next) => Ok(Some(next)),
                    _ => Err(unexpected()),
                }
            })?;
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

    fn refusal_of_tail(&self, tail: &Tail) -> Option<Failure> {
        let blocks = tail.blocks.iter();
        let scopes: Vec<Scope> = blocks
            .map(|block| Scope::tail(self.chain, block, tail))
            .collect();
        let name = tail.resolved.first().map(|it| it.name.as_str());
        scope::refusal(&scopes, name, self.globals.strict)
    }

    fn tail_once(&mut self, tail: Tail, only: Option<Class>) -> Result<(), Reported> {
        let chain = self.chain;
        let refusal = self.refusal_of_tail(&tail);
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
    /// How many of the last transactions of a wallet.
    history: Option<usize>,
    writes: bool,
    check_slots: &'a [(U256, String)],
    layouts: &'a [PathBuf],
    abis: &'a [PathBuf],
    /// Whether nothing is left out when nobody says how long it may be.
    is_whole: bool,
}

/// How far a question that a node can answer has to be proven.
fn if_asked(globals: &Globals) -> Proof {
    match globals.verify || globals.strict.is_some() {
        true => Proof::First,
        false => Proof::None,
    }
}

impl<'a> Showing<'a> {
    fn of(reading: &'a Reading) -> Option<Self> {
        let Reading::Show {
            target,
            history,
            writes,
            check_slot,
            named,
            given,
        } = reading
        else {
            return None;
        };
        Some(Self {
            target,
            history: *history,
            writes: *writes,
            check_slots: check_slot,
            layouts: &given.layout,
            abis: &named.abi,
            is_whole: false,
        })
    }

    /// The target, the block that is named with it and how far it has to be
    /// proven, when the parts of the question go together. Nobody is asked for
    /// that, so a question that is wrong costs nothing.
    fn checked(&self, globals: &Globals) -> Result<(Target, Option<BlockAt>, Proof), Failure> {
        let (target, block) = args::target(self.target)?;
        if block.is_some() && globals.block.is_some() {
            return Err(twice());
        }
        let is_no_contract = matches!(&target, Target::Block | Target::Transaction(_));
        if is_no_contract && !self.check_slots.is_empty() {
            return Err(Failure::usage(
                "a slot can only be checked on a contract".into(),
            ));
        }
        let is_write = matches!(&target, Target::Handle(handle) if handle.starts_with("@w"));
        let only_proven =
            is_write || self.writes || !self.check_slots.is_empty() || !self.layouts.is_empty();
        let proof = match only_proven {
            true => Proof::Only,
            false => if_asked(globals),
        };
        if self.history.is_some() && proof != Proof::None {
            return Err(Failure::usage(
                "--history is what a node says, and nothing of it can be proven".into(),
            ));
        }
        if globals.delta && proof == Proof::None {
            return Err(Failure::usage(
                "--delta is for what is proven: `ethm inspect <contract> --delta`, or `ethm show <block> --writes --delta`".into(),
            ));
        }
        Ok((target, block, proof))
    }
}

/// What `diff` was asked for.
struct Diffing<'a> {
    target: &'a str,
    after: Option<BlockAt>,
    last: Option<Last>,
    to: Option<BlockAt>,
    only_writes: bool,
    abis: &'a [PathBuf],
    layouts: &'a [PathBuf],
}

/// What `tail` was asked for.
struct Tailing<'a> {
    contracts: &'a [String],
    blocks: BlocksAsked,
    only_writes: bool,
    only: Option<Class>,
    follow: bool,
    abis: &'a [PathBuf],
    layouts: &'a [PathBuf],
}

/// How far a question has to be proven.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Proof {
    /// Not at all: a node answers it.
    None,
    /// Where there is a proof. A node answers it where there is none.
    First,
    /// There is no other answer.
    Only,
}

/// What became of a question on the proven path.
enum Proven {
    /// Nobody asked for proof.
    NotAsked,
    /// It is answered there.
    Answered,
    /// There is no proof, and this says why.
    Without(String),
}

impl Proven {
    /// What the told answer has to say of it. None when it is answered.
    fn note(self) -> Option<Option<String>> {
        match self {
            Self::NotAsked => Some(None),
            Self::Without(why) => Some(Some(why)),
            Self::Answered => None,
        }
    }
}

/// The number of blocks to read with proof.
fn count(last: Option<Last>) -> Result<Option<u64>, Failure> {
    match last {
        None => Ok(None),
        Some(Last::Blocks(count)) => Ok(Some(count)),
        Some(Last::Seconds(_)) => Err(Failure::usage(
            "--last takes a number of blocks where writes are proven, and not a time".into(),
        )),
    }
}

/// What `why` was asked.
struct Asking<'a> {
    target: &'a str,
    function: Option<&'a str>,
    args: &'a [String],
    last: Option<Last>,
    abis: &'a [PathBuf],
    layouts: &'a [PathBuf],
}

/// An answer that a node gave.
struct Told {
    answer: ethm_query::Answer,
    is_recorded: bool,
    /// What the other path says was written meanwhile.
    writes: Option<Writes>,
    /// Whether each write of a simulation is listed.
    lists_writes: bool,
    /// Whether it is what `inspect` was asked for.
    is_inspect: bool,
    /// The lines of a file that were asked for.
    lines: Option<(usize, usize)>,
    /// The directory that a source was written to.
    saved: Option<String>,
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

/// The account and the file of an override that takes code from a file. An
/// MCP call may not have one.
pub(crate) fn code_in_a_file(it: &str) -> Option<(&str, &str)> {
    let parts = it.strip_prefix("code:")?.split_once('=');
    parts.filter(|(_, code)| !code.trim().starts_with("0x"))
}
