//! The argument grammar.

use std::{path::PathBuf, time::Duration};

use alloy_primitives::{Address, B256, U256};
use clap::{Parser, Subcommand, ValueEnum};
use ethm_core::Class;
use ethm_daemon::Target;
use ethm_providers::{BlockRef, ChainId};
use ethm_state::BlockId;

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

#[derive(Subcommand)]
pub(crate) enum Command {
    #[command(flatten)]
    Read(Reading),
    /// What an agent needs to know to use this program, for this version.
    Skills {
        #[command(subcommand)]
        command: Skills,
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
}

/// A question about a chain, answered through the daemon.
#[derive(Subcommand)]
pub(crate) enum Reading {
    /// What is this? A contract, a wallet, a transaction or a block, by what
    /// a node says of it.
    Show {
        /// An address, a hash, a block number, `latest`, `finalized`, an ENS
        /// name, a label or a handle. `block` is the one in `--block`.
        target: String,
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
        #[arg(required_unless_present = "batch", conflicts_with = "batch")]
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
        /// An output that is an amount of a token, such as `amountOut=USDC`.
        /// Repeatable.
        #[arg(long, value_name = "OUTPUT=TOKEN", value_parser = unit)]
        unit: Vec<(String, String)>,
        /// One call on each line of a file, or of stdin: the contract, the
        /// function and its arguments. All go out together.
        #[arg(long, value_name = "FILE", num_args = 0..=1, default_missing_value = "-")]
        batch: Option<PathBuf>,
        #[command(flatten)]
        named: Named,
    },
    /// What happened since the last look? Each session has its own place.
    Tail {
        /// Only these contracts. Without any, every write of each block.
        contracts: Vec<String>,
        /// Start at this block, whatever was read before.
        #[arg(long, value_name = "BLOCK")]
        from: Option<u64>,
        /// Keep running and print each new block as it comes.
        #[arg(long)]
        follow: bool,
        /// Only writes of one class. The counts stay those of all.
        #[arg(long, value_name = "CLASS")]
        only: Option<Only>,
        #[command(flatten)]
        given: Given,
    },
    /// What changed between two blocks, or in one recorded block.
    Diff {
        /// A contract, or a block recorded by `cargo xtask record`.
        target: String,
        /// `<after>..<to>`: from the end of one block to the end of another.
        #[arg(value_name = "BLOCK..BLOCK")]
        range: Option<String>,
        /// The last N blocks.
        #[arg(long, value_name = "N", conflicts_with = "range")]
        last: Option<u64>,
        /// Only this transaction of a recorded block: its index, or its hash.
        #[arg(long, value_name = "INDEX|HASH")]
        tx: Option<String>,
        #[command(flatten)]
        given: Given,
    },
    /// What is proven of this? The code, the named storage and the recent
    /// writes of a contract, or everything behind a handle, step by step.
    Inspect {
        /// A contract, or a handle such as @w1.
        target: String,
        #[command(flatten)]
        given: Given,
    },
    /// Why did this move? A contract's own function, run here on checked
    /// state, with the writes that moved its answer; or one write, with the
    /// transaction behind it.
    Why {
        /// A contract, or a handle: a View such as @v1, or a write such as
        /// @w1.
        target: String,
        /// The function, as `balanceOf(address)(uint256)`. Its name alone is
        /// enough when the contract has verified source.
        #[arg(value_name = "FUNCTION")]
        function: Option<String>,
        /// The function's arguments. @c1 stands for its address.
        #[arg(value_name = "ARGUMENT", allow_negative_numbers = true)]
        args: Vec<String>,
        #[command(flatten)]
        given: Given,
    },
    /// The verified source of the code a contract runs.
    Source {
        /// The contract.
        contract: String,
        /// One file: its path, or the end of it.
        #[arg(long, value_name = "PATH", group = "part")]
        file: Option<String>,
        /// The ABI.
        #[arg(long, group = "part")]
        abi: bool,
        /// The storage layout, as an EIP-8317 file with `--json`.
        #[arg(long, group = "part")]
        layout: bool,
        /// Only these lines of the file.
        #[arg(long, value_name = "FROM-TO", requires = "file", value_parser = lines)]
        lines: Option<(usize, usize)>,
    },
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
#[derive(clap::Args)]
pub(crate) struct Given {
    /// Add a Layout File (EIP-8317). Evidence is read from
    /// `<name>.envelope.json` beside it. Repeatable.
    #[arg(long, value_name = "FILE")]
    pub(crate) layout: Vec<PathBuf>,
}

/// Names a reader brings to a command that shows what a node says.
#[derive(clap::Args)]
pub(crate) struct Named {
    /// Read the names of functions, events and errors from a JSON ABI or a
    /// build artifact.
    #[arg(long, value_name = "FILE")]
    pub(crate) abi: Option<PathBuf>,
}

/// What every command takes.
#[derive(Clone, clap::Args)]
#[command(next_help_heading = "Global options")]
pub(crate) struct Globals {
    /// mainnet, base, arbitrum, optimism, sepolia, hoodi, local or a chain id.
    /// [env: ETHM_CHAIN, or ETHM_NETWORK] [default: that of --rpc, or mainnet]
    #[arg(long, visible_alias = "network", global = true, value_name = "NAME")]
    pub(crate) chain: Option<ChainId>,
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
    /// The block to read at: a number, `latest`, `finalized` or a hash.
    #[arg(long, global = true, value_name = "BLOCK", value_parser = block_id)]
    pub(crate) block: Option<BlockId>,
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
    /// How long the whole command may take: `500ms`, `10s`, `2m`. `show` and
    /// `call` take 10s when it is not given, and what proves takes its time.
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
    /// who started it chose what to trust, so a call can neither name another
    /// node nor change a policy.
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
            chain: call.chain.or(self.chain),
            session: call.session.or_else(|| self.session.clone()),
            block: call.block.or(self.block),
            strict: self.strict.or(call.strict),
            verify: self.verify || call.verify,
            delta: call.delta || self.delta,
            all: call.all || self.all,
            ..self.clone()
        })
    }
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

fn unit(text: &str) -> Result<(String, String), String> {
    let parts = text.split_once('=');
    let (output, token) = parts.ok_or("write it as <output>=<token>, such as amountOut=USDC")?;
    if output.is_empty() || token.is_empty() {
        return Err("an output and a token are both needed".into());
    }
    Ok((output.into(), token.into()))
}

fn lines(text: &str) -> Result<(usize, usize), String> {
    text.split_once('-')
        .and_then(|(from, to)| Some((from.parse().ok()?, to.parse().ok()?)))
        .filter(|(from, to)| *from > 0 && from <= to)
        .ok_or_else(|| "write it as <first>-<last>, such as 10-60".into())
}

fn block_id(text: &str) -> Result<BlockId, String> {
    match text {
        "latest" => Ok(BlockId::Latest),
        "finalized" => Ok(BlockId::Finalized),
        _ => match ethm_query::block_ref(text) {
            Some(BlockRef::Number(number)) => Ok(BlockId::Number(number)),
            _ if text.len() == 66 => text
                .parse()
                .map(BlockId::Hash)
                .map_err(|_| "not a block hash".into()),
            _ => Err("a block is a number, `latest`, `finalized` or a 0x hash".into()),
        },
    }
}

fn duration(text: &str) -> Result<Duration, String> {
    let digits = text.trim_end_matches(|letter: char| letter.is_ascii_alphabetic());
    let number: u64 = digits
        .parse()
        .map_err(|_| "a time is a number with a unit, such as 90s, 60m or 2h")?;
    let ms = match &text[digits.len()..] {
        "" if number == 0 => 0,
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return Err("a time has the unit ms, s, m or h".into()),
    };
    number
        .checked_mul(ms)
        .map(Duration::from_millis)
        .ok_or_else(|| "that time is too long".into())
}

/// What a user pointed at, with the block when it is one.
///
/// A 32-byte hash is always a transaction's. A block hash goes in `--block`,
/// so no answer is about another thing than the one that was meant.
pub(crate) fn target(text: &str) -> Result<(Target, Option<BlockId>), Failure> {
    if text.starts_with('@') {
        return Ok((Target::Handle(text.into()), None));
    }
    if text == "block" {
        return Ok((Target::Block, None));
    }
    if text.starts_with("0x") || text.starts_with("0X") {
        let found = match text.len() {
            42 => text.parse::<Address>().ok().map(Target::Account),
            66 => text.parse::<B256>().ok().map(Target::Transaction),
            _ => None,
        };
        return found.map(|found| (found, None)).ok_or_else(|| {
            Failure::usage(format!(
                "{} is not an address of 20 bytes or a transaction hash of 32",
                words::quoted(text)
            ))
        });
    }
    if let Ok(block) = block_id(text) {
        return Ok((Target::Block, Some(block)));
    }
    if is_name(text) {
        return Ok((Target::Name(text.to_ascii_lowercase()), None));
    }
    if is_label(text) {
        return Ok((Target::Label(text.into()), None));
    }
    Err(Failure::usage(format!(
        "{} is not an address, a hash, a block, an ENS name, a label or a handle",
        words::quoted(text)
    )))
}

/// Whether text has the form of a Label: one word.
fn is_label(text: &str) -> bool {
    let is_word = |it: char| it.is_ascii_alphanumeric() || it == '-' || it == '_';
    text.starts_with(|it: char| it.is_ascii_alphanumeric()) && text.chars().all(is_word)
}

/// Whether text has the form of an ENS name, and not that of a file. Names
/// outside ASCII have rules this program does not know, and hashing one by
/// other rules would find somebody else.
fn is_name(text: &str) -> bool {
    text.is_ascii()
        && text.contains('.')
        && !text.contains('/')
        && !text.ends_with(".json")
        && !text.starts_with('.')
        && !text.ends_with('.')
}

/// A `<after>..<to>` range. Either end may be left out: the start is then
/// the session's last look, and the end the block in `--block`.
pub(crate) fn range(text: &str) -> Result<(Option<u64>, Option<BlockId>), Failure> {
    let wrong = || {
        Failure::usage(format!(
            "{} is not a range of blocks, such as 4317225..4317230",
            words::quoted(text)
        ))
    };
    let (after, to) = text.split_once("..").ok_or_else(wrong)?;
    let after = match after {
        "" => None,
        number => Some(number.parse().map_err(|_| wrong())?),
    };
    let to = match to {
        "" => None,
        block => Some(block_id(block).map_err(|_| wrong())?),
    };
    Ok((after, to))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_is_read_by_its_form_alone() {
        let hash = format!("0x{}", "ab".repeat(32));
        let account = format!("0x{}", "ab".repeat(20));
        let read = |text: &str| target(text).ok();
        assert_eq!(
            read(&hash),
            Some((Target::Transaction(B256::repeat_byte(0xab)), None))
        );
        assert_eq!(
            read(&account),
            Some((Target::Account(Address::repeat_byte(0xab)), None))
        );
        assert_eq!(
            read("4317229"),
            Some((Target::Block, Some(BlockId::Number(4_317_229))))
        );
        assert_eq!(read("latest"), Some((Target::Block, Some(BlockId::Latest))));
        assert_eq!(read("@w3"), Some((Target::Handle("@w3".into()), None)));
        assert_eq!(
            read("vitalik.eth"),
            Some((Target::Name("vitalik.eth".into()), None))
        );
        assert_eq!(read("USDC"), Some((Target::Label("USDC".into()), None)));
        for bad in [
            "",
            "0x12",
            "a b",
            "-1",
            "a/b.eth",
            "x.json",
            "vitalık.eth",
            &hash[..65],
        ] {
            assert!(read(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn ranges_slots_and_times_are_read_or_refused_whole() {
        let ends = |text: &str| range(text).ok();
        assert_eq!(ends("5..9"), Some((Some(5), Some(BlockId::Number(9)))));
        assert_eq!(ends("5.."), Some((Some(5), None)));
        assert_eq!(ends("..latest"), Some((None, Some(BlockId::Latest))));
        for bad in ["5", "a..b", "5...9", "latest..5"] {
            assert!(ends(bad).is_none(), "{bad}");
        }
        assert_eq!(slot_check("5=owner"), Ok((U256::from(5), "owner".into())));
        assert_eq!(slot_check("0x10=a=b"), Ok((U256::from(16), "a=b".into())));
        assert!(slot_check("owner").is_err() && slot_check("5=").is_err());
        let is_usdc = |found: (String, String)| found == ("amountOut".into(), "USDC".into());
        assert!(unit("amountOut=USDC").is_ok_and(is_usdc));
        assert!(unit("amountOut").is_err() && unit("=USDC").is_err() && unit("a=").is_err());
        assert_eq!(duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(duration("0"), Ok(Duration::ZERO));
        for bad in ["90", "s", "1d", "18446744073709551615h"] {
            assert!(duration(bad).is_err(), "{bad}");
        }
        assert_eq!(lines("10-60"), Ok((10, 60)));
        assert!(lines("0-5").is_err() && lines("9-5").is_err());
    }
}
