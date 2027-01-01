//! `show`: what is this?

mod block;
mod contract;
mod transaction;
mod wallet;

use crate::{
    answer::{Answer, Data},
    engine::{Command, HandleError, Meant, QueryError},
    target::Target,
};

impl Command<'_> {
    pub(crate) fn show(self, target: &Target) -> Result<Answer, QueryError> {
        match target {
            Target::Block(_) => self.block(),
            Target::Transaction(hash) => self.transaction(*hash),
            Target::Handle(handle) => match self.handles.resolve(handle)? {
                Meant::Transaction(hash) => self.transaction(hash),
                Meant::Account(..) => self.shown_account(target),
                Meant::Write(_) => Err(HandleError::is_a_write(handle).into()),
                Meant::Event { .. } => self.event_of(handle, None),
                Meant::Simulation(_) => self.sim_of(handle, None),
                Meant::View(_) => Err(QueryError::Usage(format!(
                    "{handle} is a View: `ethm call {handle}` runs it again"
                ))),
            },
            _ => self.shown_account(target),
        }
    }

    fn shown_account(mut self, target: &Target) -> Result<Answer, QueryError> {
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
                && let Some(card) = command.wallet_card(&resolved)?
            {
                let names = card.names();
                return Ok(Some((Data::Wallet(Box::new(card)), names)));
            }
            if asking.is_none() {
                asking = Some(command.ask_recent(address)?);
            }
            let card = command.contract_card(&resolved)?;
            Ok(card.map(|mut card| {
                card.recent = asking.as_ref().and_then(|it| command.recent(it));
                let names = card.names();
                (Data::Contract(Box::new(card)), names)
            }))
        })?;
        Ok(self.finish(data, names))
    }
}
