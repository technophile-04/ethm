//! Runs of one View with some slots read as other values than they have.
//!
//! A probe makes some hundred of them, and all that differs is a value or
//! two. So one EVM makes them all, and what the state says is read once. Each
//! run starts from nothing but that: whatever the one before it loaded,
//! warmed or wrote is dropped first. Nobody asks what a trial read, so nothing
//! watches it.

use std::collections::{BTreeSet, HashMap};

use alloy_primitives::{Address, B256, U256, keccak256};
use revm::{
    Context, Database, ExecuteEvm, MainBuilder, MainContext,
    bytecode::Bytecode,
    context::result::EVMError,
    handler::{Handler, MainnetContext, MainnetEvm, MainnetHandler},
    state::AccountInfo,
};

use crate::{
    env::BlockEnv,
    reads::ReadSet,
    run::{Outcome, RunError, ViewSpec, transaction},
    source::{Past, Source, Unread, code},
};

/// A slot of an account.
pub(crate) type Place = (Address, U256);

/// One View, ready to be run many times.
pub(crate) struct Trials<'a, S: Source> {
    evm: MainnetEvm<MainnetContext<Assumed<'a, S>>>,
}

impl<'a, S: Source> Trials<'a, S> {
    /// `reads` is what a run on the true values read. A made-up value can
    /// lead a run anywhere, and nothing is fetched for that.
    pub(crate) fn new(
        state: S,
        env: &'a BlockEnv,
        spec: &ViewSpec,
        reads: &'a ReadSet,
    ) -> Self {
        let assumed = Assumed {
            state,
            past: &env.past,
            within: reads.accounts(),
            reads,
            assumed: Vec::new(),
            accounts: HashMap::new(),
            slots: HashMap::new(),
        };
        Self {
            evm: Context::mainnet()
                .with_db(assumed)
                .with_block(env.evm.block_env.clone())
                .with_cfg(env.evm.cfg_env.clone())
                .with_tx(transaction(spec))
                .build_mainnet(),
        }
    }

    /// How the View ends with these slots read as these values, or `None`
    /// when that sends it to an account that it does not read.
    pub(crate) fn run(&mut self, assumed: &[(Place, U256)]) -> Result<Option<Outcome>, RunError> {
        let database = &mut self.evm.ctx.journaled_state.database;
        database.assumed.clear();
        database.assumed.extend_from_slice(assumed);
        let ran =
            MainnetHandler::<_, EVMError<Unread>, _>::default().run_system_call(&mut self.evm);
        // What this run did to the state is no other run's.
        drop(self.evm.finalize());
        self.evm.ctx.error = Ok(());
        match ran {
            Ok(result) => Ok(Some(result.into())),
            Err(EVMError::Database(Unread::Outside)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

/// State with some of it assumed.
struct Assumed<'a, S> {
    state: S,
    past: &'a Past,
    /// A run that loads another account ends there.
    within: BTreeSet<Address>,
    /// Another slot than these holds a made-up value too, so an answer that is
    /// taken from it is seen to be another one.
    reads: &'a ReadSet,
    /// What this run takes for true that the state does not say.
    assumed: Vec<(Place, U256)>,
    /// What the state says, once it was asked.
    accounts: HashMap<Address, Option<AccountInfo>>,
    slots: HashMap<Place, U256>,
}

impl<S: Source> Database for Assumed<'_, S> {
    type Error = Unread;

    fn basic(&mut self, address: Address) -> Result<Option<AccountInfo>, Unread> {
        if let Some(known) = self.accounts.get(&address) {
            return Ok(known.clone());
        }
        if !self.within.contains(&address) {
            return Err(Unread::Outside);
        }
        let info = self.state.account(address)?;
        self.accounts.insert(address, info.clone());
        Ok(info)
    }

    fn code_by_hash(&mut self, code_hash: B256) -> Result<Bytecode, Unread> {
        let mut accounts = self.accounts.iter_mut();
        let holder = accounts.find_map(|(address, info)| {
            let info = info.as_mut().filter(|info| info.code_hash == code_hash)?;
            Some((*address, info))
        });
        let found = code(
            &self.state,
            code_hash,
            holder.as_ref().map(|(address, _)| *address),
        )?;
        if let Some((_, info)) = holder {
            info.code = Some(found.clone());
        }
        Ok(found)
    }

    fn storage(&mut self, address: Address, slot: U256) -> Result<U256, Unread> {
        let place = (address, slot);
        if let Some((_, value)) = self.assumed.iter().find(|(assumed, _)| *assumed == place) {
            return Ok(*value);
        }
        if let Some(known) = self.slots.get(&place) {
            return Ok(*known);
        }
        let value = if self.reads.slots.contains(&place) {
            self.state.slot(address, slot)?
        } else {
            keccak256([address.into_word(), slot.into()].concat()).into()
        };
        self.slots.insert(place, value);
        Ok(value)
    }

    fn block_hash(&mut self, number: u64) -> Result<B256, Unread> {
        self.state.ancestor(self.past, number)
    }
}
