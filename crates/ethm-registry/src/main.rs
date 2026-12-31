//! `ethm-registry`: the jobs that make a registry and keep it true.
//!
//! It is a program of its own. Someone who reads a chain with `ethm` needs
//! none of it, and it writes only into the directory it is given.

#![forbid(unsafe_code)]

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::{Address, B256, Bytes};
use clap::{Args, Parser, Subcommand};
use ethm_core::{BlockInput, Prestate};
use ethm_eip8317::Layout;
use ethm_registry::{
    Archive, ArchiveError, Archived, CHECKED, ChooseError, Compared, Gate, Given, Going,
    IngestError, Ingested, Judged, Layouts, LocalTree, NameCheck, Pinned, ProbeFailed, Probed,
    Proposal, Reason, RecordedTraces, Registry, RegistryError, Round, Row, Said, Tier, TraceNode,
    TraceSource, check_names, collect_hints, compare, ingest_answers, ingest_export, note_names,
    plan, probe, score, score_alone, seal, verify, worklist,
};
use ethm_state::{
    BlockId, Endpoints, Network, OpenError, RecordedBlock, State, StateBackend, StateError,
    StatePoint, Store,
};
use ethm_views::{ProbeError, ViewError};

/// How often a running archive looks for a new block.
const SLOT: Duration = Duration::from_secs(12);
/// How long an archive that works says nothing, in time and in blocks.
const QUIET: Duration = Duration::from_secs(5);
const QUIET_BLOCKS: usize = 32;
/// What reads a block from long ago. Many nodes that keep all state do not
/// answer `eth_getBlockAccessList`, so it can take two.
const ARCHIVE_NODE: &str = "a job on old blocks takes a node that keeps all state, and one that \
                            still has their Change Lists: --rpc <archive-node> --bal-rpc <bal-node>";
/// Contracts printed of the list of those with the most unnamed writes.
const WORST: usize = 10;
/// Characters printed of one piece of text that is not of this program.
const SHOWN: usize = 400;

/// Makes a registry of layouts, hints and blocks that any static web server
/// can hand out.
#[derive(Parser)]
#[command(
    name = "ethm-registry",
    version,
    after_help = "Exit codes: 0 success, 1 a bug, 2 usage, 4 a check failed (a block, a snapshot, or two archives that differ), 5 not available."
)]
struct Cli {
    /// The directory of the registry.
    #[arg(long, global = true, value_name = "DIR", default_value = "registry")]
    tree: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Turn verified source into layouts.
    Ingest {
        /// A copy of Sourcify's Parquet export: a folder for each table.
        #[arg(long, value_name = "DIR", required_unless_present = "answers")]
        export: Option<PathBuf>,
        /// A folder of answers of Sourcify's API, `<code hash>.json` each.
        #[arg(long, value_name = "DIR")]
        answers: Option<PathBuf>,
    },
    /// Make partial layouts from the public getters of contracts.
    Probe {
        #[command(flatten)]
        node: Node,
        /// A contract to probe. Repeatable.
        #[arg(long, value_name = "ADDRESS")]
        contract: Vec<Address>,
        /// A file with `probes`: contracts, each with the calls to try.
        #[arg(long, value_name = "FILE", conflicts_with = "contract")]
        plan: Option<PathBuf>,
        /// Probe the contracts with the most unnamed writes in the scores of
        /// the tree.
        #[arg(long, value_name = "N", conflicts_with_all = ["contract", "plan"])]
        worst: Option<usize>,
        /// More signatures to try, such as `balanceOf(address)(uint256)`,
        /// one on a line.
        #[arg(long, value_name = "FILE")]
        signatures: Option<PathBuf>,
        /// The block to read at. The newest one without it.
        #[arg(long, value_name = "BLOCK")]
        block: Option<u64>,
    },
    /// Keep every block's Change List before nodes drop it.
    Archive {
        #[command(flatten)]
        node: Node,
        /// A node to ask for a Change List the one before does not have or
        /// serves wrong. Repeatable.
        #[arg(long, value_name = "URL")]
        fallback_bal_rpc: Vec<String>,
        /// The first block to have. Without it, the first there is.
        #[arg(long, value_name = "BLOCK")]
        from: Option<u64>,
        /// The last block to have.
        #[arg(long, value_name = "BLOCK")]
        to: Option<u64>,
        /// Fill what is missing and stop.
        #[arg(long)]
        once: bool,
    },
    /// Run transactions again for the keys of writes nothing else places.
    ///
    /// The node only says what was hashed. Each hash is made again here, and
    /// one that is not the slot is dropped.
    CollectHints {
        #[command(flatten)]
        node: Node,
        /// The node that answers `debug_traceTransaction`, when not the one
        /// of --rpc. `fixture:<directory>` is one with recorded `traces`.
        #[arg(long, value_name = "URL")]
        trace_rpc: Option<String>,
        /// A block. Repeatable. The newest one without any.
        #[arg(long, value_name = "BLOCK")]
        block: Vec<u64>,
        /// A recorded block. Repeatable.
        #[arg(long, value_name = "FILE", conflicts_with = "block")]
        block_file: Vec<PathBuf>,
    },
    /// Test a layout nobody compiled on real writes, and add it with the
    /// grade `tested` when it passes.
    ///
    /// It exits with 4 and every reason when it does not. A layout passes
    /// when nothing is against it and at least one of its values explains 20
    /// writes in 5 blocks that could have shown it wrong.
    Gate {
        #[command(flatten)]
        node: Node,
        /// The Layout File.
        #[arg(long, value_name = "FILE")]
        layout: PathBuf,
        /// The evidence that came with it. Only what is against the layout is
        /// taken from it.
        #[arg(long, value_name = "FILE")]
        envelope: Option<PathBuf>,
        /// A contract that runs the code. Repeatable. Without any, each one
        /// the blocks wrote to is looked at, which takes more requests.
        #[arg(long, value_name = "ADDRESS", conflicts_with = "block_file")]
        contract: Vec<Address>,
        /// The first block.
        #[arg(long, value_name = "BLOCK", requires = "to")]
        from: Option<u64>,
        /// The last block.
        #[arg(long, value_name = "BLOCK", requires = "from")]
        to: Option<u64>,
        /// A block. Repeatable.
        #[arg(long, value_name = "BLOCK", conflicts_with = "from")]
        block: Vec<u64>,
        /// A recorded block, read with no node: no getter is asked then, and
        /// nobody says that the block is on the chain. Repeatable.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["block", "from"], requires = "codes")]
        block_file: Vec<PathBuf>,
        /// The code each account runs, for recorded blocks: `{address: code}`.
        #[arg(long, value_name = "FILE", requires = "block_file")]
        codes: Option<PathBuf>,
        /// More signatures of getters to ask, one on a line.
        #[arg(long, value_name = "FILE")]
        signatures: Option<PathBuf>,
        /// Only say whether it passes, and write nothing.
        #[arg(long)]
        check: bool,
    },
    /// Hold the names in layouts against the getters of contracts.
    ///
    /// It exits with 4 when one of them returns another slot. That is written
    /// into the evidence of the tree's layout, whose entry loses its grade.
    CheckNames {
        #[command(flatten)]
        node: Node,
        /// A contract. Repeatable.
        #[arg(long, value_name = "ADDRESS")]
        contract: Vec<Address>,
        /// A file with `probes`: contracts, each with the calls to try.
        #[arg(long, value_name = "FILE", conflicts_with = "contract")]
        plan: Option<PathBuf>,
        /// A Layout File to check instead of those in the tree.
        #[arg(long, value_name = "FILE")]
        layout: Option<PathBuf>,
        /// More signatures of getters to ask, one on a line.
        #[arg(long, value_name = "FILE")]
        signatures: Option<PathBuf>,
        /// The block to read at. The newest one without it.
        #[arg(long, value_name = "BLOCK")]
        block: Option<u64>,
    },
    /// Hold this archive against another one, block by block.
    Compare {
        /// The other registry.
        other: PathBuf,
        /// The network.
        #[arg(long, default_value = "mainnet")]
        network: Network,
        /// The first block.
        #[arg(long, value_name = "BLOCK")]
        from: Option<u64>,
        /// The last block.
        #[arg(long, value_name = "BLOCK")]
        to: Option<u64>,
    },
    /// Count how much of a block can be read, with the newest snapshot.
    Score {
        #[command(flatten)]
        node: Node,
        /// A block. Repeatable. The newest one without any.
        #[arg(long, value_name = "BLOCK")]
        block: Vec<u64>,
        /// A recorded block, read with no node: what names its accounts is
        /// then not known. Repeatable.
        #[arg(long, value_name = "FILE", conflicts_with = "block")]
        block_file: Vec<PathBuf>,
        /// The code of accounts, for recorded blocks: `{address: code}`.
        #[arg(long, value_name = "FILE", requires = "block_file")]
        codes: Option<PathBuf>,
        /// Keep each row in the tree.
        #[arg(long)]
        keep: bool,
        /// Print the rows as JSON, one on a line.
        #[arg(long)]
        json: bool,
    },
    /// Fix what the registry has now under one hash, and make that the one
    /// readers get.
    Snapshot {
        /// Make none. Check the tree against the newest one, with no network.
        #[arg(long)]
        verify: bool,
        /// Check it against this one.
        #[arg(long, value_name = "NUMBER", requires = "verify")]
        number: Option<u64>,
    },
}

/// Where a job reads its network.
#[derive(Args)]
struct Node {
    /// The network.
    #[arg(long, default_value = "mainnet")]
    network: Network,
    /// The JSON-RPC node, or `fixture:<directory>` for a recorded chain.
    #[arg(long, value_name = "URL")]
    rpc: Option<String>,
    /// Another node for Change Lists.
    #[arg(long, value_name = "URL")]
    bal_rpc: Option<String>,
    /// The beacon node for the light client, or `none` to trust no header.
    #[arg(long, value_name = "URL")]
    beacon: Option<String>,
    /// The beacon block root to start the light client from.
    #[arg(long, value_name = "ROOT")]
    checkpoint: Option<B256>,
}

impl Node {
    fn endpoints(&self) -> Endpoints {
        Endpoints {
            rpc: self.rpc.clone(),
            bal_rpc: self.bal_rpc.clone(),
            beacon: self.beacon.clone(),
            checkpoint: self.checkpoint,
        }
    }

    /// Where served bytes are kept, apart from those of `ethm`.
    fn cache(&self) -> Result<PathBuf, Failure> {
        let set = |name: &str| env::var_os(name).filter(|dir| !dir.is_empty());
        let dir = match (set("ETHM_HOME"), set("XDG_CACHE_HOME"), env::home_dir()) {
            (Some(home), ..) => PathBuf::from(home).join("jobs"),
            (None, Some(cache), _) => PathBuf::from(cache).join("ethm-registry"),
            (None, None, Some(user)) => user.join(".cache/ethm-registry"),
            (None, None, None) => {
                return Err(Failure::usage("no home directory: set ETHM_HOME"));
            }
        };
        Ok(dir.join(self.network.name()))
    }

    /// Who runs a transaction again: the node at `other`, or this one.
    fn traces(&self, other: Option<&str>) -> Result<Box<dyn TraceSource>, Failure> {
        let given = other.or(self.rpc.as_deref());
        let url = given.unwrap_or(self.network.config().rpc_url);
        if let Some(dir) = url.strip_prefix("fixture:") {
            return Ok(Box::new(RecordedTraces::new(dir)));
        }
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(OpenError::Url.into());
        }
        Ok(Box::new(TraceNode::new(url)))
    }

    /// The network with the blocks of a snapshot in front of the node. A
    /// block that is not in it comes from the node each time, so an earlier
    /// run decides nothing.
    fn state(&self, snapshot: Option<&Arc<Pinned>>) -> Result<State, Failure> {
        let cache = self.cache()?;
        let parts = self.endpoints().parts(self.network, &cache)?;
        let backend: Arc<dyn StateBackend> = match snapshot {
            Some(snapshot) => {
                Arc::new(Archived::new(snapshot.clone(), self.network, parts.backend))
            }
            None => parts.backend,
        };
        Ok(State::new(
            self.network,
            backend,
            parts.trust,
            parts.sources,
            Store::new(&cache).without_blocks(),
        ))
    }
}

/// What went wrong, and the exit code for it.
struct Failure {
    code: u8,
    message: String,
    /// What to do about it, when there is something.
    hint: Option<String>,
}

impl Failure {
    fn usage(message: impl ToString) -> Self {
        Self {
            code: 2,
            message: message.to_string(),
            hint: None,
        }
    }

    fn check(message: impl ToString) -> Self {
        Self {
            code: 4,
            message: message.to_string(),
            hint: None,
        }
    }

    fn missing(message: impl ToString) -> Self {
        Self {
            code: 5,
            message: message.to_string(),
            hint: None,
        }
    }

    fn either(missing: bool, message: impl ToString) -> Self {
        if missing {
            Self::missing(message)
        } else {
            Self::check(message)
        }
    }

    fn hint(self, hint: impl Into<String>) -> Self {
        Self {
            hint: Some(hint.into()),
            ..self
        }
    }
}

impl From<StateError> for Failure {
    fn from(error: StateError) -> Self {
        let is_too_old = error.is_too_old();
        let failure = Self::either(error.is_missing(), error);
        if is_too_old {
            failure.hint(ARCHIVE_NODE)
        } else {
            failure
        }
    }
}

impl From<RegistryError> for Failure {
    fn from(error: RegistryError) -> Self {
        Self::either(error.is_missing(), error)
    }
}

impl From<ArchiveError> for Failure {
    fn from(error: ArchiveError) -> Self {
        match error {
            ArchiveError::State(error) => error.into(),
            ArchiveError::Registry(error) => error.into(),
        }
    }
}

impl From<ChooseError> for Failure {
    fn from(error: ChooseError) -> Self {
        match error {
            ChooseError::State(error) => error.into(),
            ChooseError::Registry(error) => error.into(),
            ChooseError::Given(_) => Self::usage(error),
        }
    }
}

impl From<IngestError> for Failure {
    fn from(error: IngestError) -> Self {
        match error {
            IngestError::Registry(error) => error.into(),
            IngestError::Read { .. } => Self::missing(error),
        }
    }
}

impl From<ProbeFailed> for Failure {
    fn from(error: ProbeFailed) -> Self {
        match error {
            ProbeFailed::State(error) => error.into(),
            ProbeFailed::Registry(error) => error.into(),
            ProbeFailed::Call(_) | ProbeFailed::Plan(_) => Self::usage(error),
            ProbeFailed::View(error) | ProbeFailed::Probe(ProbeError::View(error)) => match error {
                ViewError::State(error) => error.into(),
                ViewError::Code { .. } => Self::check(error),
                ViewError::Evm(_) => Self::missing(error),
            },
            ProbeFailed::Probe(ProbeError::Unbound) => Self::missing(error),
            ProbeFailed::Probe(ProbeError::Layout(_)) => Self {
                code: 1,
                message: error.to_string(),
                hint: None,
            },
        }
    }
}

impl From<OpenError> for Failure {
    fn from(error: OpenError) -> Self {
        match error {
            OpenError::Url => Self::usage(error),
            OpenError::Recording(_) => Self::missing(error),
        }
    }
}

fn read(file: &Path) -> Result<Vec<u8>, Failure> {
    fs::read(file).map_err(|error| Failure::missing(format!("{}: {error}", file.display())))
}

/// A recorded block, before its checks.
fn block_in(file: &Path) -> Result<RecordedBlock, Failure> {
    RecordedBlock::read(&read(file)?)
        .map_err(|error| Failure::usage(format!("{}: {error}", file.display())))
}

fn main() -> ExitCode {
    let Cli { tree: dir, command } = Cli::parse();
    match run(&dir, command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("error: {}", escaped(&failure.message));
            if let Some(hint) = failure.hint {
                eprintln!("hint: {hint}");
            }
            ExitCode::from(failure.code)
        }
    }
}

fn run(dir: &Path, command: Command) -> Result<(), Failure> {
    let tree = LocalTree::new(dir);
    match command {
        Command::Ingest { export, answers } => {
            if let Some(from) = export {
                ingested(&ingest_export(&from, &tree)?);
            }
            if let Some(from) = answers {
                ingested(&ingest_answers(&from, &tree)?);
            }
            Ok(())
        }
        Command::Probe {
            node,
            contract,
            plan: file,
            worst,
            signatures,
            block,
        } => {
            let contracts = match (file, worst) {
                (Some(file), _) => plan(&read(&file)?)?,
                (None, Some(count)) => {
                    let rows = Row::kept(&tree, node.network)?;
                    if rows.is_empty() {
                        return Err(Failure::missing(format!(
                            "no scores of {}: `score --keep` makes them",
                            node.network
                        )));
                    }
                    let worst = worklist(&rows).into_iter().take(count);
                    worst.map(|dark| (dark.account, Vec::new())).collect()
                }
                (None, None) => contract.into_iter().map(|one| (one, Vec::new())).collect(),
            };
            if contracts.is_empty() {
                return Err(Failure::usage(
                    "nothing to probe: give --contract, --plan or --worst",
                ));
            }
            let more = signatures_in(signatures.as_deref())?;
            let state = node.state(pinned(dir)?.as_ref())?;
            let rules = tree.rules()?;
            let header = state.find(block.map_or(BlockId::Latest, BlockId::Number))?;
            println!("{} at block {}", node.network, header.number());
            // What one contract lacks says nothing about the next one.
            let mut failed = 0;
            for (contract, calls) in contracts {
                match probe(&state, &header, contract, &calls, &more, &rules, &tree) {
                    Ok(done) => probed(contract, &done),
                    Err(error) => {
                        let failure = Failure::from(error);
                        if failure.code != 5 {
                            return Err(failure);
                        }
                        println!("{contract}  not probed: {}", escaped(&failure.message));
                        failed += 1;
                    }
                }
            }
            match failed {
                0 => Ok(()),
                count => Err(Failure::missing(format!(
                    "{count} contracts were not probed"
                ))),
            }
        }
        Command::Archive {
            node,
            fallback_bal_rpc,
            from,
            to,
            once,
        } => archive(&tree, &node, fallback_bal_rpc, from, to, once),
        Command::CollectHints {
            node,
            trace_rpc,
            block,
            block_file,
        } => {
            let source = node.traces(trace_rpc.as_deref())?;
            let registry = pinned(dir)?;
            let mut blocks: Vec<(BlockInput, Vec<B256>)> = Vec::new();
            for file in &block_file {
                let (input, transactions) = block_in(file)?.check()?;
                let hashes = transactions.txs().iter().map(|tx| tx.hash).collect();
                blocks.push((input, hashes));
            }
            if block_file.is_empty() {
                let state = node.state(registry.as_ref())?;
                for id in ids(&block) {
                    let block = state.block(state.find(id)?.hash())?;
                    blocks.push((block.input.clone(), block.transactions.clone()));
                }
            }
            let mut missing = 0;
            for (input, transactions) in &blocks {
                let done =
                    collect_hints(&tree, registry.as_deref(), &*source, input, transactions)?;
                println!(
                    "block {} {}: {} of {} slots found in {} runs from {}",
                    input.number(),
                    input.hash(),
                    done.found,
                    done.open,
                    done.runs - done.missing.len(),
                    source.name()
                );
                for why in &done.missing {
                    println!("  not run: {}", escaped(why));
                }
                missing += done.missing.len();
            }
            match missing {
                0 => Ok(()),
                count => Err(Failure::missing(format!(
                    "{count} transactions were not run again: --trace-rpc names a node that \
                     answers debug_traceTransaction with a JavaScript tracer"
                ))),
            }
        }
        Command::Gate {
            node,
            layout,
            envelope,
            contract,
            from,
            to,
            block,
            block_file,
            codes,
            signatures,
            check,
        } => {
            let envelope = envelope.map(|file| read(&file)).transpose()?;
            let proposal = Proposal::read(&read(&layout)?, envelope.as_deref())
                .map_err(|reason| rejected(&[reason]))?;
            let registry = pinned(dir)?;
            let mut gate = Gate::new(&proposal, registry.as_deref());
            if let Some(codes) = codes {
                let codes = code_file(&codes)?;
                for file in &block_file {
                    let block = block_in(file)?;
                    let (input, _) = block.check()?;
                    let header = ethm_core::verify::header(&block.served.header_rlp, block.hash)
                        .map_err(Failure::check)?;
                    gate.alone(&input, Some(header.parent_hash()), &codes)?;
                }
            } else {
                let mut blocks = block;
                blocks.extend(from.zip(to).into_iter().flat_map(|(from, to)| from..=to));
                // The getters are asked at the newest one.
                blocks.sort_unstable();
                blocks.dedup();
                if blocks.is_empty() {
                    return Err(Failure::usage(
                        "nothing to test on: give --from and --to, --block or --block-file",
                    ));
                }
                let more = signatures_in(signatures.as_deref())?;
                let state = node.state(registry.as_ref())?;
                named_in(
                    &state,
                    &mut gate,
                    &proposal,
                    registry.clone(),
                    &blocks,
                    &contract,
                    &more,
                )?;
            }
            let judged = gate.judge(&tree)?;
            print_judged(&proposal, &judged);
            if !judged.passes() {
                return Err(rejected(&judged.reasons));
            }
            if !check && judged.keep(&tree, &proposal)? {
                println!("added to the tree: `snapshot` publishes it");
            }
            Ok(())
        }
        Command::CheckNames {
            node,
            contract,
            plan: file,
            layout,
            signatures,
            block,
        } => {
            let contracts = match file {
                Some(file) => plan(&read(&file)?)?,
                None => contract.into_iter().map(|one| (one, Vec::new())).collect(),
            };
            if contracts.is_empty() {
                return Err(Failure::usage(
                    "nothing to check: give --contract or --plan",
                ));
            }
            let given = match layout {
                Some(file) => Some(Layout::parse(&read(&file)?).map_err(Failure::check)?),
                None => None,
            };
            let more = signatures_in(signatures.as_deref())?;
            let state = node.state(pinned(dir)?.as_ref())?;
            let rules = tree.rules()?;
            let header = state.find(block.map_or(BlockId::Latest, BlockId::Number))?;
            println!("{} at block {}", node.network, header.number());
            let (mut wrong, mut found) = (0, false);
            for (contract, calls) in contracts {
                let identity =
                    state.code_identity(contract, StatePoint::end(header.hash()), &rules)?;
                let running = identity.running().map(|(_, code_hash)| code_hash);
                let layouts: Vec<Layout> = match (&given, running) {
                    // A plan can have contracts the file is not for.
                    (Some(given), _)
                        if given.applies(node.network.chain_id(), contract, running, None) =>
                    {
                        vec![given.clone()]
                    }
                    (Some(_), _) => continue,
                    (None, Some(code_hash)) => {
                        let all = tree.candidates(code_hash)?.into_iter();
                        all.map(|one| one.layout).collect()
                    }
                    (None, None) => Vec::new(),
                };
                if layouts.is_empty() {
                    println!("{contract}  the tree has no layout for its code");
                }
                for layout in &layouts {
                    found = true;
                    println!("{contract}  layout {}", layout.id().0);
                    let checks = check_names(&state, &header, &identity, layout, &calls, &more)?;
                    let noted = match running.filter(|_| given.is_none()) {
                        Some(code) => {
                            let at = (node.network.chain_id(), &header, contract);
                            note_names(&tree, at, code, layout, &checks)?
                        }
                        None => Vec::new(),
                    };
                    wrong += print_names(&checks, &noted);
                }
            }
            if !found {
                return Err(Failure::missing("no layout is for the code of a contract"));
            }
            match wrong {
                0 => Ok(()),
                count => Err(Failure::check(format!(
                    "{count} names are not what the contract calls these slots"
                ))),
            }
        }
        Command::Compare {
            other,
            network,
            from,
            to,
        } => {
            let done = compare(&tree, &LocalTree::new(other), network, from, to)?;
            compared(network, &done)
        }
        Command::Score {
            node,
            block,
            block_file,
            codes,
            keep,
            json,
        } => {
            let registry = pinned(dir)?;
            let rows = if block_file.is_empty() {
                scored(&node, registry.as_ref(), &block)?
            } else {
                let codes = codes.map(|file| code_file(&file)).transpose()?;
                let mut rows = Vec::new();
                for file in block_file {
                    let (input, _) = block_in(&file)?.check()?;
                    rows.push(score_alone(&input, codes.as_ref(), registry.as_ref())?);
                }
                rows
            };
            for row in &rows {
                if keep {
                    row.keep(&tree)?;
                }
                if json {
                    println!("{}", serde_json::json!(row));
                } else {
                    print_row(row);
                }
            }
            if !json {
                print_rest(&rows);
            }
            Ok(())
        }
        Command::Snapshot {
            verify: only_check,
            number,
        } => {
            if only_check {
                let (snapshot, files) = verify(&tree, number)?;
                println!(
                    "snapshot {} {}: all {files} files are the published ones",
                    snapshot.id().number,
                    snapshot.id().id
                );
                return Ok(());
            }
            let snapshot = seal(&tree)?;
            println!("snapshot {} {}", snapshot.id().number, snapshot.id().id);
            for (name, root) in snapshot.trees() {
                println!("  {name:<10} {:>7} files  {}", root.files, root.root);
            }
            Ok(())
        }
    }
}

/// More signatures to try, one on a line.
fn signatures_in(file: Option<&Path>) -> Result<String, Failure> {
    let Some(file) = file else {
        return Ok(String::new());
    };
    String::from_utf8(read(file)?).map_err(|_| Failure::usage("the signatures are not text"))
}

/// Holds a layout against blocks of the network, and then against the getters
/// of one contract that runs its code.
fn named_in(
    state: &State,
    gate: &mut Gate<'_>,
    proposal: &Proposal,
    registry: Option<Arc<Pinned>>,
    blocks: &[u64],
    contracts: &[Address],
    more: &str,
) -> Result<(), Failure> {
    let given = Given {
        layout: proposal.layout().clone(),
        envelope: None,
    };
    let chooser = Layouts::new(state, vec![given], registry).whole();
    let mut last = None;
    for number in blocks {
        let block = state.block(state.find(BlockId::Number(*number))?.hash())?;
        let accounts = match contracts {
            [] => chooser.given_in(&block)?,
            given => given.to_vec(),
        };
        gate.block(state, &block, &accounts)?;
        last = Some(block);
    }
    let Some(block) = last else { return Ok(()) };
    let at = StatePoint::end(block.header.hash());
    let ran: Vec<Address> = gate.ran().collect();
    for account in ran {
        let identity = chooser.identity(account, at)?;
        // It can have been upgraded since.
        if identity.running().map(|(_, code)| code) == Some(proposal.code_hash()) {
            let checks = check_names(
                state,
                &block.header,
                &identity,
                proposal.layout(),
                &[],
                more,
            )?;
            gate.names(&checks);
            break;
        }
    }
    Ok(())
}

fn rejected(reasons: &[Reason]) -> Failure {
    for reason in reasons {
        println!("  rejected: {}", escaped(&reason.to_string()));
    }
    Failure::check(match reasons.len() {
        1 => "the layout does not pass, for 1 reason".into(),
        count => format!("the layout does not pass, for {count} reasons"),
    })
}

fn print_judged(proposal: &Proposal, judged: &Judged) {
    println!(
        "layout {} for code {}",
        proposal.layout().id().0,
        proposal.code_hash()
    );
    if !judged.tested.is_empty() {
        println!("  tested: {}", names(&judged.tested));
    }
    for one in &judged.untested {
        println!(
            "  no grade: {}, {} of {} writes could have shown it wrong",
            escaped(&one.entry),
            one.telling,
            one.writes
        );
    }
}

/// Prints what the getters said, and gives how many names are wrong.
fn print_names(checks: &[NameCheck], noted: &[String]) -> usize {
    let mut wrong = 0;
    for check in checks {
        let (entry, function) = (escaped(&check.entry), escaped(&check.function));
        match &check.said {
            Said::Agrees => println!("  {entry}: what {function} returns"),
            Said::Nothing(why) => println!("  {entry}: {function} says nothing: {}", escaped(why)),
            Said::Differs(getter) => {
                println!(
                    "  {entry}: WRONG, {function} returns slot {:#x}, bits {} to {}{}",
                    getter.slot,
                    getter.lo,
                    getter.lo + getter.bits - 1,
                    if noted.contains(&check.entry) {
                        "; noted in the tree"
                    } else {
                        ""
                    }
                );
                wrong += 1;
            }
        }
    }
    if checks.is_empty() {
        println!("  no function of its code has the name of an entry");
    }
    wrong
}

/// The newest snapshot of the tree, when it has one.
fn pinned(dir: &Path) -> Result<Option<Arc<Pinned>>, RegistryError> {
    match Registry::new(Arc::new(LocalTree::new(dir)), None).pinned() {
        Err(RegistryError::NoSnapshot(_)) => Ok(None),
        pinned => pinned.map(Some),
    }
}

/// Text an outsider can have written, on one line of a terminal: what is not
/// printable ASCII is escaped, and it is cut at 400 characters.
fn escaped(text: &str) -> String {
    let mut out = String::new();
    for character in text.chars().take(SHOWN) {
        match character {
            ' '..='~' => out.push(character),
            other => out.extend(other.escape_unicode()),
        }
    }
    if text.chars().count() > SHOWN {
        out += "...";
    }
    out
}

/// Labels and names of a contract, as many as fit.
fn names<'a>(all: impl IntoIterator<Item = &'a String>) -> String {
    let all: Vec<&str> = all.into_iter().map(String::as_str).collect();
    escaped(&all.join(", "))
}

fn ingested(done: &Ingested) {
    println!(
        "{} layouts of exact matches, {} of partial ones, {} of them new",
        done.exact, done.partial, done.changed
    );
    for (why, count) in &done.skipped {
        println!("  {count} left out: {why}");
    }
    for (code_hash, entries) in &done.twins {
        println!(
            "  twins for {code_hash}: {}",
            if entries.is_empty() {
                "they agree on every entry".into()
            } else {
                format!("no grade for {}", names(entries))
            }
        );
    }
}

fn probed(contract: Address, probed: &Probed) {
    let left_out = match probed {
        Probed::Kept {
            layout,
            code_hash,
            named,
            left_out,
        } => {
            println!("{contract}  layout {}", layout.0);
            println!("  for code {code_hash}, getter grade: {}", names(named));
            left_out
        }
        Probed::OnlyViews(left_out) => {
            println!("{contract}  no layout: every function is only a View");
            left_out
        }
        Probed::Known(layout) => {
            println!("{contract}  has the compiler's layout {}", layout.0);
            return;
        }
        Probed::Nothing => {
            println!("{contract}  no layout: no known read function is in its code");
            return;
        }
    };
    for (function, reason) in left_out {
        println!("  not {}: {reason}", escaped(function));
    }
}

/// Runs rounds until something fails a check. A node that does not answer is
/// asked again in the next one.
fn archive(
    tree: &LocalTree,
    node: &Node,
    fallbacks: Vec<String>,
    from: Option<u64>,
    to: Option<u64>,
    once: bool,
) -> Result<(), Failure> {
    let cache = node.cache()?;
    let first = node.endpoints();
    let parts = first.parts(node.network, &cache)?;
    let mut backends = vec![parts.backend];
    for bal_rpc in fallbacks {
        let endpoints = Endpoints {
            bal_rpc: Some(bal_rpc),
            ..first.clone()
        };
        backends.push(endpoints.parts(node.network, &cache)?.backend);
    }
    let archive = Archive::new(
        tree,
        node.network,
        backends,
        parts.trust,
        Store::new(&cache),
    )
    .telling(progress(node.network));
    loop {
        match archive.round(from, to) {
            Ok(round) => {
                print_round(node.network, &round);
                if once {
                    if round.range.is_none() {
                        return Err(Failure::missing(format!(
                            "no block of that range is settled yet: the last one of {} is {}, and \
                             the head is {}",
                            node.network, round.settled, round.head
                        )));
                    }
                    return match round.missing.len() {
                        0 => Ok(()),
                        count => Err(
                            Failure::missing(format!("{count} blocks are missing")).hint(format!(
                                "nodes drop a Change List about a day and a half after its block: \
                                 --bal-rpc <bal-node> or --fallback-bal-rpc <bal-node> names one \
                                 of {} that still has them",
                                node.network
                            )),
                        ),
                    };
                }
            }
            Err(error) if error.is_missing() && !once => {
                eprintln!("waiting: {}", escaped(&error.to_string()));
            }
            Err(error) => return Err(error.into()),
        }
        thread::sleep(SLOT);
    }
}

/// Says on stderr how far a round is, every few seconds and every 32 blocks.
/// What was kept is printed when the round is over.
fn progress(network: Network) -> impl Fn(Going) + Sync {
    let last = Mutex::new((Instant::now(), 0));
    move |going| {
        let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
        let (done, text) = match going {
            Going::Headers { at, first } => (0, format!("headers down to {at}, of {first}")),
            Going::Blocks { done, of, missing } => {
                (done, format!("{done} of {of} blocks, {missing} missing"))
            }
        };
        let (at, before) = *last;
        if is_news(before, done, at.elapsed()) {
            eprintln!("{network}: {text}");
            *last = (Instant::now(), done);
        }
    }
}

/// Whether to say that `done` blocks are there, `quiet` after it was said of
/// `before`.
fn is_news(before: usize, done: usize, quiet: Duration) -> bool {
    // A count that went down is that of another round.
    let new = done.checked_sub(before);
    quiet >= QUIET || (done > 0 && new.is_none_or(|new| new >= QUIET_BLOCKS))
}

fn print_round(network: Network, round: &Round) {
    for note in &round.notes {
        println!("  note: {}", escaped(note));
    }
    for kept in &round.kept {
        println!(
            "  kept {} {} from {}: {} hints{}",
            kept.number,
            kept.hash,
            kept.from,
            kept.hints,
            if kept.committed {
                ""
            } else {
                ", UNVERIFIED: the header commits to no change list"
            }
        );
    }
    for (_, why) in &round.missing {
        println!("  missing: {}", escaped(why));
    }
    let Some((first, last)) = round.range else {
        println!(
            "{network}: waiting for the range, the head is {}",
            round.head
        );
        return;
    };
    println!(
        "{network} {first}-{last}: {} of {} blocks, {} behind the head, headers {}",
        last - first + 1 - round.missing.len() as u64,
        last - first + 1,
        // `--to` can be a block the head has not reached again after a reorg.
        round.head.saturating_sub(last),
        if round.trusted {
            "checked"
        } else {
            "from the node alone"
        }
    );
}

fn compared(network: Network, compared: &Compared) -> Result<(), Failure> {
    let Some((first, last)) = compared.range else {
        let [one, other] = compared.reach.map(|reach| match reach {
            Some((first, last)) => format!("has {first}-{last}"),
            None => "has no block of it".into(),
        });
        return Err(Failure::missing(format!(
            "the two archives have no range of {network} in common: the first {one}, the \
             second {other}"
        ))
        .hint("--network chooses the network, and `archive --from <block> --to <block>` fills a range"));
    };
    for (number, what) in &compared.differences {
        println!("  {number}: {}", escaped(what));
    }
    println!("{first}-{last}: {} blocks are the same", compared.same);
    match last - first + 1 - compared.same {
        0 => Ok(()),
        count => Err(Failure::check(format!("{count} blocks differ"))),
    }
}

/// The blocks with these numbers, or the newest one.
fn ids(numbers: &[u64]) -> Vec<BlockId> {
    if numbers.is_empty() {
        return vec![BlockId::Latest];
    }
    numbers.iter().copied().map(BlockId::Number).collect()
}

fn scored(
    node: &Node,
    registry: Option<&Arc<Pinned>>,
    blocks: &[u64],
) -> Result<Vec<Row>, Failure> {
    let state = node.state(registry)?;
    let mut rows = Vec::new();
    for id in ids(blocks) {
        let block = state.block(state.find(id)?.hash())?;
        rows.push(score(&state, registry, &block)?);
    }
    Ok(rows)
}

fn code_file(file: &Path) -> Result<Prestate, Failure> {
    let codes: BTreeMap<Address, Bytes> = serde_json::from_slice(&read(file)?)
        .map_err(|error| Failure::usage(format!("{}: {error}", file.display())))?;
    Ok(codes
        .into_iter()
        .fold(Prestate::empty(), |all, (account, code)| {
            all.with_code(account, code)
        }))
}

fn share(part: u64, of: u64) -> String {
    format!("{:.1}%", 100.0 * part as f64 / of.max(1) as f64)
}

fn tiers(rows: &[Row]) -> String {
    let writes: u64 = rows.iter().map(|row| row.writes).sum();
    let dark: u64 = rows.iter().map(|row| row.dark).sum();
    let tier = |pick: fn(&Row) -> Option<Tier>| {
        let placed: Option<u64> = rows.iter().map(|row| pick(row).map(Tier::placed)).sum();
        placed.map_or("-".into(), |placed| share(placed, writes))
    };
    format!(
        "{writes} writes  dark {dark} ({})  generic {}  +bytecode {}  +recipes {}  +hints {}",
        share(dark, writes),
        tier(|row| Some(row.generic)),
        tier(|row| row.bytecode),
        tier(|row| row.recipes),
        tier(|row| row.hints),
    )
}

fn print_row(row: &Row) {
    println!(
        "chain {} block {} {}",
        row.chain_id, row.block, row.block_hash
    );
    println!("  {}", tiers(std::slice::from_ref(row)));
    match &row.named {
        Some(named) => println!(
            "  {} {} (build {}, getter {}, tested {})",
            row.names,
            share(named.total(), row.writes),
            named.build,
            named.getter,
            named.tested
        ),
        None => println!("  {} - (no state was read)", row.names),
    }
    if row.unread > 0 {
        println!("  {} accounts could not be read", row.unread);
    }
    match row.snapshot {
        Some(snapshot) => println!("  snapshot {} {}", snapshot.number, snapshot.id),
        None => println!("  no snapshot"),
    }
    if row.snapshot.is_some() && !row.archived && row.names != CHECKED {
        println!("  the snapshot does not have the block, so another node can give another row");
    }
    println!("  stream {}", row.stream);
}

/// The sum over the rows, and what to work on next.
fn print_rest(rows: &[Row]) {
    if rows.len() > 1 {
        println!("all {} blocks\n  {}", rows.len(), tiers(rows));
    }
    let worst = worklist(rows);
    if worst.is_empty() {
        return;
    }
    println!(
        "most unnamed writes, {} of {}",
        worst.len().min(WORST),
        worst.len()
    );
    for dark in worst.iter().take(WORST) {
        println!(
            "  {:>5}  {}  {}",
            dark.writes,
            dark.account,
            dark.code_hash
                .map_or("code not read".into(), |hash| format!("code {hash}"))
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_said_every_few_seconds_and_every_32_blocks() {
        let soon = Duration::from_millis(4_999);
        let late = Duration::from_secs(5);
        for (before, done, quiet, is_said) in [
            (0, 31, soon, false),
            (0, 32, soon, true),
            (32, 63, soon, false),
            (32, 64, soon, true),
            (32, 33, late, true),
            // The headers come before the first block.
            (0, 0, soon, false),
            (0, 0, late, true),
            // Another round starts.
            (64, 1, soon, true),
            (64, 0, soon, false),
        ] {
            assert_eq!(
                is_news(before, done, quiet),
                is_said,
                "{before} {done} {quiet:?}"
            );
        }
    }
}
