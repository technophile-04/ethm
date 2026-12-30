//! One reader's memory: handles, baselines and cursors.
//!
//! Everything a session's answers depend on besides the chain is here, and
//! nothing here is shared. A session is written to disk after every request
//! that changed it, so a daemon that was idle and stopped loses nothing.

use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::Path,
};

use alloy_primitives::{B256, Bytes, U256};
use ethm_state::Network;
use serde::{Deserialize, Serialize};

use crate::protocol::{Cursor, Failed, FailedKind, Thing};

/// The most handles of one kind. The one that was unused longest goes first.
const MAX_HANDLES: usize = 10_000;

/// What a handle names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Held {
    network: Network,
    thing: Thing,
    /// The session's clock when it was last printed or used.
    used: u64,
}

/// The handles of one kind. Numbers only go up, and none is used twice.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Table {
    /// The last number given.
    last: u32,
    held: BTreeMap<u32, Held>,
    /// The number of each thing, made again when the session is read.
    #[serde(skip)]
    numbers: HashMap<(Network, B256), u32>,
}

/// What a thing is, whatever is known about it. A write keeps its handle
/// when a layout gives it a name.
fn key(thing: &Thing) -> B256 {
    match thing {
        Thing::Account(account) => account.into_word(),
        Thing::Transaction(hash) => *hash,
        Thing::Write(fact) => alloy_primitives::keccak256(
            [
                fact.at.block_hash.as_slice(),
                &fact.at.idx.to_be_bytes(),
                fact.account.as_slice(),
                &[fact.kind.tag()],
                &fact
                    .storage()
                    .map_or(U256::ZERO, |storage| storage.slot)
                    .to_be_bytes::<32>(),
            ]
            .concat(),
        ),
    }
}

impl Table {
    fn index(&mut self) {
        self.numbers = self
            .held
            .iter()
            .map(|(number, held)| ((held.network, key(&held.thing)), *number))
            .collect();
    }

    fn give(&mut self, network: Network, thing: Thing, now: u64) -> u32 {
        let key = (network, key(&thing));
        let held = Held {
            network,
            thing,
            used: now,
        };
        if let Some(number) = self.numbers.get(&key) {
            self.held.insert(*number, held);
            return *number;
        }
        self.last += 1;
        self.held.insert(self.last, held);
        self.numbers.insert(key, self.last);
        if self.held.len() > MAX_HANDLES
            && let Some(oldest) = self
                .held
                .iter()
                .min_by_key(|(number, held)| (held.used, **number))
                .map(|(number, _)| *number)
            && let Some(gone) = self.held.remove(&oldest)
        {
            self.numbers.remove(&(gone.network, self::key(&gone.thing)));
        }
        self.last
    }
}

/// Where a session last looked at something with `--delta`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub(crate) at: Cursor,
    /// The values seen there, by a name of the verb's own.
    pub(crate) values: BTreeMap<String, Bytes>,
}

/// One session.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Session {
    clock: u64,
    accounts: Table,
    transactions: Table,
    writes: Table,
    /// How far each `tail` has read.
    cursors: BTreeMap<String, Cursor>,
    /// By verb and target.
    marks: BTreeMap<String, Mark>,
    /// The code each account ran when it was last shown, with the block.
    ran: BTreeMap<String, (u64, B256)>,
    #[serde(skip)]
    changed: bool,
}

/// Whether a name can be a session's. It becomes a file name.
pub(crate) fn check_name(name: &str) -> Result<(), Failed> {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._-".contains(&byte);
    if (1..=64).contains(&name.len()) && name.bytes().all(plain) && !name.starts_with('.') {
        return Ok(());
    }
    Err(usage(
        "a session name is 1 to 64 letters, digits, dots, dashes and underscores, and does not start with a dot",
    ))
}

pub(crate) fn usage(message: impl Into<String>) -> Failed {
    Failed {
        kind: FailedKind::Usage,
        message: message.into(),
    }
}

impl Session {
    /// The session in a file, or a new one. A file that cannot be read back
    /// is kept beside, so nothing is lost without a trace.
    pub(crate) fn open(file: &Path) -> Self {
        let Ok(bytes) = fs::read(file) else {
            return Self::default();
        };
        let mut session: Self = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
            let _ = fs::rename(file, file.with_extension("unreadable"));
            Self::default()
        });
        for table in [
            &mut session.accounts,
            &mut session.transactions,
            &mut session.writes,
        ] {
            table.index();
        }
        session
    }

    /// Writes the session when it changed.
    pub(crate) fn save(&mut self, file: &Path) -> io::Result<()> {
        if !self.changed {
            return Ok(());
        }
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let part = file.with_extension("part");
        fs::write(&part, serde_json::to_vec(self)?)?;
        fs::rename(part, file)?;
        self.changed = false;
        Ok(())
    }

    pub(crate) fn handles(&self) -> usize {
        self.accounts.held.len() + self.transactions.held.len() + self.writes.held.len()
    }

    /// Gives each thing its handle: the one it has, or the next number.
    pub(crate) fn mint(&mut self, network: Network, things: Vec<Thing>) -> Vec<String> {
        self.changed |= !things.is_empty();
        self.clock += 1;
        let now = self.clock;
        things
            .into_iter()
            .map(|thing| match thing {
                Thing::Account(_) => format!("@c{}", self.accounts.give(network, thing, now)),
                Thing::Transaction(_) => {
                    format!("@tx{}", self.transactions.give(network, thing, now))
                }
                Thing::Write(_) => format!("@w{}", self.writes.give(network, thing, now)),
            })
            .collect()
    }

    /// What a handle names. Whether its block still stands is the caller's
    /// question.
    pub(crate) fn resolve(&mut self, handle: &str, network: Network) -> Result<Thing, Failed> {
        let unknown = || {
            usage(format!(
                "no handle {handle} in this session: show, tail and diff print the ones there are"
            ))
        };
        let name = handle.strip_prefix('@').ok_or_else(unknown)?;
        let digits = name.trim_start_matches(|letter: char| letter.is_ascii_alphabetic());
        let kind = &name[..name.len() - digits.len()];
        let number: u32 = digits.parse().map_err(|_| unknown())?;
        let table = match kind {
            "c" => &mut self.accounts,
            "tx" => &mut self.transactions,
            "w" => &mut self.writes,
            "v" => {
                return Err(usage(
                    "this build has no Views, so no handle starts with @v",
                ));
            }
            _ => return Err(unknown()),
        };
        if number == 0 || number > table.last {
            return Err(unknown());
        }
        let Some(held) = table.held.get_mut(&number) else {
            return Err(Failed {
                kind: FailedKind::RefExpired,
                message: format!(
                    "{handle} was not used for so long that it expired: a session keeps {MAX_HANDLES} of a kind"
                ),
            });
        };
        if held.network != network {
            return Err(usage(format!(
                "{handle} is on {}, and this command reads {network}",
                held.network
            )));
        }
        self.clock += 1;
        held.used = self.clock;
        self.changed = true;
        Ok(held.thing.clone())
    }

    pub(crate) fn cursor(&self, tail: &str) -> Option<Cursor> {
        self.cursors.get(tail).copied()
    }

    pub(crate) fn set_cursor(&mut self, tail: String, cursor: Cursor) {
        self.changed |= self.cursors.insert(tail, cursor) != Some(cursor);
    }

    pub(crate) fn mark(&self, of: &str) -> Option<&Mark> {
        self.marks.get(of)
    }

    pub(crate) fn set_mark(&mut self, of: String, mark: Mark) {
        self.changed |= self.marks.insert(of, mark.clone()) != Some(mark);
    }

    /// Notes the code an account runs, and gives what the last look saw when
    /// that was other code. A look at an older block changes nothing.
    pub(crate) fn ran(
        &mut self,
        account: String,
        block: u64,
        code_hash: B256,
    ) -> Option<(u64, B256)> {
        let before = self.ran.get(&account).copied();
        if before.is_some_and(|(seen, _)| seen > block) {
            return None;
        }
        self.changed |= self.ran.insert(account, (block, code_hash)) != Some((block, code_hash));
        before.filter(|(_, ran)| *ran != code_hash)
    }
}

#[cfg(test)]
mod tests {
    use alloy_primitives::Address;

    use super::*;

    fn account(number: u64) -> Thing {
        Thing::Account(Address::from_word(U256::from(number).into()))
    }

    #[test]
    fn a_thing_keeps_its_handle_and_a_number_is_never_used_again() {
        let mut session = Session::default();
        let first = session.mint(Network::Hoodi, (0..3).map(account).collect());
        assert_eq!(first, ["@c1", "@c2", "@c3"]);
        assert_eq!(
            session.mint(Network::Hoodi, vec![account(1), account(9)]),
            ["@c2", "@c4"]
        );
        // The same address on another network is another account.
        assert_eq!(session.mint(Network::Sepolia, vec![account(1)]), ["@c5"]);
        assert_eq!(session.resolve("@c2", Network::Hoodi).unwrap(), account(1));
        let other = session.resolve("@c5", Network::Hoodi).unwrap_err();
        assert_eq!(other.kind, FailedKind::Usage);
        for unknown in ["@c0", "@c6", "@tx1", "@v1", "@x1", "@c", "c1", "@c1x", "@"] {
            let error = session.resolve(unknown, Network::Hoodi).unwrap_err();
            assert_eq!(error.kind, FailedKind::Usage, "{unknown}");
        }
    }

    #[test]
    fn the_handle_unused_for_longest_expires_and_says_so() {
        let mut session = Session::default();
        let all = MAX_HANDLES as u64;
        session.mint(Network::Hoodi, (0..all).map(account).collect());
        // The first one was just used, so the second one goes.
        session.resolve("@c1", Network::Hoodi).unwrap();
        let next = session.mint(Network::Hoodi, vec![account(all)]);
        assert_eq!(next, [format!("@c{}", all + 1)]);
        assert!(session.resolve("@c1", Network::Hoodi).is_ok());
        let gone = session.resolve("@c2", Network::Hoodi).unwrap_err();
        assert_eq!(gone.kind, FailedKind::RefExpired);
        // Printed again, it is a new handle.
        assert_eq!(
            session.mint(Network::Hoodi, vec![account(1)]),
            [format!("@c{}", all + 2)]
        );
        assert_eq!(session.handles(), MAX_HANDLES);
    }

    #[test]
    fn a_session_name_is_only_ever_a_file_name() {
        for good in ["default", "a", "agent-1.two_3"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", "..", ".hidden", "a/b", "a b", "é", &"a".repeat(65)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }
}
