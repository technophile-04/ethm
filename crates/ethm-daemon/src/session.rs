//! One reader's memory: handles, baselines and cursors.
//!
//! Everything a session's answers depend on besides the chain is here, and
//! nothing here is shared. A session is written to disk after every request
//! that changed it, so a daemon that was idle and stopped loses nothing.
//!
//! What a reader was shown is a [`Note`] until the reply is made. So a
//! request that fails has not moved a baseline or a cursor.

use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::Path,
};

use alloy_primitives::{Address, B256, Bytes, U256};
use ethm_core::ValueGrade;
use ethm_providers::ChainId;
use ethm_query::NamedView;
use ethm_state::{StatePoint, write_private};
use ethm_views::{Outcome, ReadSet, ViewEval};
use serde::{Deserialize, Serialize};

use crate::protocol::{Cursor, Failed, FailedKind, Thing};

/// The most handles of one kind. The one that was unused longest goes first.
const MAX_HANDLES: usize = 10_000;
/// The most things of one kind a session remembers to have looked at. The
/// one whose block is oldest goes first, and then counts as never seen.
const MAX_PLACES: usize = 1_000;
/// The most simulations. One has all that its transactions are called with, and
/// a session is written whole each time.
const MAX_SIMULATIONS: usize = 100;

/// What a handle names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Held {
    #[serde(rename = "network")]
    chain: ChainId,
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
    numbers: HashMap<(ChainId, B256), u32>,
}

/// What a thing is, whatever is known about it. A write keeps its handle and
/// its baseline when a layout gives it a name, and a View when the types it
/// returns become known.
pub(crate) fn key(chain: ChainId, thing: &Thing) -> B256 {
    match thing {
        Thing::Account(account) => account.into_word(),
        Thing::Transaction(hash) => *hash,
        Thing::Event {
            block,
            transaction,
            index,
        } => alloy_primitives::keccak256(
            [
                block.as_slice(),
                transaction.as_slice(),
                &index.to_be_bytes(),
            ]
            .concat(),
        ),
        Thing::View(view) => view.call.spec.id(chain.0),
        Thing::Simulation(spec) => {
            let whole = serde_json::to_vec(spec).expect("it has no map with other keys than text");
            alloy_primitives::keccak256(whole)
        }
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

/// How many handles of its kind there are at most.
fn most(thing: &Thing) -> usize {
    match thing {
        Thing::Simulation(_) => MAX_SIMULATIONS,
        _ => MAX_HANDLES,
    }
}

impl Table {
    fn index(&mut self) {
        self.numbers = self
            .held
            .iter()
            .map(|(number, held)| ((held.chain, key(held.chain, &held.thing)), *number))
            .collect();
    }

    fn give(&mut self, chain: ChainId, thing: Thing, now: u64) -> u32 {
        let most = most(&thing);
        let key = (chain, key(chain, &thing));
        let mut held = Held {
            chain,
            thing,
            used: now,
        };
        if let Some(number) = self.numbers.get(&key) {
            // A call written without its return types is the same View, and
            // says nothing against those that are known. The word for who named
            // them stays with them.
            if let Thing::View(view) = &mut held.thing
                && let Some(Thing::View(known)) = self.held.get(number).map(|held| &held.thing)
            {
                // Nor does the same address in place of a name say that the
                // handle never had it from a node.
                for it in &known.resolved {
                    if !view.resolved.contains(it) {
                        view.resolved.push(it.clone());
                    }
                }
                let outputs = &mut view.call.function.outputs;
                if outputs.is_empty() {
                    outputs.clone_from(&known.call.function.outputs);
                    view.names = known.names;
                } else if view.names.is_none() && *outputs == known.call.function.outputs {
                    view.names = known.names;
                }
            }
            self.held.insert(*number, held);
            return *number;
        }
        self.last += 1;
        self.held.insert(self.last, held);
        self.numbers.insert(key, self.last);
        if self.held.len() > most
            && let Some(oldest) = self
                .held
                .iter()
                .min_by_key(|(number, held)| (held.used, **number))
                .map(|(number, _)| *number)
            && let Some(gone) = self.held.remove(&oldest)
        {
            let key = self::key(gone.chain, &gone.thing);
            self.numbers.remove(&(gone.chain, key));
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

/// A View as a session last saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Watched {
    pub(crate) at: Cursor,
    outcome: Outcome,
    reads: ReadSet,
    checked: bool,
}

impl Watched {
    /// `eval` is the View at the end of the block `at`.
    pub(crate) fn new(at: Cursor, eval: &ViewEval) -> Self {
        Self {
            at,
            outcome: eval.outcome.clone(),
            reads: eval.reads.clone(),
            checked: eval.inputs == ValueGrade::Chain,
        }
    }

    /// The run it was seen in, without what that hashed.
    pub(crate) fn eval(&self) -> ViewEval {
        ViewEval {
            at: StatePoint::end(self.at.hash),
            outcome: self.outcome.clone(),
            reads: self.reads.clone(),
            inputs: if self.checked {
                ValueGrade::Chain
            } else {
                ValueGrade::Unverified
            },
            preimages: BTreeMap::new(),
        }
    }
}

/// Where a session has been.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Places {
    /// How far each `tail` has read.
    cursors: BTreeMap<String, Cursor>,
    /// By verb and target.
    marks: BTreeMap<String, Mark>,
    /// The code each account ran when it was last shown, with the block.
    ran: BTreeMap<String, (u64, B256)>,
    /// Each View by chain and id. A file from before there were Views has
    /// none.
    #[serde(default)]
    views: BTreeMap<String, Watched>,
}

/// Something an answer shows, for the session to remember once the reader
/// has that answer. Until then a second try must find everything as it was.
#[derive(Clone, Debug)]
pub(crate) enum Note {
    /// A `tail` read up to here.
    Cursor(String, Cursor),
    /// A verb with `--delta` looked at a target here.
    Mark(String, Mark),
    /// An account ran this code at the end of a block.
    Ran(String, u64, B256),
    /// A View was shown at the end of a block.
    Watched(String, Box<Watched>),
}

/// One session.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Session {
    clock: u64,
    accounts: Table,
    transactions: Table,
    writes: Table,
    /// A file from before there were Views has none.
    #[serde(default, rename = "view_handles")]
    views: Table,
    /// A file from before events had handles has none.
    #[serde(default, rename = "event_handles")]
    events: Table,
    /// None in a file that an earlier version wrote. That one drops what it
    /// does not know, so there may have been some: see [`Session::open`].
    #[serde(default, rename = "simulation_handles")]
    simulations: Option<Table>,
    #[serde(flatten)]
    places: Places,
    #[serde(skip)]
    changed: bool,
}

/// Keeps a kind of place under its limit.
fn trim<T>(places: &mut BTreeMap<String, T>, block: impl Fn(&T) -> u64) {
    while places.len() > MAX_PLACES
        && let Some(oldest) = places
            .iter()
            .min_by_key(|(_, place)| block(place))
            .map(|(of, _)| of.clone())
    {
        places.remove(&oldest);
    }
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
    /// The session in a file, or a new one when there is no file.
    ///
    /// A file that is there and cannot be read is an error. A new session in
    /// its place would give the old handles to other things, and a reader
    /// that still holds one would be answered about the wrong contract.
    pub(crate) fn open(file: &Path) -> Result<Self, Failed> {
        let unreadable = |problem: String| Failed {
            kind: FailedKind::Session,
            message: format!("the session file {}: {problem}", file.display()),
        };
        let bytes = match fs::read(file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    simulations: Some(Table::default()),
                    ..Self::default()
                });
            }
            Err(error) => return Err(unreadable(error.to_string())),
        };
        let mut session: Self =
            serde_json::from_slice(&bytes).map_err(|error| unreadable(error.to_string()))?;
        // The clock is at least the last number that a simulation has, and
        // every version keeps it. So the numbers go on from there, and an old
        // handle never names a new simulation.
        let last = session.clock.try_into().unwrap_or(u32::MAX);
        let simulations = session.simulations.get_or_insert_with(|| Table {
            last,
            ..Table::default()
        });
        simulations.index();
        for table in [
            &mut session.accounts,
            &mut session.transactions,
            &mut session.writes,
            &mut session.views,
            &mut session.events,
        ] {
            table.index();
        }
        Ok(session)
    }

    /// Writes the session when it changed.
    pub(crate) fn save(&mut self, file: &Path) -> Result<(), Failed> {
        if !self.changed {
            return Ok(());
        }
        serde_json::to_vec(self)
            .map_err(io::Error::from)
            .and_then(|bytes| write_private(file, &bytes))
            .map_err(|error| Failed {
                kind: FailedKind::Session,
                message: format!("the session file {}: {error}", file.display()),
            })?;
        self.changed = false;
        Ok(())
    }

    /// Whether everything in it is on disk too.
    pub(crate) fn is_saved(&self) -> bool {
        !self.changed
    }

    /// Remembers what an answer showed, in memory and in the file or in
    /// neither.
    pub(crate) fn keep(&mut self, notes: Vec<Note>, file: &Path) -> Result<(), Failed> {
        let before = self.places.clone();
        for note in notes {
            match note {
                Note::Cursor(tail, cursor) => {
                    self.places.cursors.insert(tail, cursor);
                }
                Note::Mark(of, mark) => {
                    self.places.marks.insert(of, mark);
                }
                // A look at an older block says nothing new.
                Note::Ran(account, block, code_hash) => {
                    let seen = self.places.ran.get(&account);
                    if seen.is_none_or(|(seen, _)| *seen <= block) {
                        self.places.ran.insert(account, (block, code_hash));
                    }
                }
                Note::Watched(view, seen) => {
                    self.places.views.insert(view, *seen);
                }
            }
        }
        trim(&mut self.places.cursors, |cursor| cursor.number);
        trim(&mut self.places.marks, |mark| mark.at.number);
        trim(&mut self.places.ran, |(block, _)| *block);
        trim(&mut self.places.views, |seen| seen.at.number);
        self.changed |= self.places != before;
        self.save(file).inspect_err(|_| self.places = before)
    }

    pub(crate) fn handles(&self) -> usize {
        [
            &self.accounts,
            &self.transactions,
            &self.writes,
            &self.views,
            &self.events,
        ]
        .into_iter()
        .chain(&self.simulations)
        .map(|table| table.held.len())
        .sum()
    }

    /// Gives each thing its handle: the one it has, or the next number.
    pub(crate) fn mint(&mut self, chain: ChainId, things: Vec<Thing>) -> Vec<String> {
        self.changed |= !things.is_empty();
        self.clock += 1;
        let now = self.clock;
        things
            .into_iter()
            .map(|thing| match thing {
                Thing::Account(_) => format!("@c{}", self.accounts.give(chain, thing, now)),
                Thing::Transaction(_) => {
                    format!("@tx{}", self.transactions.give(chain, thing, now))
                }
                Thing::Write(_) => format!("@w{}", self.writes.give(chain, thing, now)),
                Thing::View(_) => format!("@v{}", self.views.give(chain, thing, now)),
                Thing::Simulation(_) => {
                    let simulations = self.simulations.get_or_insert_default();
                    let number = simulations.give(chain, thing, now);
                    self.clock = self.clock.max(number.into());
                    format!("@s{number}")
                }
                Thing::Event { .. } => format!("@e{}", self.events.give(chain, thing, now)),
            })
            .collect()
    }

    /// What a handle names. Whether its block still stands is the caller's
    /// question.
    pub(crate) fn resolve(&mut self, handle: &str, chain: ChainId) -> Result<Thing, Failed> {
        let unknown = || {
            usage(format!(
                "no handle {handle} in this session: show, call, sim, logs, tail, diff and why print the ones there are"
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
            "v" => &mut self.views,
            "e" => &mut self.events,
            "s" => self.simulations.get_or_insert_default(),
            _ => return Err(unknown()),
        };
        if number == 0 || number > table.last {
            return Err(unknown());
        }
        let Some(held) = table.held.get_mut(&number) else {
            return Err(Failed {
                kind: FailedKind::RefExpired,
                message: format!(
                    "{handle} was not used for so long that it expired: a session keeps {} of a kind",
                    if kind == "s" {
                        MAX_SIMULATIONS
                    } else {
                        MAX_HANDLES
                    }
                ),
            });
        };
        if held.chain != chain {
            return Err(usage(format!(
                "{handle} is on {}, and this command reads {chain}",
                held.chain
            )));
        }
        self.clock += 1;
        held.used = self.clock;
        self.changed = true;
        Ok(held.thing.clone())
    }

    /// The accounts on a chain that have a handle.
    pub(crate) fn accounts(&self, chain: ChainId) -> Vec<Address> {
        let held = self.accounts.held.values();
        let on_chain = held.filter(|held| held.chain == chain);
        on_chain
            .filter_map(|held| match held.thing {
                Thing::Account(account) => Some(account),
                _ => None,
            })
            .collect()
    }

    /// The Views on a chain that have a handle, the one that was used last
    /// first.
    pub(crate) fn views(&self, chain: ChainId) -> Vec<NamedView> {
        let held = self.views.held.values();
        let mut on_chain: Vec<&Held> = held.filter(|held| held.chain == chain).collect();
        on_chain.sort_by_key(|held| std::cmp::Reverse(held.used));
        on_chain
            .into_iter()
            .filter_map(|held| match &held.thing {
                Thing::View(view) => Some((**view).clone()),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn cursor(&self, tail: &str) -> Option<Cursor> {
        self.places.cursors.get(tail).copied()
    }

    pub(crate) fn mark(&self, of: &str) -> Option<&Mark> {
        self.places.marks.get(of)
    }

    pub(crate) fn watched(&self, view: &str) -> Option<&Watched> {
        self.places.views.get(view)
    }

    /// What the last look at an account saw it run, when that was other code
    /// and no later block.
    pub(crate) fn ran(&self, account: &str, block: u64, code_hash: B256) -> Option<(u64, B256)> {
        let before = self.places.ran.get(account).copied();
        before.filter(|(seen, ran)| *seen <= block && *ran != code_hash)
    }
}

#[cfg(test)]
mod tests {
    use ethm_providers::NameOrigin;

    use super::*;

    const HOODI: ChainId = ChainId(560_048);
    const SEPOLIA: ChainId = ChainId(11_155_111);

    fn account(number: u64) -> Thing {
        Thing::Account(Address::from_word(U256::from(number).into()))
    }

    #[test]
    fn a_thing_keeps_its_handle_and_a_number_is_never_used_again() {
        let mut session = Session::default();
        let first = session.mint(HOODI, (0..3).map(account).collect());
        assert_eq!(first, ["@c1", "@c2", "@c3"]);
        assert_eq!(
            session.mint(HOODI, vec![account(1), account(9)]),
            ["@c2", "@c4"]
        );
        // The same address on another chain is another account.
        assert_eq!(session.mint(SEPOLIA, vec![account(1)]), ["@c5"]);
        assert_eq!(session.resolve("@c2", HOODI).unwrap(), account(1));
        let other = session.resolve("@c5", HOODI).unwrap_err();
        assert_eq!(other.kind, FailedKind::Usage);
        for unknown in ["@c0", "@c6", "@tx1", "@v1", "@x1", "@c", "c1", "@c1x", "@"] {
            let error = session.resolve(unknown, HOODI).unwrap_err();
            assert_eq!(error.kind, FailedKind::Usage, "{unknown}");
        }
    }

    #[test]
    fn the_handle_unused_for_longest_expires_and_says_so() {
        let mut session = Session::default();
        let all = MAX_HANDLES as u64;
        session.mint(HOODI, (0..all).map(account).collect());
        // The first one was just used, so the second one goes.
        session.resolve("@c1", HOODI).unwrap();
        let next = session.mint(HOODI, vec![account(all)]);
        assert_eq!(next, [format!("@c{}", all + 1)]);
        assert!(session.resolve("@c1", HOODI).is_ok());
        let gone = session.resolve("@c2", HOODI).unwrap_err();
        assert_eq!(gone.kind, FailedKind::RefExpired);
        // Printed again, it is a new handle.
        assert_eq!(
            session.mint(HOODI, vec![account(1)]),
            [format!("@c{}", all + 2)]
        );
        assert_eq!(session.handles(), MAX_HANDLES);
    }

    /// `resolve` is what `why @v1` runs, so what a View returns is printed
    /// by the types that are kept here.
    #[test]
    fn a_view_asked_again_without_its_types_keeps_them() {
        let view = |signature: &str| {
            let function = ethm_views::function(signature, 0, None).unwrap();
            let call = ethm_views::ViewCall::new(Address::ZERO, function, &[]).unwrap();
            Thing::View(Box::new(call.into()))
        };
        let (typed, bare) = (view("supply()(uint256)"), view("supply()"));
        let mut session = Session::default();
        let mut mint = |thing: &Thing| {
            let handle = session.mint(HOODI, vec![thing.clone()]);
            assert_eq!(handle, ["@v1"]);
            session.resolve("@v1", HOODI).unwrap()
        };
        assert_eq!(mint(&bare), bare);
        assert_eq!(mint(&typed), typed);
        assert_eq!(mint(&bare), typed);
        // Who named what it returns is said for as long as the names are kept.
        let Thing::View(mut named) = view("supply()(uint256 whole)") else {
            unreachable!("it is a View");
        };
        named.names = Some(NameOrigin::GivenAbi);
        let named = Thing::View(named);
        assert_eq!(mint(&named), named);
        assert_eq!(mint(&bare), named);
        assert_eq!(mint(&view("supply()(uint256 whole)")), named);
        assert_eq!(mint(&typed), typed);
        // Other types do replace them.
        let other = view("supply()(address)");
        assert_eq!(mint(&other), other);
    }

    /// What a node said of a name does not become proven by way of a handle.
    #[test]
    fn a_view_keeps_the_names_that_it_came_from() {
        let function = ethm_views::function("supply()", 0, None).unwrap();
        let call = ethm_views::ViewCall::new(Address::ZERO, function, &[]).unwrap();
        let plain = Thing::View(Box::new(call.clone().into()));
        let named = Thing::View(Box::new(NamedView {
            resolved: vec![ethm_query::ResolvedName {
                name: "alice.eth".into(),
                address: Address::ZERO,
            }],
            ..call.into()
        }));
        let mut session = Session::default();
        for thing in [&plain, &named, &plain] {
            assert_eq!(session.mint(HOODI, vec![thing.clone()]), ["@v1"]);
        }
        assert_eq!(session.resolve("@v1", HOODI).unwrap(), named);
        // A file from before that has none, and opens.
        let old = serde_json::to_string(&plain).unwrap();
        assert!(!old.contains("resolved"), "{old}");
        assert_eq!(serde_json::from_str::<Thing>(&old).unwrap(), plain);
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

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ethm-session-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// `@c1` was an account that is now lost. It must not come to mean the
    /// next one that is printed.
    #[test]
    fn a_session_that_cannot_be_read_is_never_started_over() {
        let dir = scratch("unreadable");
        let file = dir.join("default.json");
        let mut session = Session::open(&file).unwrap();
        session.mint(HOODI, vec![account(1)]);
        session.save(&file).unwrap();
        let whole = fs::read(&file).unwrap();

        for broken in [&whole[..whole.len() / 2], b"", b"{}", b"\xff\xfe"] {
            fs::write(&file, broken).unwrap();
            let error = Session::open(&file).unwrap_err();
            assert_eq!(error.kind, FailedKind::Session);
            assert_eq!(fs::read(&file).unwrap(), broken, "the file is left alone");
        }
        fs::write(&file, &whole).unwrap();
        let mut again = Session::open(&file).unwrap();
        assert_eq!(again.mint(HOODI, vec![account(2)]), ["@c2"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A session outlives the build that wrote it, so its file keeps the name
    /// that a [`Chain`] had before.
    #[test]
    fn a_chain_is_a_network_in_a_session_file() {
        let mut session = Session::default();
        session.mint(HOODI, vec![account(1)]);
        let file = serde_json::to_value(&session).unwrap();
        assert_eq!(file["accounts"]["held"]["1"]["network"], "hoodi");
        assert!(file["accounts"]["held"]["1"].get("chain").is_none());
    }

    fn simulation(amount: u64) -> Thing {
        let spec = serde_json::json!({
            "at": { "number": 1, "hash": B256::ZERO },
            "transactions": [{
                "from": Address::ZERO,
                "to": Address::ZERO,
                "value": U256::from(amount),
                "data": "0x",
                "gas": null,
            }],
            "balances": [],
            "codes": [],
            "slots": [],
        });
        let spec: ethm_query::SimSpec = serde_json::from_value(spec).unwrap();
        Thing::Simulation(Box::new(spec))
    }

    /// A daemon from before there were simulations writes the file without
    /// them. `@s1` must not come to mean the next one after that.
    #[test]
    fn a_simulation_keeps_its_number_through_an_earlier_version() {
        let dir = scratch("earlier");
        let file = dir.join("default.json");
        let mut session = Session::open(&file).unwrap();
        session.mint(HOODI, vec![account(1)]);
        assert_eq!(session.mint(HOODI, vec![simulation(1)]), ["@s1"]);
        let more = (2..6).map(simulation).collect();
        assert_eq!(session.mint(HOODI, more).pop().unwrap(), "@s5");
        session.save(&file).unwrap();
        let mut same = Session::open(&file).unwrap();
        assert_eq!(same.mint(HOODI, vec![simulation(1)]), ["@s1"]);

        let text = fs::read(&file).unwrap();
        let mut whole: serde_json::Value = serde_json::from_slice(&text).unwrap();
        whole.as_object_mut().unwrap().remove("simulation_handles");
        fs::write(&file, whole.to_string()).unwrap();
        let mut after = Session::open(&file).unwrap();
        let gone = after.resolve("@s1", HOODI).unwrap_err();
        assert_eq!(gone.kind, FailedKind::RefExpired);
        let new = after.mint(HOODI, vec![simulation(9)]).pop().unwrap();
        let number: u32 = new.strip_prefix("@s").unwrap().parse().unwrap();
        assert!(number > 5, "{new}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_file_is_for_this_user_alone() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = scratch("private");
        let file = dir.join("sessions/default.json");
        let mut session = Session::default();
        session.mint(HOODI, vec![account(1)]);
        session.save(&file).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);

        // A directory of sessions that leads somewhere else is not used.
        let linked = dir.join("linked");
        symlink(file.parent().unwrap(), &linked).unwrap();
        session.mint(HOODI, vec![account(2)]);
        let error = session.save(&linked.join("other.json")).unwrap_err();
        assert_eq!(error.kind, FailedKind::Session);
        fs::remove_dir_all(dir).unwrap();
    }

    fn cursor(number: u64) -> Cursor {
        Cursor {
            number,
            hash: B256::from(U256::from(number)),
        }
    }

    #[test]
    fn what_was_seen_is_kept_on_disk_and_in_memory_or_in_neither() {
        let dir = scratch("keep");
        let file = dir.join("default.json");
        let mut session = Session::default();
        let note = |number| vec![Note::Cursor("hoodi".into(), cursor(number))];
        session.keep(note(1), &file).unwrap();
        // The place of the file is taken by a directory that is not empty.
        fs::remove_file(&file).unwrap();
        fs::create_dir_all(file.join("in the way")).unwrap();
        session.keep(note(2), &file).unwrap_err();
        assert_eq!(session.cursor("hoodi"), Some(cursor(1)));
        fs::remove_dir_all(&file).unwrap();
        session.keep(note(3), &file).unwrap();
        let kept = Session::open(&file).unwrap();
        assert_eq!(kept.cursor("hoodi"), Some(cursor(3)));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "nothing is left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_session_forgets_the_oldest_places_first() {
        let dir = scratch("places");
        let mut session = Session::default();
        let all = MAX_PLACES as u64 + 5;
        let notes = (0..all).map(|of| Note::Cursor(format!("tail {of}"), cursor(of)));
        session
            .keep(notes.collect(), &dir.join("default.json"))
            .unwrap();
        assert_eq!(session.places.cursors.len(), MAX_PLACES);
        assert_eq!(session.cursor("tail 4"), None);
        assert_eq!(session.cursor("tail 5"), Some(cursor(5)));
        fs::remove_dir_all(dir).unwrap();
    }
}
