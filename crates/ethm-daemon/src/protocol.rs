//! What the CLI and the daemon say to each other: one JSON object per line.
//!
//! Both ends are the same binary, so the shapes are free to change with it.
//! Only [`Request::Hello`] and [`Reply::Mismatch`] have to stay readable by
//! every version, because they are how two versions find out.

use std::path::PathBuf;

use alloy_primitives::{B256, Bytes};
use ethm_providers::{ChainId, NodeChoice};
use ethm_query::{
    BlockAt, Calls, DiffAsked, Failed, LogsAsked, ResolvedName, SimAsked, SourceWant, TailAsked,
    WhyAsked,
    proven::{self, BlockLine, Thing},
};
use ethm_registry::SnapshotId;
use ethm_state::{Chain, Endpoints, HeadTrust};
use serde::{Deserialize, Serialize};

/// The version of the shapes below.
pub const PROTOCOL: u32 = 12;

/// One request of the CLI.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// The first line on every connection.
    Hello {
        /// The sender's [`PROTOCOL`].
        protocol: u32,
        /// The sender's build.
        build: String,
        /// How long the daemon may be idle, when the user said so.
        idle_ms: Option<u64>,
    },
    /// Reads something on the proven path.
    Read(Box<Read>),
    /// Asks a node, and takes its word.
    Ask(Box<Query>),
    /// Asks which chain a node is on.
    ChainOf(NodeChoice),
    /// Gives handles to what was printed of the last answer.
    Mint {
        /// The session they belong to.
        session: String,
        /// The chain the things are on.
        #[serde(rename = "network")]
        chain: ChainId,
        /// The things, in the order they were printed.
        things: Vec<Thing>,
        /// The ENS names that accounts in the question were given by.
        resolved: Vec<ResolvedName>,
    },
    /// Asks about the daemon.
    Status,
    /// Stops the daemon.
    Stop,
}

/// A question for the told path.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Query {
    /// The session.
    pub session: String,
    /// The node to ask. It says which chain this is about.
    pub node: NodeChoice,
    /// A node on mainnet for ENS, when this is about another chain.
    pub ens: Option<NodeChoice>,
    /// The block to answer at.
    pub at: BlockAt,
    /// The ABIs the user gave, the first one first.
    pub abis: Vec<GivenFile>,
    /// The project whose artifacts and deployments are looked at.
    pub project: Option<PathBuf>,
    /// How long the one who asks waits, in milliseconds.
    pub within_ms: Option<u64>,
    /// What is asked.
    pub question: Question,
}

/// A file the user gave, as bytes: the daemon may not see the same files.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GivenFile {
    /// Its name.
    pub name: String,
    /// What is in it.
    pub bytes: Bytes,
}

/// What the told path answers.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// What is this?
    Show {
        /// It as the user wrote it.
        target: String,
        /// How many of the last transactions of a wallet. None is the usual
        /// few.
        history: Option<usize>,
    },
    /// What is in the block of [`Query::at`]?
    Block,
    /// What do these functions return?
    Call {
        /// The calls.
        asked: Calls,
        /// Where the state comes from that proves it, when that is asked for.
        proofs: Option<Endpoints>,
    },
    /// What would these transactions do?
    Sim {
        /// The transactions, and what is taken to be another than it is.
        asked: SimAsked,
        /// Where the state comes from that they start on, when it is to be
        /// proven.
        proofs: Option<Endpoints>,
    },
    /// What does this handle of a simulation name? It is run again.
    Simulation {
        /// The handle.
        handle: String,
        /// The same as for [`Question::Sim`].
        proofs: Option<Endpoints>,
    },
    /// What moved a View, or why did a transaction revert?
    Why(WhyAsked),
    /// What does this handle of an event name?
    Event {
        /// The handle.
        handle: String,
        /// Where the header and the receipts of its block come from, when it
        /// is to be proven.
        proofs: Option<Endpoints>,
    },
    /// What did these contracts emit?
    Logs {
        /// Which contracts and events, and what to make of them.
        asked: LogsAsked,
        /// Where the headers and receipts come from that prove it, when that is
        /// asked for.
        proofs: Option<Endpoints>,
    },
    /// What happened in the last blocks?
    Tail {
        /// Around which accounts, and in which blocks. The session's place is
        /// used and moved.
        asked: TailAsked,
        /// How long to wait for a new block when there is none.
        wait_ms: u64,
    },
    /// What changed of a contract between two blocks?
    Diff(DiffAsked),
    /// What is the source of the code that a contract runs?
    Source {
        /// The contract, as the user wrote it.
        contract: String,
        /// Which part of it.
        want: SourceWant,
    },
}

/// A question for the proven path, and where its proofs come from.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Read {
    /// The session.
    pub session: String,
    /// Where its data comes from.
    pub endpoints: Endpoints,
    /// The registry to look layouts up in.
    pub registry: Option<RegistryAt>,
    /// Whether it goes beside an answer that a node gave. Then no trusted head
    /// is waited for: the one at hand is used, or none.
    pub is_beside: bool,
    /// What is asked.
    pub question: proven::Question,
}

/// A registry as the user names it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RegistryAt {
    /// An absolute path or an `http(s)://` URL.
    pub at: String,
    /// The snapshot to read, by the hash of its file. Without it, the newest
    /// one is read, and one from a URL is not believed on any name.
    pub root: Option<B256>,
}

/// One reply of the daemon.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// The builds match.
    Welcome,
    /// They do not, and this daemon stops now.
    Mismatch,
    /// What a verb read.
    Answer {
        /// The answer.
        answer: proven::Answer,
        /// Why the head it was read under is not the newest trusted one,
        /// when it should have been.
        problem: Option<String>,
    },
    /// What a node said.
    Told(Box<ethm_query::Answer>),
    /// The chain a node is on.
    ChainOf(ChainId),
    /// A handle for each thing, in the order they were sent.
    Minted(Vec<String>),
    /// The answer to `daemon status`.
    Status(Box<Status>),
    /// The daemon stops.
    Stopped,
    /// There is no answer.
    Failed(Failed),
}

/// The answer to `daemon status`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    /// The daemon's [`PROTOCOL`].
    pub protocol: u32,
    /// Its build.
    pub build: String,
    /// Its process id.
    pub pid: u32,
    /// Seconds since it started.
    pub uptime: u64,
    /// How long it may be idle, in milliseconds. 0 is for ever.
    pub idle_ms: u64,
    /// The sessions it holds.
    pub sessions: Vec<SessionLine>,
    /// The chains it reads.
    #[serde(rename = "networks")]
    pub chains: Vec<ChainLine>,
    /// The nodes whose word it takes.
    pub nodes: Vec<NodeLine>,
    /// The registries its answers took layouts from.
    pub registries: Vec<RegistryLine>,
}

/// One node of the told path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeLine {
    /// The chain it is on.
    #[serde(rename = "network")]
    pub chain: ChainId,
    /// Its scheme and host.
    pub node: String,
}

/// One session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionLine {
    /// Its name.
    pub name: String,
    /// The handles it holds.
    pub handles: usize,
}

/// One chain as the daemon reads it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChainLine {
    /// The chain.
    #[serde(rename = "network")]
    pub chain: Chain,
    /// What serves it, with no secret in it.
    pub backend: String,
    /// The head, or why there is none.
    pub head: Result<BlockLine, String>,
    /// How headers are trusted.
    pub trust: HeadTrust,
    /// Why they are not, when they should be.
    pub problem: Option<String>,
    /// The bytes kept on disk.
    pub store: u64,
}

/// A registry in `daemon status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryLine {
    /// The directory, or the scheme and host.
    pub name: String,
    /// The snapshot in use, or why there is none.
    pub snapshot: Result<SnapshotId, String>,
    /// Whether the user has reason to believe it: it is their own directory,
    /// or they gave its root. Else no name from it has a grade, and its
    /// delegation rules are not used.
    pub vouched: bool,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// `daemon status --json` prints a [`Status`] as it is, so a [`Chain`] is
    /// still a `network` to whoever reads that.
    #[test]
    fn a_chain_is_a_network_on_the_wire() {
        let mint = Request::Mint {
            session: "default".into(),
            chain: Chain::Hoodi.into(),
            things: Vec::new(),
            resolved: Vec::new(),
        };
        let sent =
            json!({ "session": "default", "network": "hoodi", "things": [], "resolved": [] });
        assert_eq!(
            serde_json::to_value(&mint).unwrap(),
            json!({ "mint": sent })
        );

        let status = json!({
            "protocol": PROTOCOL, "build": "", "pid": 1, "uptime": 0, "idle_ms": 0,
            "sessions": [], "registries": [],
            "nodes": [{ "network": "base", "node": "https://node.example" }],
            "networks": [{
                "network": "hoodi", "backend": "node", "head": { "Err": "none" },
                "trust": HeadTrust::Unchecked, "problem": null, "store": 0,
            }],
        });
        let read: Status = serde_json::from_value(status.clone()).unwrap();
        assert_eq!(read.chains[0].chain, Chain::Hoodi);
        assert_eq!(serde_json::to_value(&read).unwrap(), status);
    }
}
