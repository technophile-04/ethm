//! `show`: what is this?

mod block;
mod contract;
mod transaction;
mod wallet;

use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use alloy_primitives::Address;

use crate::{
    answer::{Answer, Data, StorageRoot},
    engine::{Command, HandleError, Meant, QueryError},
    target::Target,
};

/// How many transactions of a wallet are shown when nobody says.
pub const USUAL_HISTORY: usize = 5;
/// The most that are shown.
pub const MOST_HISTORY: usize = 50;
/// The longest that a card waits for the root of a storage once all else is
/// there. Some nodes take long for a proof.
const ROOT_WITHIN: Duration = Duration::from_secs(1);

/// The root of a storage that somebody was asked for.
struct AskedRoot(mpsc::Receiver<Option<StorageRoot>>);

impl AskedRoot {
    /// None when the node does not say, or not in time. A card goes without.
    fn get(&self) -> Option<StorageRoot> {
        self.0.recv_timeout(ROOT_WITHIN).ok().flatten()
    }
}

impl Command<'_> {
    /// Asks for the root of a storage in the block of the answer, beside
    /// whatever is asked next.
    fn ask_root(&mut self, account: Address) -> Result<AskedRoot, QueryError> {
        let at = self.pin()?.pinned();
        let (send, root) = mpsc::channel();
        // The answer names who was asked, so nobody is once it can be given: a
        // card waits no shorter than this.
        let rpc = self.rpc.aside().until(Some(Instant::now() + ROOT_WITHIN));
        thread::spawn(move || send.send(rpc.storage_root(account, at).ok().map(StorageRoot)));
        Ok(AskedRoot(root))
    }

    /// `history` is how many transactions of a wallet are shown.
    pub(crate) fn show(self, target: &Target, history: usize) -> Result<Answer, QueryError> {
        match target {
            Target::Block(_) => self.block(),
            Target::Transaction(hash) => self.transaction(*hash),
            Target::Handle(handle) => match self.handles.resolve(handle)? {
                Meant::Transaction(hash) => self.transaction(hash),
                Meant::Account(..) => self.shown_account(target, history),
                Meant::Write(_) => Err(HandleError::is_a_write(handle).into()),
                Meant::Event { .. } => self.event_of(handle, None),
                Meant::Simulation(_) => self.sim_of(handle, None),
                Meant::View(_) => Err(QueryError::Usage(format!(
                    "{handle} is a View: `ethm call {handle}` runs it again"
                ))),
            },
            _ => self.shown_account(target, history),
        }
    }

    fn shown_account(mut self, target: &Target, history: usize) -> Result<Answer, QueryError> {
        let resolved = self.account(target)?;
        let address = resolved.address;
        self.is_target(address);
        let mut asking = None;
        let (data, names) = self.settled(|command| {
            // What is known of a contract is enough to ask for the rest at
            // once. A name mostly stands for a wallet, and its block is known
            // already. So then what is at the address is asked for with what a
            // wallet has.
            if command.head.is_none() {
                command.learn(&[address])?;
            }
            if command.recall(address).is_none()
                && let Some(card) = command.wallet_card(&resolved, history)?
            {
                let names = card.names();
                return Ok(Some((Data::Wallet(Box::new(card)), names)));
            }
            if asking.is_none() {
                asking = Some((command.ask_recent(address)?, command.ask_root(address)?));
            }
            let card = command.contract_card(&resolved)?;
            Ok(card.map(|mut card| {
                if let Some((recent, root)) = &asking {
                    card.recent = command.recent(recent);
                    card.storage = root.get();
                }
                let names = card.names();
                (Data::Contract(Box::new(card)), names)
            }))
        })?;
        Ok(self.finish(data, names))
    }
}
