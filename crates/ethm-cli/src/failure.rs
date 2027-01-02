//! Why a command did not succeed.

use std::fmt::Display;

use ethm_daemon::ConnectError;
use ethm_query::{Failed, FailedKind};
use ethm_registry::RegistryError;
use ethm_state::Chain;

use crate::words;

/// A failure, with the exit code that says which kind.
#[derive(Clone, Debug)]
pub(crate) struct Failure {
    pub(crate) exit: u8,
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) hint: &'static str,
}

impl Failure {
    /// Every failure is made here, so every message is escaped once: no
    /// byte from a file, a node or an argument reaches stderr or a JSON
    /// string as a control character or a new line.
    fn new(exit: u8, code: &'static str, message: &str, hint: &'static str) -> Self {
        Self {
            exit,
            code,
            message: words::escaped(message),
            hint,
        }
    }

    /// The failure as a terminal shows it.
    pub(crate) fn text(&self) -> String {
        format!("error: {}\nhint: {}", self.message, self.hint)
    }

    /// The same of one chain among several.
    pub(crate) fn on(self, chain: ethm_providers::ChainId) -> Self {
        let message = format!("{chain}: {}", self.message);
        Self { message, ..self }
    }

    pub(crate) fn usage(message: String) -> Self {
        Self::new(2, "usage", &message, "ethm <command> --help")
    }

    /// The failure as the caller of a tool reads it, who has no `--help`.
    pub(crate) fn for_tool(self) -> Self {
        let hint = match self.exit {
            2 => "the tool's input schema says what it takes",
            _ => self.hint,
        };
        Self { hint, ..self }
    }

    pub(crate) fn strict(message: String) -> Self {
        Self::new(
            3,
            "strict",
            &message,
            "the answer is complete; drop --strict to accept it",
        )
    }

    pub(crate) fn check(error: impl Display) -> Self {
        Self::new(
            4,
            "check_failed",
            &error.to_string(),
            "the data does not pass its check; nothing from it was printed",
        )
    }

    pub(crate) fn no_commitment(number: u64, chain: Chain) -> Self {
        Self::check(format!(
            "block {number} is after the {chain} fork, and its header commits to no change list"
        ))
    }

    pub(crate) fn contradiction(message: String) -> Self {
        Self::new(
            4,
            "layout_contradiction",
            &message,
            "the contract's own data shows the layout wrong; its names are not printed",
        )
    }

    pub(crate) fn slot_mismatch(message: String) -> Self {
        Self::new(
            4,
            "slot_mismatch",
            &message,
            "the contract runs another layout than the one you read; `ethm source <contract> --layout` has the deployed one",
        )
    }

    pub(crate) fn daemon(message: &str) -> Self {
        Self::new(
            5,
            "daemon",
            message,
            "`ethm _daemon` runs it in the foreground and says more",
        )
    }

    pub(crate) fn missing(message: String) -> Self {
        Self::new(5, "not_available", &message, "check the path")
    }

    /// How grave it is among those of several chains, the gravest first: a check
    /// that failed, then a policy, then what could not be answered. What a node
    /// does not have comes last.
    pub(crate) fn rank(&self) -> usize {
        const GRAVEST: [u8; 6] = [4, 3, 1, 2, 6, 5];
        let at = GRAVEST.iter().position(|exit| *exit == self.exit);
        at.unwrap_or(GRAVEST.len())
    }

    /// Whether a JSON answer holds the error alone. Data that failed a check
    /// is not handed to a program that may not read `ok`.
    pub(crate) fn withholds(&self) -> bool {
        self.exit == 4
    }

    /// Some calls of a batch have no answer, and the others are printed.
    pub(crate) fn of_batch(is_usage: bool, message: &str) -> Self {
        match is_usage {
            true => Self::usage(message.into()),
            false => Self::new(
                5,
                "not_available",
                message,
                "the other answers stand; ask again, or name another node with --rpc",
            ),
        }
    }

    /// The time that was given ran out.
    pub(crate) fn late(within: std::time::Duration) -> Self {
        Self::new(
            5,
            "timeout",
            &format!("there was no answer in {within:?}"),
            "ask again: what was found out since is kept; or give it longer with --timeout, or another node with --rpc",
        )
    }

    /// The chain has no header that this program can check.
    pub(crate) fn no_proof(chain: ethm_providers::ChainId) -> Self {
        Self::new(
            5,
            "not_available",
            &format!("no header of {chain} is trusted here"),
            "`ethm show` and `ethm call` say what a node says",
        )
    }

    pub(crate) fn no_topic(message: String) -> Self {
        Self::new(5, "not_available", &message, "ethm skills list")
    }
}

impl From<RegistryError> for Failure {
    fn from(error: RegistryError) -> Self {
        if error.is_missing() {
            Self::missing(error.to_string())
        } else {
            Self::check(error)
        }
    }
}

impl From<Failed> for Failure {
    fn from(failed: Failed) -> Self {
        let (exit, code, hint) = match failed.kind {
            FailedKind::Usage => (2, "usage", "ethm <command> --help"),
            FailedKind::Check => return Self::check(failed.message),
            FailedKind::Missing => (
                5,
                "not_available",
                "the node does not have it; try a newer block, or another node with --rpc",
            ),
            FailedKind::TooOld => (
                5,
                "not_available",
                "old state takes a node that keeps all of it: --rpc <archive-node>",
            ),
            FailedKind::Busy => (
                5,
                "rate_limited",
                "wait a moment, or name a node of your own with --rpc <url>",
            ),
            FailedKind::Unreached => (
                5,
                "unreachable",
                "try again, or name another node with --rpc <url>",
            ),
            FailedKind::NoName => (
                5,
                "no_address",
                "check how the name is written, or give the address",
            ),
            FailedKind::NoSource => (
                5,
                "not_available",
                "`ethm source <contract>` lists the files there are; what you built yourself is found in the directory of its project",
            ),
            FailedKind::RefExpired => (
                6,
                "ref_expired",
                "run the command that printed it again, for a new handle",
            ),
            FailedKind::RefReorged => (
                6,
                "ref_reorged",
                "it is not part of the chain any more; look at the new blocks",
            ),
            FailedKind::Session => (
                5,
                "session_unreadable",
                "its handles are not given to other things; repair or remove the file, or use another --session",
            ),
            FailedKind::Internal => (1, "internal", "this is a bug in ethm"),
        };
        Self::new(exit, code, &failed.message, hint)
    }
}

impl From<ConnectError> for Failure {
    fn from(error: ConnectError) -> Self {
        Self::daemon(&error.to_string())
    }
}

/// A failure, and whether the answer was already written when it happened.
pub(crate) enum Reported {
    /// Nothing was written: the error is the whole answer.
    Before(Failure),
    /// The answer is on stdout. With `--json` the error is in that object.
    After(Failure),
}

impl<T: Into<Failure>> From<T> for Reported {
    fn from(failure: T) -> Self {
        Self::Before(failure.into())
    }
}
