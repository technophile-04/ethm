//! The argument grammar.

use std::{path::PathBuf, str::FromStr, time::Duration};

use alloy_primitives::{B256, U256};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use ethm_core::Class;
use ethm_providers::ChainId;
use ethm_query::proven::Target;
use ethm_query::{BlockAt, Last, MOST_HISTORY, OutputSelector};

use crate::{Failure, line::Color, scope::Strict, text, words};

/// Reads Ethereum: contracts, wallets, transactions, blocks and calls, with
/// names and amounts, and with proof where it is asked for.
#[derive(Parser)]
#[command(
    name = "ethm",
    version,
    after_help = "Start with `ethm skills get core`. A target is an address, an ENS name, a label such as USDC, a transaction hash, a block number, `latest`, or a handle such as @c1 from an earlier answer."
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Command,
    #[command(flatten)]
    pub(crate) globals: Globals,
}

impl Cli {
    /// What the user wrote. The help of a command has what is its own, and
    /// says where the rest is: that is the same for all of them.
    pub(crate) fn of_user() -> Self {
        let mut grammar = Self::command();
        let shared: Vec<clap::Arg> = grammar
            .get_arguments()
            .filter(|it| it.is_global_set())
            .map(|it| it.clone().hide(true))
            .collect();
        let commands: Vec<String> = grammar
            .get_subcommands()
            .map(|it| it.get_name().to_owned())
            .collect();
        for command in commands {
            grammar = grammar.mut_subcommand(command, |it| {
                it.args(&shared).after_help(
                    "Global options such as --chain, --block, --json, --all and --rpc are in `ethm --help`.",
                )
            });
        }
        let matches = grammar.get_matches();
        Self::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
    }
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant, reason = "there is one for each run")]
pub(crate) enum Command {
    #[command(flatten)]
    Read(Reading),
    /// What an agent needs to know to use this program, for this version. It
    /// lists the topics when nothing follows.
    Skills {
        #[command(subcommand)]
        command: Option<Skills>,
    },
    /// The warm process that answers. It starts by itself.
    Daemon {
        #[command(subcommand)]
        command: Daemon,
    },
    /// Serve these commands as MCP tools on stdin and stdout.
    ///
    /// The options given here hold for every call. A call can change the
    /// session, the network and the block, and never the node that is asked.
    Mcp {
        /// `core` has the read commands. `all` adds several of them in one
        /// call, the skills and the state of the daemon.
        #[arg(long, value_name = "SET", default_value = "core")]
        tools: ToolSet,
    },
    /// Runs the daemon in this process.
    #[command(name = "_daemon", hide = true)]
    Serve,
    /// What others call `show` and `sim`. It only says so.
    #[command(hide = true)]
    Decode(Elsewhere),
    /// What others call `show --history`. It only says so.
    #[command(hide = true)]
    History(Elsewhere),
}

/// A question about a chain, answered through the daemon.
#[derive(Clone, Subcommand)]
pub(crate) enum Reading {
    /// What is this? A contract, a wallet, a transaction or a block, by what
    /// a node says of it.
    #[command(aliases = ["tx", "block", "balance", "wallet"])]
    Show {
        /// An address, a hash, a block number, `latest`, `finalized`, an ENS
        /// name, a label or a handle. `block` is the one in `--block`.
        target: String,
        /// How many of the last transactions of a wallet, up to 50.
        /// [default: 5]
        #[arg(long, value_name = "N", value_parser = history)]
        history: Option<usize>,
        /// The storage writes of a block, a transaction or a contract, each
        /// with its proof.
        #[arg(long)]
        writes: bool,
        /// Check that the deployed layout has a name at a slot, and exit 4
        /// when it does not. It is always proven. Repeatable.
        #[arg(long, value_name = "SLOT=NAME", value_parser = slot_check)]
        check_slot: Vec<(U256, String)>,
        #[command(flatten)]
        named: Named,
        #[command(flatten)]
        given: Given,
    },
    /// What does this function return? One call, or many at one block.
    Call {
        /// The contract, or a View such as @v1 to run it again.
        #[arg(required_unless_present_any = ["batch", "calls"], conflicts_with_all = ["batch", "calls"])]
        target: Option<String>,
        /// The function: its name when the contract has an ABI, or
        /// `name(types)(returns)`.
        #[arg(value_name = "FUNCTION")]
        function: Option<String>,
        /// Its arguments: 5, 0x1f, 1e18, 10ether, 5gwei, (a,b), [a,b], and an
        /// ENS name, a label or a handle for an address.
        #[arg(value_name = "ARGUMENT", allow_negative_numbers = true)]
        args: Vec<String>,
        /// Who calls. Such a call goes out by itself and gets no handle.
        #[arg(long, value_name = "ADDRESS")]
        from: Option<String>,
        /// An output that is an amount of a token, by its name or its place,
        /// such as `amountOut=USDC` or `0=USDC`. Repeatable.
        #[arg(long, value_name = "OUTPUT=TOKEN", value_parser = unit)]
        unit: Vec<(OutputSelector, String)>,
        /// One call on each line of a file, or of stdin: the contract, the
        /// function and its arguments. All go out together.
        #[arg(long, value_name = "FILE", num_args = 0..=1, default_missing_value = "-")]
        batch: Option<PathBuf>,
        /// The same with no file: one call in the words of such a line.
        /// Repeatable, and all go out together.
        #[arg(long, value_name = "CALL", conflicts_with = "batch")]
        calls: Vec<String>,
        #[command(flatten)]
        named: Named,
    },
    /// What would this transaction do? It runs on the state of a block, at the
    /// node and here, and is never signed or sent.
    Sim {
        /// The contract, or a View such as @v1 to try its call.
        #[arg(required_unless_present_any = ["to", "data", "tx", "bundle"], conflicts_with_all = ["to", "data", "tx", "bundle"])]
        target: Option<String>,
        /// The function: its name when the contract has an ABI, or
        /// `name(types)`. Without one it only sends --value.
        #[arg(value_name = "FUNCTION")]
        function: Option<String>,
        /// Its arguments, as for `call`.
        #[arg(value_name = "ARGUMENT", allow_negative_numbers = true)]
        args: Vec<String>,
        /// Who sends it. No key is needed, and none is asked for.
        #[arg(long, value_name = "ADDRESS")]
        from: Option<String>,
        /// The ETH it sends: 0.1ether, 5gwei or a number of wei.
        #[arg(long, value_name = "AMOUNT")]
        value: Option<String>,
        /// Whom it calls, for --data.
        #[arg(long, value_name = "ADDRESS")]
        to: Option<String>,
        /// The calldata, as hex.
        #[arg(long, value_name = "HEX")]
        data: Option<String>,
        /// A signed transaction, as hex. It is tried, and not sent.
        #[arg(long, value_name = "HEX", conflicts_with_all = ["to", "data", "bundle", "from", "value"])]
        tx: Option<String>,
        /// One transaction on each line of a file, or of stdin, each on what
        /// those before it left: what follows `ethm sim`, or a signed one.
        #[arg(long, value_name = "FILE", num_args = 0..=1, default_missing_value = "-", conflicts_with_all = ["to", "data", "value"])]
        bundle: Option<PathBuf>,
        /// Try it with something else there: balance:<address>=<amount>,
        /// slot:<address>:<slot>=<value>, code:<address>=<hex or file>, or
        /// '<contract>.<getter>(<args>)=<value>'. Repeatable.
        #[arg(long = "override", value_name = "WHAT=VALUE")]
        overrides: Vec<String>,
        /// List each storage write.
        #[arg(long)]
        writes: bool,
        #[command(flatten)]
        named: Named,
    },
    /// What did these contracts emit? The events of some blocks, or what they
    /// come to with --net, --group or --tx. With --block alone, those of that
    /// block.
    Logs {
        /// The contracts, and after them the event: its name, such as
        /// `Transfer`, or `name(types)`. Without a contract, those of all.
        #[arg(value_name = "TARGET|EVENT")]
        what: Vec<String>,
        /// The last blocks: how many, or the time they took, such as `10m`
        /// or `7d`.
        /// [default: 50]
        #[arg(long, value_name = "N|TIME", value_parser = last, conflicts_with = "from")]
        last: Option<Last>,
        /// The first block: a number, or `-50` for the one 50 before the
        /// newest.
        #[arg(long, value_name = "BLOCK", value_parser = block, allow_hyphen_values = true)]
        from: Option<BlockAt>,
        /// The last block.
        #[arg(long, value_name = "BLOCK", value_parser = block, allow_hyphen_values = true)]
        to: Option<BlockAt>,
        /// Only events in which a field has this value. Repeatable.
        #[arg(long = "where", value_name = "FIELD=VALUE", value_parser = field)]
        fields: Vec<(String, String)>,
        /// Only events that have this address in an indexed field.
        #[arg(long, value_name = "ADDRESS")]
        involving: Option<String>,
        /// Count and add up by the values of these fields, or by `contract`,
        /// `event`, `block` or `tx`.
        #[arg(
            long,
            value_name = "FIELD,FIELD",
            value_delimiter = ',',
            group = "form"
        )]
        group: Vec<String>,
        /// What each account gained and lost of each token.
        #[arg(long, group = "form")]
        net: bool,
        /// One line for each transaction.
        #[arg(long, group = "form")]
        tx: bool,
        /// Show only the first N. [default: 10, or 5 each way with --net]
        #[arg(long, value_name = "N")]
        top: Option<usize>,
        /// Put the largest first by this field, or by `count`.
        #[arg(long, value_name = "FIELD", conflicts_with = "net")]
        by: Option<String>,
        #[command(flatten)]
        named: Named,
    },
    /// What happened since the last look? Each session has its own place.
    Tail {
        /// Only these accounts. Without any, one line for each block.
        contracts: Vec<String>,
        /// The last blocks, whatever was read before: how many, or the time
        /// they took. [default for the first look: 10]
        #[arg(long, value_name = "N|TIME", value_parser = last, conflicts_with = "from")]
        last: Option<Last>,
        /// Start at this block, whatever was read before.
        #[arg(long, value_name = "BLOCK", value_parser = block, allow_hyphen_values = true)]
        from: Option<BlockAt>,
        /// End at this block.
        #[arg(long, value_name = "BLOCK", value_parser = block, allow_hyphen_values = true)]
        to: Option<BlockAt>,
        /// Keep running and print each new block as it comes.
        #[arg(long)]
        follow: bool,
        /// The storage writes, each with its proof, where the chain has
        /// Change Lists.
        #[arg(long)]
        writes: bool,
        /// Only writes of one class. The counts stay those of all. It implies
        /// --writes.
        #[arg(long, value_name = "CLASS")]
        only: Option<Only>,
        #[command(flatten)]
        named: Named,
        #[command(flatten)]
        given: Given,
    },
    /// What changed between two blocks, or in one recorded block.
    Diff {
        /// A contract, or a block recorded by `cargo xtask record`.
        target: String,
        /// `<after>..<to>`: from the end of one block to the end of another,
        /// such as `-20..latest`.
        #[arg(value_name = "BLOCK..BLOCK", allow_hyphen_values = true)]
        range: Option<String>,
        /// The last blocks: how many, or the time they took. [default: 10]
        #[arg(long, value_name = "N|TIME", value_parser = last, conflicts_with = "range")]
        last: Option<Last>,
        /// The storage writes between, each with its proof, where the chain
        /// has Change Lists.
        #[arg(long)]
        writes: bool,
        /// Only this transaction of a recorded block: its index, or its hash.
        #[arg(long, value_name = "INDEX|HASH")]
        tx: Option<String>,
        #[command(flatten)]
        named: Named,
        #[command(flatten)]
        given: Given,
    },
    /// What is proven of this? The code, the named storage and the recent
    /// writes of a contract, or everything behind a handle, step by step.
    Inspect {
        /// A contract, or a handle such as @w1, @e1 or @s1.
        target: String,
        #[command(flatten)]
        given: Given,
    },
    /// Why did this move, or revert? In which blocks what a function returns
    /// moved, and with --verify the exact writes; the calls down to the one
    /// that failed in a transaction; or the transaction behind one write.
    Why {
        /// A contract, a transaction, or a handle: a View such as @v1, a
        /// transaction such as @tx1, or a write such as @w1.
        target: String,
        /// The function, as `balanceOf(address)(uint256)`. Its name alone is
        /// enough when the contract has verified source.
        #[arg(value_name = "FUNCTION")]
        function: Option<String>,
        /// The function's arguments, as for `call`.
        #[arg(value_name = "ARGUMENT", allow_negative_numbers = true)]
        args: Vec<String>,
        /// The last blocks to look in: how many, or the time they took.
        /// [default: 10]
        #[arg(long, value_name = "N|TIME", value_parser = last)]
        last: Option<Last>,
        #[command(flatten)]
        named: Named,
        #[command(flatten)]
        given: Given,
    },
    /// What code is that? The source of what a contract runs, verified or
    /// built on this machine: its files, what its ABI has, one function, or all
    /// of it on disk.
    Source {
        /// The contract.
        contract: String,
        /// One file: its path, or the end of it.
        #[arg(long, value_name = "PATH", group = "part")]
        file: Option<String>,
        /// What it can be asked and told: the functions that read, those that
        /// write, its events and its errors. The ABI itself with `--json`.
        #[arg(long, group = "part")]
        abi: bool,
        /// Every function with this name, with its file and its lines.
        #[arg(long = "fn", value_name = "NAME", group = "part")]
        function: Option<String>,
        /// The storage layout, as an EIP-8317 file with `--json`.
        #[arg(long, group = "part")]
        layout: bool,
        /// Only these lines of the file.
        #[arg(long, value_name = "FROM-TO", requires = "file", value_parser = lines)]
        lines: Option<(usize, usize)>,
        /// Write every file below this directory. Nothing there is changed.
        #[arg(long, value_name = "DIRECTORY", group = "part")]
        to: Option<PathBuf>,
    },
}

/// The words after a command that this program has under another name.
#[derive(clap::Args)]
pub(crate) struct Elsewhere {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    words: Vec<String>,
}

impl Elsewhere {
    /// The first word, or what stands for it.
    fn first<'a>(&'a self, otherwise: &'a str) -> &'a str {
        self.words.first().map_or(otherwise, String::as_str)
    }

    pub(crate) fn of_decode(&self) -> Failure {
        let is_hash = |it: &&String| it.parse::<B256>().is_ok();
        Failure::usage(match self.words.iter().find(is_hash) {
            Some(hash) => format!(
                "there is no `decode`: `ethm show {hash}` has the call and the events of a transaction with their names"
            ),
            None => format!(
                "there is no `decode`: `ethm sim --to <contract> --data {}` names a call and says what it would do, and `ethm show <transaction>` has one that was sent",
                self.first("<hex>")
            ),
        })
    }

    pub(crate) fn of_history(&self) -> Failure {
        let account = self.first("<account>");
        Failure::usage(format!(
            "there is no `history`: `ethm show {account} --history 20` has the last transactions of a wallet, and `ethm logs {account}` what a contract emitted"
        ))
    }
}

#[derive(Subcommand)]
pub(crate) enum Skills {
    /// The topics.
    List,
    /// One topic.
    Get {
        /// Its name, from `ethm skills list`.
        topic: String,
        /// With its details.
        #[arg(long)]
        full: bool,
    },
}

#[derive(Clone, Copy, Subcommand)]
pub(crate) enum Daemon {
    /// Its version, sessions, networks, head and trust.
    Status,
    /// Stops it. The next command starts a new one, and sessions are kept.
    Stop,
}

/// Which tools `ethm mcp` has.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ToolSet {
    Core,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum Only {
    Named,
    Located,
    Dark,
}

impl From<Only> for Class {
    fn from(only: Only) -> Self {
        match only {
            Only::Named => Self::Named,
            Only::Located => Self::Located,
            Only::Dark => Self::Dark,
        }
    }
}

/// Layouts a reader brings to a command that names writes.
#[derive(Clone, clap::Args)]
pub(crate) struct Given {
    /// Add a Layout File (EIP-8317). Evidence is read from
    /// `<name>.envelope.json` beside it. Repeatable.
    #[arg(long, value_name = "FILE")]
    pub(crate) layout: Vec<PathBuf>,
}

/// Names given to a command that shows what a node says.
#[derive(Clone, clap::Args)]
pub(crate) struct Named {
    /// Read the names of functions, events and errors from a JSON ABI or a
    /// build artifact. It is for the contract that is asked about, and for any
    /// other that nobody describes and that it fits. Repeatable.
    #[arg(long, value_name = "FILE")]
    pub(crate) abi: Vec<PathBuf>,
}

/// The chains of `--chain`, each once and in their order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chains(Vec<ChainId>);

impl FromStr for Chains {
    type Err = <ChainId as FromStr>::Err;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut all = Vec::new();
        for chain in text.split(',') {
            let chain = chain.trim().parse()?;
            if !all.contains(&chain) {
                all.push(chain);
            }
        }
        Ok(Self(all))
    }
}

impl From<ChainId> for Chains {
    fn from(chain: ChainId) -> Self {
        Self(vec![chain])
    }
}

impl Chains {
    /// All of them, when there are several.
    pub(crate) fn several(&self) -> Option<&[ChainId]> {
        (self.0.len() > 1).then_some(&self.0)
    }

    /// The one that a command is about.
    pub(crate) fn one(&self) -> Result<ChainId, Failure> {
        match self.0[..] {
            [one] => Ok(one),
            _ => Err(Failure::usage(
                "only `ethm show` takes several chains at once: name one with --chain".into(),
            )),
        }
    }
}

/// What every command takes.
#[derive(Clone, clap::Args)]
#[command(next_help_heading = "Global options")]
pub(crate) struct Globals {
    /// mainnet, base, arbitrum, optimism, sepolia, hoodi, local or a chain id.
    /// `show` takes several, such as `mainnet,base`.
    /// [env: ETHM_CHAIN, or ETHM_NETWORK] [default: that of --rpc, or mainnet]
    #[arg(long, visible_alias = "network", global = true, value_name = "NAME")]
    pub(crate) chain: Option<Chains>,
    /// The session that keeps handles and places. [env: ETHM_SESSION]
    /// [default: default]
    #[arg(long, global = true, value_name = "NAME")]
    pub(crate) session: Option<String>,
    /// One typed object on stdout, never truncated.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    /// Only what changed since this session's last look with `--delta`.
    #[arg(long, global = true)]
    pub(crate) delta: bool,
    /// With `--delta`: everything, and look from here next time.
    #[arg(long, global = true, requires = "delta")]
    pub(crate) full: bool,
    /// Prove what can be proven, and say what could not be.
    #[arg(long, global = true)]
    pub(crate) verify: bool,
    /// Exit 3 when the scope has a value that no trusted header commits to
    /// (`unverified`, the one when none is named), a write with no proven
    /// name, dark or located (`unnamed`), or a Dark Write (`dark`). Each
    /// policy checks that one thing. It implies --verify.
    #[arg(
        long,
        global = true,
        value_name = "POLICY",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "unverified"
    )]
    pub(crate) strict: Option<Strict>,
    /// The block to read at: a number, `latest`, `finalized`, a hash, or `-10`
    /// for the one 10 before the newest.
    #[arg(long, global = true, value_name = "BLOCK", value_parser = block, allow_hyphen_values = true)]
    pub(crate) block: Option<BlockAt>,
    /// Print every line: no character cap.
    #[arg(long, global = true, conflicts_with = "max_chars")]
    pub(crate) all: bool,
    /// The most characters of text to print: 1,000 when it is not given, and
    /// no cap for `inspect`.
    #[arg(long, global = true, value_name = "N")]
    pub(crate) max_chars: Option<usize>,
    /// The cap of an answer that has one when none is given.
    #[arg(skip = text::MAX_CHARS)]
    pub(crate) usual_chars: usize,
    /// Colour and links, which never change what the text says.
    #[arg(long, global = true, value_name = "WHEN", default_value = "auto")]
    pub(crate) color: Color,
    /// The JSON-RPC node. `fixture:<file>` is what one said once, and
    /// `fixture:<directory>` a recorded chain for the commands that prove.
    /// [env: ETHM_RPC_<NETWORK>, then ETH_RPC_URL]
    #[arg(long, visible_alias = "rpc-url", global = true, value_name = "URL")]
    pub(crate) rpc: Option<String>,
    /// How long the whole command may take: `500ms`, `10s`, `2m`. When it is
    /// not given a node has 10s for `show` and `call`, and what proves takes
    /// its time.
    #[arg(long, global = true, value_name = "TIME", value_parser = duration)]
    pub(crate) timeout: Option<Duration>,
    /// Another node for change lists, when the first one does not serve
    /// them. [env: ETHM_BAL_RPC_<NETWORK>]
    #[arg(long, global = true, value_name = "URL")]
    pub(crate) bal_rpc: Option<String>,
    /// The beacon node for the light client, or `none` to trust no header.
    /// [env: ETHM_BEACON_<NETWORK>]
    #[arg(long, global = true, value_name = "URL")]
    pub(crate) beacon: Option<String>,
    /// The beacon block root to start the light client from.
    #[arg(long, global = true, value_name = "ROOT")]
    pub(crate) checkpoint: Option<B256>,
    /// A registry of layouts, recipes and Key Hints: a directory or an
    /// `http(s)://` URL. It is asked before anything else.
    /// [env: ETHM_REGISTRY, not for a recorded block]
    #[arg(long, global = true, value_name = "PATH|URL")]
    pub(crate) registry: Option<String>,
    /// The snapshot of the registry to read, by the hash `ethm-registry
    /// snapshot` prints. Names from a URL have a grade only with it.
    /// [env: ETHM_REGISTRY_ROOT]
    #[arg(long, global = true, value_name = "HASH")]
    pub(crate) registry_root: Option<B256>,
    /// How long the daemon stays with nothing to do: `90s`, `60m`, `2h`, or
    /// 0 for ever. [env: ETHM_IDLE_TIMEOUT_MS] [default: 60m]
    #[arg(long, global = true, value_name = "TIME", value_parser = duration)]
    pub(crate) idle_timeout: Option<Duration>,
}

impl Globals {
    /// The most characters of text to print, where nobody asked for all.
    pub(crate) fn most_chars(&self) -> usize {
        self.max_chars.unwrap_or(self.usual_chars)
    }

    /// The same options, with other room for the text.
    #[must_use]
    pub(crate) fn with_chars(&self, room: impl Fn(usize) -> usize) -> Self {
        Self {
            max_chars: self.max_chars.map(&room),
            usual_chars: room(self.usual_chars),
            ..self.clone()
        }
    }

    /// The options of one MCP call, on a server started with these. The one
    /// who started it chose what to trust and how much an answer may take, so a
    /// call can neither name another node, nor change a policy, nor lift a cap
    /// that they set.
    pub(crate) fn for_call(&self, call: Self) -> Result<Self, Failure> {
        if let (Some(ours), Some(asked)) = (self.strict, call.strict)
            && ours != asked
        {
            return Err(Failure::usage(
                "this server was started with another --strict policy, and it holds for every call"
                    .into(),
            ));
        }
        Ok(Self {
            chain: call.chain.or_else(|| self.chain.clone()),
            session: call.session.or_else(|| self.session.clone()),
            block: call.block.or(self.block),
            strict: self.strict.or(call.strict),
            verify: self.verify || call.verify,
            // A tool gives both forms of an answer.
            json: false,
            delta: call.delta || self.delta,
            all: self.all || (call.all && self.max_chars.is_none()),
            ..self.clone()
        })
    }
}

fn history(text: &str) -> Result<usize, String> {
    let count = text.parse().ok();
    count
        .filter(|it| (1..=MOST_HISTORY).contains(it))
        .ok_or_else(|| format!("give a number from 1 to {MOST_HISTORY}"))
}

fn slot_check(text: &str) -> Result<(U256, String), String> {
    let (slot, name) = text
        .split_once('=')
        .ok_or("write it as <slot>=<name>, such as 5=owner")?;
    let slot = slot
        .parse::<U256>()
        .map_err(|_| "the slot is a decimal or 0x number")?;
    if name.is_empty() {
        return Err("the name is empty".into());
    }
    Ok((slot, name.into()))
}

fn unit(text: &str) -> Result<(OutputSelector, String), String> {
    let parts = text.split_once('=');
    let (output, token) = parts.ok_or("write it as <output>=<token>, such as amountOut=USDC")?;
    if output.is_empty() || token.is_empty() {
        return Err("an output and a token are both needed".into());
    }
    Ok((OutputSelector::read(output), token.into()))
}

fn lines(text: &str) -> Result<(usize, usize), String> {
    text.split_once('-')
        .and_then(|(from, to)| Some((from.parse().ok()?, to.parse().ok()?)))
        .filter(|(from, to)| *from > 0 && from <= to)
        .ok_or_else(|| "write it as <first>-<last>, such as 10-60".into())
}

fn field(text: &str) -> Result<(String, String), String> {
    let parts = text.split_once('=');
    let (field, value) = parts.ok_or("write it as <field>=<value>, such as to=@c1")?;
    if field.is_empty() || value.is_empty() {
        return Err("a field and a value are both needed".into());
    }
    Ok((field.into(), value.into()))
}

fn block(text: &str) -> Result<BlockAt, String> {
    BlockAt::read(text).ok_or_else(|| {
        "a block is a number, `latest`, `finalized`, a 0x hash, or `-10` for the one 10 before the newest"
            .into()
    })
}

/// How many blocks, or how much time they took.
fn last(text: &str) -> Result<Last, String> {
    match text.replace([',', '_'], "").parse() {
        Ok(0) => Err("0 blocks are none to read".into()),
        Ok(blocks) => Ok(Last::Blocks(blocks)),
        Err(_) => match duration(text) {
            Ok(time) if time.as_secs() > 0 => Ok(Last::Seconds(time.as_secs())),
            _ => Err("give a number of blocks, or a time such as 90s, 10m, 2h or 7d".into()),
        },
    }
}

fn duration(text: &str) -> Result<Duration, String> {
    let digits = text.trim_end_matches(|letter: char| letter.is_ascii_alphabetic());
    let number: u64 = digits
        .parse()
        .map_err(|_| "a time is a number with a unit, such as 90s, 60m, 2h or 7d")?;
    let ms = match &text[digits.len()..] {
        "" if number == 0 => 0,
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return Err("a time has the unit ms, s, m, h or d".into()),
    };
    number
        .checked_mul(ms)
        .map(Duration::from_millis)
        .ok_or_else(|| "that time is too long".into())
}

/// What a user pointed at, with the block when it is one. What each form means
/// is a rule of [`ethm_query::Target`]. `block` is the one in `--block`.
pub(crate) fn target(text: &str) -> Result<(Target, Option<BlockAt>), Failure> {
    use ethm_query::Target as Form;

    if text == "block" {
        return Ok((Target::Block, None));
    }
    Ok(match Form::read(text).map_err(Failure::usage)? {
        Form::Account(account) => (Target::Account(account), None),
        Form::Transaction(hash) => (Target::Transaction(hash), None),
        Form::Handle(handle) => (Target::Handle(handle), None),
        Form::Ens(name) => (Target::Name(name), None),
        Form::Label(name) => (Target::Label(name), None),
        Form::Block(block) => (Target::Block, Some(block)),
    })
}

/// A `<after>..<to>` range. Either end may be left out: the start is then
/// where the command starts by itself, and the end the block in `--block`.
pub(crate) fn range(text: &str) -> Result<(Option<BlockAt>, Option<BlockAt>), Failure> {
    let wrong = || {
        Failure::usage(format!(
            "{} is not a range of blocks, such as 4317225..4317230 or -20..latest",
            words::quoted(text)
        ))
    };
    let (after, to) = text.split_once("..").ok_or_else(wrong)?;
    let end = |text: &str| match text {
        "" => Ok(None),
        text => BlockAt::read(text).map(Some).ok_or_else(wrong),
    };
    Ok((end(after)?, end(to)?))
}

#[cfg(test)]
mod tests {
    use ethm_providers::BlockRef;

    use super::*;

    fn number(number: u64) -> BlockAt {
        BlockRef::Number(number).into()
    }

    /// The rest is in `ethm_query::Target`, which reads them all.
    #[test]
    fn a_target_that_is_a_block_says_which() {
        let read = |text: &str| target(text).ok();
        let block = |block| Some((Target::Block, Some(block)));
        assert_eq!(read("4317229"), block(number(4_317_229)));
        assert_eq!(read("4,317,229"), block(number(4_317_229)));
        assert_eq!(read("latest"), block(BlockRef::Latest.into()));
        assert_eq!(read("latest-10"), block(BlockAt::Back(10)));
        assert_eq!(read("block"), Some((Target::Block, None)));
        assert_eq!(
            read("Vitalik.eth"),
            Some((Target::Name("vitalik.eth".into()), None))
        );
        assert!(read("fixtures/blocks/x.json").is_none());
    }

    /// A block before the newest one starts with a dash, as an option does.
    #[test]
    fn a_block_before_the_newest_is_no_option() {
        let read = |line: &str| Cli::try_parse_from(line.split(' ')).map_err(|it| it.to_string());
        for line in [
            "ethm show USDC --block -10",
            "ethm call USDC name --block latest-10",
            "ethm --block -10 tail",
        ] {
            assert_eq!(read(line).unwrap().globals.block, Some(BlockAt::Back(10)));
        }
        let Command::Read(Reading::Logs { from, to, .. }) =
            read("ethm logs USDC --from -50 --to -5").unwrap().command
        else {
            panic!("that is `logs`");
        };
        assert_eq!(
            (from, to),
            (Some(BlockAt::Back(50)), Some(BlockAt::Back(5)))
        );
        let Command::Read(Reading::Diff { range, writes, .. }) =
            read("ethm diff USDC -20..latest --writes").unwrap().command
        else {
            panic!("that is `diff`");
        };
        assert_eq!((range.as_deref(), writes), (Some("-20..latest"), true));
    }

    #[test]
    fn ranges_slots_and_times_are_read_or_refused_whole() {
        let ends = |text: &str| range(text).ok();
        assert_eq!(ends("5..9"), Some((Some(number(5)), Some(number(9)))));
        assert_eq!(ends("5.."), Some((Some(number(5)), None)));
        assert_eq!(ends("..latest"), Some((None, Some(BlockAt::default()))));
        let back = |blocks| Some(BlockAt::Back(blocks));
        assert_eq!(ends("-20..-5"), Some((back(20), back(5))));
        assert_eq!(ends("latest-20.."), Some((back(20), None)));
        for bad in ["5", "a..b", "5...9", "5..-", "--..5", "--nothing"] {
            assert!(ends(bad).is_none(), "{bad}");
        }
        assert_eq!(slot_check("5=owner"), Ok((U256::from(5), "owner".into())));
        assert_eq!(slot_check("0x10=a=b"), Ok((U256::from(16), "a=b".into())));
        assert!(slot_check("owner").is_err() && slot_check("5=").is_err());
        let of_usdc = |output| Ok((output, "USDC".to_owned()));
        assert_eq!(
            unit("amountOut=USDC"),
            of_usdc(OutputSelector::Name("amountOut".into()))
        );
        assert_eq!(unit("0=USDC"), of_usdc(OutputSelector::Index(0)));
        assert!(unit("amountOut").is_err() && unit("=USDC").is_err() && unit("a=").is_err());
        assert_eq!(duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(duration("0"), Ok(Duration::ZERO));
        assert_eq!(duration("1d"), Ok(Duration::from_secs(86_400)));
        for bad in ["90", "s", "1w", "d", "18446744073709551615h"] {
            assert!(duration(bad).is_err(), "{bad}");
        }
        for (text, blocks) in [
            ("50", Last::Blocks(50)),
            ("1,000", Last::Blocks(1_000)),
            ("10m", Last::Seconds(600)),
            ("1d", Last::Seconds(86_400)),
            ("7d", Last::Seconds(604_800)),
            ("30d", Last::Seconds(2_592_000)),
        ] {
            assert_eq!(last(text), Ok(blocks), "{text}");
        }
        assert!(last("0").is_err() && last("0d").is_err() && last("500ms").is_err());
        assert_eq!(field("to=a=b"), Ok(("to".into(), "a=b".into())));
        assert!(field("to").is_err() && field("=1").is_err() && field("to=").is_err());
        assert_eq!(lines("10-60"), Ok((10, 60)));
        assert!(lines("0-5").is_err() && lines("9-5").is_err());
    }
}
