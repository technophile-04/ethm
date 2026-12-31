//! Where a run has its state from.
//!
//! There are two sources, and a run has one of them. [`StateReader`] gives
//! what was proven. [`ToldState`] gives what a node says, and it is not made
//! from a [`State`](ethm_state::State), nor can one take anything from it:
//! they share this trait and no value. Even the code that is kept ready to
//! run is kept by each for itself.

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use alloy_primitives::{Address, B256, KECCAK256_EMPTY, U256, keccak256};
use ethm_core::{Header, ValueGrade};
use ethm_providers::{
    AccountState, BlockRef, Pinned, Rpc, RpcFailure, StateOverrides, StateQuery, Unsent,
};
use ethm_state::{Expected, Places, StateError, StatePoint, StateReader};
use revm::{bytecode::Bytecode, database_interface::DBErrorMarker, state::AccountInfo};

use crate::run::RunError;

/// Codes kept ready to run. One is at most 64 KiB, and an eighth of that says
/// where it can jump to.
const CODES: usize = 256;

/// A failed read, on its way through the EVM.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unread {
    #[error(transparent)]
    State(#[from] StateError),
    /// A node did not say it.
    #[error(transparent)]
    Told(#[from] RpcFailure),
    /// Code that cannot be run.
    #[error("the code {code_hash} cannot be run: {problem}")]
    Code { code_hash: B256, problem: String },
    /// The run went to an account it may not go to.
    #[error("the run left the accounts it may read")]
    Outside,
}

impl DBErrorMarker for Unread {}

/// What the block of a run knows of those before it.
#[derive(Clone, Debug)]
pub(crate) enum Past {
    /// The run is in the block with this header.
    In(Header),
    /// It is in one that comes after it.
    After(Header),
    /// It is in one that comes after this, by what a node says.
    Told(Pinned),
}

/// State at one point.
pub(crate) trait Source {
    /// The account, or `None` when it is not there.
    fn account(&self, address: Address) -> Result<Option<AccountInfo>, Unread>;

    /// The code with this hash, ready to run, which `holder` has.
    fn code(&self, code_hash: B256, holder: Address) -> Result<Bytecode, Unread>;

    /// The value of a slot.
    fn slot(&self, address: Address, slot: U256) -> Result<U256, Unread>;

    /// The hash of a block before the one of the run.
    fn ancestor(&self, past: &Past, number: u64) -> Result<B256, Unread>;

    /// The point it reads at.
    fn point(&self) -> StatePoint;

    /// What stands behind every value.
    fn grade(&self) -> ValueGrade;

    /// Whether what is not here yet takes a round trip.
    fn is_far(&self) -> bool;

    /// Whether an account with its code, or a slot of it, is here already.
    fn has(&self, address: Address, slot: Option<U256>) -> bool;

    /// What the node expects these to read. It says what to ask for first, and
    /// nothing else: see ADR 0018.
    fn hint(&self, runs: &[Expected]) -> Vec<Option<Places>>;

    /// Asks for these in one round trip. What does not come is found out when
    /// it is read, and only what was refused by a check is an error.
    fn fetch(&self, places: &Places) -> Result<(), Unread>;
}

fn unusable(code_hash: B256, problem: impl ToString) -> Unread {
    Unread::Code {
        code_hash,
        problem: problem.to_string(),
    }
}

/// Since EIP-161 an account with nothing in it is not there.
fn unless_empty(info: AccountInfo) -> Option<AccountInfo> {
    (!info.is_empty()).then_some(info)
}

impl Source for StateReader<'_> {
    fn account(&self, address: Address) -> Result<Option<AccountInfo>, Unread> {
        Ok(unless_empty(AccountInfo {
            balance: self.balance(address)?,
            nonce: self.nonce(address)?,
            code_hash: self.code_hash(address)?,
            code: None,
            account_id: None,
        }))
    }

    /// To find where code can jump to takes longer than most runs, and it is a
    /// fact about the bytes alone, so it is kept by their hash.
    fn code(&self, code_hash: B256, holder: Address) -> Result<Bytecode, Unread> {
        static READY: Mutex<BTreeMap<B256, Bytecode>> = Mutex::new(BTreeMap::new());
        let ready = || READY.lock().unwrap_or_else(PoisonError::into_inner);

        if let Some(known) = ready().get(&code_hash) {
            return Ok(known.clone());
        }
        let bytes = StateReader::code(self, holder)?;
        let code = Bytecode::new_raw_checked(bytes).map_err(|it| unusable(code_hash, it))?;
        let mut ready = ready();
        if ready.len() >= CODES {
            ready.clear();
        }
        ready.insert(code_hash, code.clone());
        Ok(code)
    }

    fn slot(&self, address: Address, slot: U256) -> Result<U256, Unread> {
        Ok(StateReader::slot(self, address, slot)?)
    }

    fn ancestor(&self, past: &Past, number: u64) -> Result<B256, Unread> {
        Ok(match past {
            Past::After(parent) if parent.number() == number => parent.hash(),
            Past::In(header) | Past::After(header) => self.state().ancestor(header, number)?,
            // Nothing here says which block a node means.
            Past::Told(_) => return Err(Unread::Outside),
        })
    }

    fn point(&self) -> StatePoint {
        StateReader::point(self)
    }

    fn grade(&self) -> ValueGrade {
        StateReader::grade(self)
    }

    fn is_far(&self) -> bool {
        StateReader::is_far(self)
    }

    fn has(&self, address: Address, slot: Option<U256>) -> bool {
        StateReader::has(self, address, slot)
    }

    fn hint(&self, runs: &[Expected]) -> Vec<Option<Places>> {
        self.access_hint(runs)
    }

    fn fetch(&self, places: &Places) -> Result<(), Unread> {
        Ok(self.fetch_with_code(places)?)
    }
}

/// The state at the end of a block, by what a node says of it.
///
/// Everything it was asked is kept until it is dropped, so two runs over it see
/// the same state. No value of it is ever graded as proven.
pub struct ToldState {
    rpc: Rpc,
    at: Pinned,
    heard: Mutex<Heard>,
}

#[derive(Default)]
struct Heard {
    accounts: BTreeMap<Address, AccountInfo>,
    slots: BTreeMap<(Address, U256), U256>,
    hashes: BTreeMap<u64, B256>,
}

impl ToldState {
    /// The state after `at`, as the node of `rpc` has it.
    pub fn new(rpc: Rpc, at: Pinned) -> Self {
        Self {
            rpc,
            at,
            heard: Mutex::default(),
        }
    }

    /// The block it is the state after.
    pub fn at(&self) -> Pinned {
        self.at
    }

    /// The value of a slot.
    pub fn word(&self, account: Address, slot: U256) -> Result<U256, RunError> {
        Ok(self.slot(account, slot)?)
    }

    fn heard(&self) -> MutexGuard<'_, Heard> {
        self.heard.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks for what of this is not here, and says why when some of it did not
    /// come.
    fn ask(&self, places: &Places) -> Result<(), Unread> {
        let query = {
            let heard = self.heard();
            let accounts = places.keys().copied();
            let slots = places
                .iter()
                .flat_map(|(account, slots)| slots.iter().map(|slot| (*account, *slot)));
            StateQuery {
                accounts: accounts
                    .filter(|it| !heard.accounts.contains_key(it))
                    .collect(),
                slots: slots
                    .filter(|it| !heard.slots.contains_key(it))
                    .map(|(account, slot)| (account, B256::from(slot)))
                    .collect(),
                ..StateQuery::default()
            }
        };
        if query.accounts.is_empty() && query.slots.is_empty() {
            return Ok(());
        }
        let said = self.rpc.glance(BlockRef::At(self.at), &query)?;
        let mut problem = None;
        let mut heard = self.heard();
        for (address, said) in query.accounts.iter().zip(said.accounts) {
            match said.map_err(Unread::from).and_then(info) {
                Ok(info) => drop(heard.accounts.insert(*address, info)),
                Err(error) => problem = Some(error),
            }
        }
        for ((address, slot), said) in query.slots.iter().zip(said.slots) {
            match said {
                Ok(value) => drop(heard.slots.insert((*address, (*slot).into()), value.into())),
                Err(error) => problem = Some(error.into()),
            }
        }
        match problem {
            Some(problem) => Err(problem),
            None => Ok(()),
        }
    }

    fn info(&self, address: Address) -> Result<AccountInfo, Unread> {
        self.ask(&Places::from([(address, [].into())]))?;
        let heard = self.heard().accounts.get(&address).cloned();
        Ok(heard.expect("it was just heard"))
    }
}

/// An account with its code ready to run. Its hash is made here, from the
/// bytes that were served: a node that gives one is not believed.
fn info(said: AccountState) -> Result<AccountInfo, Unread> {
    let code_hash = keccak256(&said.code);
    let code = Bytecode::new_raw_checked(said.code).map_err(|it| unusable(code_hash, it))?;
    Ok(AccountInfo {
        balance: said.balance,
        nonce: said.nonce,
        code_hash,
        code: Some(code),
        account_id: None,
    })
}

impl Source for ToldState {
    fn account(&self, address: Address) -> Result<Option<AccountInfo>, Unread> {
        // The code is asked for when it runs, so that both sources record it.
        let info = self.info(address)?;
        Ok(unless_empty(AccountInfo { code: None, ..info }))
    }

    fn code(&self, code_hash: B256, holder: Address) -> Result<Bytecode, Unread> {
        let info = self.info(holder)?;
        info.code
            .filter(|_| info.code_hash == code_hash)
            .ok_or_else(|| unusable(code_hash, "the account does not have it"))
    }

    fn slot(&self, address: Address, slot: U256) -> Result<U256, Unread> {
        self.ask(&Places::from([(address, [slot].into())]))?;
        let heard = self.heard().slots.get(&(address, slot)).copied();
        Ok(heard.expect("it was just heard"))
    }

    fn ancestor(&self, past: &Past, number: u64) -> Result<B256, Unread> {
        match past {
            Past::Told(parent) if parent.number == number => return Ok(parent.hash),
            Past::Told(_) => {}
            Past::In(_) | Past::After(_) => return Err(Unread::Outside),
        }
        if let Some(known) = self.heard().hashes.get(&number) {
            return Ok(*known);
        }
        let hash = self.rpc.head(BlockRef::Number(number))?.hash;
        self.heard().hashes.insert(number, hash);
        Ok(hash)
    }

    fn point(&self) -> StatePoint {
        StatePoint::end(self.at.hash)
    }

    fn grade(&self) -> ValueGrade {
        ValueGrade::Unverified
    }

    fn is_far(&self) -> bool {
        true
    }

    fn has(&self, address: Address, slot: Option<U256>) -> bool {
        let heard = self.heard();
        match slot {
            Some(slot) => heard.slots.contains_key(&(address, slot)),
            None => heard.accounts.contains_key(&address),
        }
    }

    fn hint(&self, runs: &[Expected]) -> Vec<Option<Places>> {
        let run = |it: &Expected| Unsent {
            from: it.from,
            to: it.to,
            value: it.value,
            data: it.data.clone(),
            ..Unsent::default()
        };
        let runs: Vec<Unsent> = runs.iter().map(run).collect();
        let lists = self.rpc.access_lists(&runs, self.at).into_iter();
        let places = lists.map(|list| {
            let mut places = Places::new();
            for (account, slots) in list.ok()?.accounts {
                let slots = slots.into_iter().map(<U256 as From<B256>>::from);
                places.entry(account).or_default().extend(slots);
            }
            Some(places)
        });
        places.collect()
    }

    fn fetch(&self, places: &Places) -> Result<(), Unread> {
        // Nothing that is only told has a check to fail.
        let _ = self.ask(places);
        Ok(())
    }
}

/// A source with some of its state taken to be another.
pub(crate) struct Overridden<'a, S> {
    pub(crate) source: &'a S,
    pub(crate) by: &'a StateOverrides,
}

impl<S: Source> Source for Overridden<'_, S> {
    fn account(&self, address: Address) -> Result<Option<AccountInfo>, Unread> {
        let info = self.source.account(address)?;
        let (balance, code) = (self.by.balances.get(&address), self.by.codes.get(&address));
        if balance.is_none() && code.is_none() {
            return Ok(info);
        }
        let mut info = info.unwrap_or_default();
        info.balance = balance.copied().unwrap_or(info.balance);
        if let Some(code) = code {
            info.code_hash = keccak256(code);
            info.code = None;
        }
        Ok(unless_empty(info))
    }

    fn code(&self, code_hash: B256, holder: Address) -> Result<Bytecode, Unread> {
        match self.by.codes.get(&holder) {
            Some(code) => {
                Bytecode::new_raw_checked(code.clone()).map_err(|it| unusable(code_hash, it))
            }
            None => self.source.code(code_hash, holder),
        }
    }

    fn slot(&self, address: Address, slot: U256) -> Result<U256, Unread> {
        match self.by.slots.get(&(address, slot)) {
            Some(value) => Ok(*value),
            None => self.source.slot(address, slot),
        }
    }

    fn ancestor(&self, past: &Past, number: u64) -> Result<B256, Unread> {
        self.source.ancestor(past, number)
    }

    fn point(&self) -> StatePoint {
        self.source.point()
    }

    fn grade(&self) -> ValueGrade {
        self.source.grade()
    }

    fn is_far(&self) -> bool {
        self.source.is_far()
    }

    fn has(&self, address: Address, slot: Option<U256>) -> bool {
        slot.is_some_and(|slot| self.by.slots.contains_key(&(address, slot)))
            || self.source.has(address, slot)
    }

    fn hint(&self, runs: &[Expected]) -> Vec<Option<Places>> {
        self.source.hint(runs)
    }

    fn fetch(&self, places: &Places) -> Result<(), Unread> {
        self.source.fetch(places)
    }
}

impl<S: Source> Source for &S {
    fn account(&self, address: Address) -> Result<Option<AccountInfo>, Unread> {
        (**self).account(address)
    }

    fn code(&self, code_hash: B256, holder: Address) -> Result<Bytecode, Unread> {
        (**self).code(code_hash, holder)
    }

    fn slot(&self, address: Address, slot: U256) -> Result<U256, Unread> {
        (**self).slot(address, slot)
    }

    fn ancestor(&self, past: &Past, number: u64) -> Result<B256, Unread> {
        (**self).ancestor(past, number)
    }

    fn point(&self) -> StatePoint {
        (**self).point()
    }

    fn grade(&self) -> ValueGrade {
        (**self).grade()
    }

    fn is_far(&self) -> bool {
        (**self).is_far()
    }

    fn has(&self, address: Address, slot: Option<U256>) -> bool {
        (**self).has(address, slot)
    }

    fn hint(&self, runs: &[Expected]) -> Vec<Option<Places>> {
        (**self).hint(runs)
    }

    fn fetch(&self, places: &Places) -> Result<(), Unread> {
        (**self).fetch(places)
    }
}

/// The code with this hash that some account of a run has. That it has none is
/// known without asking.
pub(crate) fn code(
    source: &impl Source,
    code_hash: B256,
    holder: Option<Address>,
) -> Result<Bytecode, Unread> {
    if code_hash == KECCAK256_EMPTY {
        return Ok(Bytecode::default());
    }
    let holder = holder.ok_or_else(|| unusable(code_hash, "no account that was read has it"))?;
    source.code(code_hash, holder)
}

/// How often what a run was missing is asked for as a whole before each read
/// asks for itself. One is enough where the node says what to expect, unless
/// the run differs from what it expected.
const ROUNDS: usize = 6;

/// Asks for what a run reads in as few round trips as there can be.
///
/// `attempt` runs it on what is here, with nothing where something is not, and
/// says what that was. The first time, what the node expects is asked for
/// beside it, and `surely`: what every one of these runs reads and a node does
/// not list. A run on wrong values can go wrong, so nothing is taken from one
/// but what to ask for: the run that counts comes after this. A proof that
/// does not hold ends it, for a node that is asked again can say it has none,
/// and that is no failed check.
pub(crate) fn fetch_for(
    source: &impl Source,
    runs: &[Expected],
    surely: &[Address],
    mut attempt: impl FnMut() -> Places,
) -> Result<(), Unread> {
    if !source.is_far() {
        return Ok(());
    }
    let mut before = None;
    for round in 0..ROUNDS {
        let missed = attempt();
        // What was asked for and did not come has a reason, and the read of it
        // says which.
        if missed.is_empty() || before.as_ref() == Some(&missed) {
            return Ok(());
        }
        let mut places = missed.clone();
        if round == 0 {
            for account in surely.iter().filter(|it| !source.has(**it, None)) {
                places.entry(*account).or_default();
            }
            for (account, slots) in source.hint(runs).into_iter().flatten().flatten() {
                places.entry(account).or_default().extend(slots);
            }
        }
        source.fetch(&places)?;
        before = Some(missed);
    }
    Ok(())
}
