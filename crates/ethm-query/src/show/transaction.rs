//! A transaction: what it called, and what moved.

use std::collections::BTreeMap;

use alloy_json_abi::Event;
use alloy_primitives::{Address, B256, U256};
use ethm_providers::{
    BlockRef, FunctionName, Log, NameOrigin, Pinned, Receipt, Selector, StateQuery,
};
use ethm_views::Value;

use crate::{
    answer::{Answer, At, CallCard, Data, DecodedEvent, Money, Moved, Shown, TransactionCard},
    decode,
    engine::{Command, QueryError},
    known::Questions,
};

/// The most tokens that are asked what they are for one transaction.
const MOST_TOKENS: usize = 60;

/// What moved of one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Thing {
    /// Of a token, or of the chain's own coin at the address zero.
    Token(Address),
    /// One item of a collection.
    Item(Address, U256),
}

/// What is left of a thing: how much, and whether it is a loss.
type Left = (Thing, U256, bool);

/// The sum of what came and what went, by account and by thing.
#[derive(Default)]
struct Ledger {
    /// The accounts in the order they are met.
    accounts: Vec<Address>,
    sums: BTreeMap<(Address, Thing), (U256, U256)>,
}

impl Ledger {
    fn moves(&mut self, from: Address, to: Address, thing: Thing, count: U256) {
        for (account, is_gain) in [(from, false), (to, true)] {
            // Nobody holds what is minted or burned.
            if account.is_zero() || count.is_zero() {
                continue;
            }
            if !self.accounts.contains(&account) {
                self.accounts.push(account);
            }
            let (gained, lost) = self.sums.entry((account, thing)).or_default();
            let sum = if is_gain { gained } else { lost };
            *sum = sum.saturating_add(count);
        }
    }

    /// What is left for each account.
    fn net(self) -> Vec<(Address, Vec<Left>)> {
        let of = |account: Address| {
            let sums = self.sums.iter().filter(|((of, _), _)| *of == account);
            let left = sums.filter(|(_, (gained, lost))| gained != lost);
            let left = left.map(|((_, thing), (gained, lost))| {
                (*thing, gained.abs_diff(*lost), lost > gained)
            });
            (account, left.collect::<Vec<_>>())
        };
        let all = self.accounts.iter().map(|it| of(*it));
        all.filter(|(_, left)| !left.is_empty()).collect()
    }
}

impl Command<'_> {
    /// The transaction with its receipt, then what is at the address it
    /// called and what its tokens are, both in its own block.
    pub(super) fn transaction(mut self, hash: B256) -> Result<Answer, QueryError> {
        let sent = self.rpc.transaction(hash)?;
        let (transaction, receipt) = (sent.transaction, sent.receipt);
        let logs: Vec<Log> = receipt.iter().flat_map(|it| it.logs.clone()).collect();
        self.about = Some(receipt.as_ref().map(|it| At {
            number: it.block_number.to(),
            hash: it.block_hash,
            time: None,
            is_final: sent.is_final,
        }));

        // All that is asked from here on is what something is called, and that
        // is a matter of the block: a token or a proxy can be another one
        // since.
        if let Some(receipt) = &receipt {
            self.at = BlockRef::At(Pinned {
                number: receipt.block_number.to(),
                hash: receipt.block_hash,
            });
        }
        let selector = decode::selector(&transaction.input).filter(|_| transaction.to.is_some());
        if let Some(to) = transaction.to {
            self.wants(to, selector.map(FunctionName::Selector));
        }
        let named = self.settled(|command| command.names_around(transaction.to, &logs));
        let questions = match named {
            Ok(questions) => questions,
            // What moved is in the receipt still. It is shown as it is there,
            // and not by what a contract says in another block.
            Err(QueryError::Node(failure)) => {
                self.note(&format!(
                    "what its contracts said in that block is missing: {failure}"
                ));
                self.drop_unsettled();
                Questions::default()
            }
            Err(error) => return Err(error),
        };

        let called = transaction.to.and_then(|to| self.contract(to));
        let abi = called.as_ref().and_then(|it| it.abi());
        let knows = |selector| {
            abi.is_some_and(|(abi, _)| abi.functions().any(|it| it.selector() == selector))
        };
        // One question to the database for all that nobody names.
        let mut open: Vec<Selector> = Vec::new();
        open.extend(selector.filter(|it| !knows(*it)).map(Selector::Function));
        for log in &logs {
            if let Some(topic) = log.topics.first()
                && self.event(log).is_none()
                && !open.contains(&Selector::Event(*topic))
            {
                open.push(Selector::Event(*topic));
            }
        }
        let signatures = self.signatures(open);
        let call = (transaction.to.is_some() && !transaction.input.is_empty()).then(|| {
            let known = selector.and_then(|it| signatures.get(&Selector::Function(it)));
            let known = known.map_or(&[][..], Vec::as_slice);
            let mut function = decode::function(&transaction.input, abi, known);
            if let Some(arguments) = function.as_mut().and_then(|it| it.arguments.as_mut()) {
                self.name_accounts(arguments);
            }
            CallCard {
                data: transaction.input.clone(),
                function,
            }
        });
        let events = logs
            .iter()
            .map(|log| self.decoded(log, &questions, &signatures));
        let events: Vec<DecodedEvent> = events.collect();

        let succeeded = receipt.as_ref().and_then(Receipt::succeeded);
        let created = receipt.as_ref().and_then(|it| it.contract_address);
        let mut ledger = Ledger::default();
        let receiver = transaction.to.or(created);
        if let Some(to) = receiver.filter(|_| succeeded == Some(true)) {
            let coin = Thing::Token(Address::ZERO);
            // A contract can have sent it on, and only a trace says so.
            let to = if call.is_some() { Address::ZERO } else { to };
            ledger.moves(transaction.from, to, coin, transaction.value);
        }
        let mut unwraps = false;
        let that_count = logs.iter().zip(&events);
        for (log, event) in that_count.filter(|_| succeeded == Some(true)) {
            unwraps |= self.enter(&mut ledger, log, event);
        }
        let mut net = ledger.net();
        net.sort_by_key(|(account, _)| *account != transaction.from);
        if unwraps || (call.is_some() && !transaction.value.is_zero() && succeeded == Some(true)) {
            self.note(&format!(
                "what contracts did with {} is in no receipt, so it is not in what moved",
                self.engine.chain.coin.unwrap_or("the chain's own coin")
            ));
        }
        if receipt.is_some() && succeeded.is_none() {
            self.note("its receipt does not say whether it succeeded, so what moved is not known");
        }
        let mut moved = Vec::new();
        for (account, left) in net {
            let money = left
                .into_iter()
                .map(|(thing, count, negative)| match thing {
                    Thing::Item(token, id) => Money::Item {
                        token: self.party(token),
                        id,
                        negative,
                    },
                    Thing::Token(token) => {
                        let of = self.token(token);
                        let of = of.ok_or_else(|| self.party(token));
                        Money::new(of, count, negative)
                    }
                });
            let net = money.collect();
            moved.push(Moved {
                account: self.party(account),
                net,
            });
        }

        let gas_used = receipt.as_ref().map(|it| it.gas_used);
        let price = receipt.as_ref().and_then(|it| it.effective_gas_price);
        let card = TransactionCard {
            hash,
            index: receipt.as_ref().map(|it| it.transaction_index.to()),
            succeeded,
            from: self.party(transaction.from),
            to: transaction.to.map(|it| self.party(it)),
            created: created.map(|it| self.party(it)),
            value: transaction.value,
            call,
            nonce: transaction.nonce,
            gas_limit: transaction.gas,
            gas_used,
            paid: gas_used
                .zip(price)
                .and_then(|(gas, price)| gas.checked_mul(price)),
            moved,
            events,
        };
        let names = card.names();
        Ok(self.finish(Data::Transaction(Box::new(card)), names))
    }

    /// Asks in one round trip what the contracts in a transaction are called:
    /// the one it calls, those of its logs that the session has met, and the
    /// tokens that moved. None when one of them changed since it was known.
    fn names_around(
        &mut self,
        to: Option<Address>,
        logs: &[Log],
    ) -> Result<Option<Questions>, QueryError> {
        let mut questions = Questions::default();
        for log in logs {
            if questions.calls.len() < 3 * MOST_TOKENS {
                self.with_event(log, |_, rule, place| {
                    self.ask_rule(&mut questions, rule, place);
                });
            }
        }
        // An account that something moved from or to is in the topics.
        let in_topics = logs.iter().flat_map(|it| it.topics.iter().skip(1));
        let in_topics = in_topics.filter(|it| it[..12].iter().all(|byte| *byte == 0));
        let mut around: Vec<Address> = in_topics.map(|it| Address::from_word(*it)).collect();
        around.extend(logs.iter().map(|it| it.address));
        let mut about = self.met_before(&around);
        about.extend(to);
        let look = self.look(&about, &mut questions);
        if questions.calls.is_empty() && look.hints.codes.is_empty() {
            return Ok(Some(questions));
        }
        let query = StateQuery {
            calls: questions.calls.clone(),
            hints: look.hints.clone(),
            ..StateQuery::default()
        };
        let mut answer = self.rpc.read(self.at, &query)?;
        self.hold(answer.head);
        questions.hear(std::mem::take(&mut answer.calls));
        if !self.looked(&look, &answer, &questions)? {
            return Ok(None);
        }
        self.hear_tokens(&questions);
        let mut named = Vec::new();
        for log in logs {
            self.with_event(log, |_, rule, place| {
                named.extend(rule.named(place, &|call| questions.returned(call)));
            });
        }
        self.learn_named(named)?;
        if let Some(failure) = questions.unanswered() {
            self.note(&format!("not every token was read: {failure}"));
        }
        Ok(Some(questions))
    }

    /// The event that a log is, by the ABI of its emitter when that is known,
    /// or else by a standard.
    fn event(&self, log: &Log) -> Option<(Event, Option<NameOrigin>)> {
        let met = self.contract(log.address);
        let of_abi = met.as_ref().and_then(|it| {
            let (abi, origin) = it.abi()?;
            Some((decode::event_of(abi, log)?.clone(), Some(origin)))
        });
        of_abi.or_else(|| {
            let (event, _) = self.engine.units.of_event(&log.topics)?;
            Some((event.clone(), None))
        })
    }

    fn decoded(
        &mut self,
        log: &Log,
        questions: &Questions,
        signatures: &BTreeMap<Selector, Vec<String>>,
    ) -> DecodedEvent {
        let found = self.event(log);
        let mut fields = found
            .as_ref()
            .and_then(|(event, _)| decode::fields(event, log));
        if let Some(fields) = &mut fields {
            self.with_event(log, |_, rule, place| {
                let token = |address| self.token(address);
                rule.read(place, fields, &|call| questions.returned(call), &token);
            });
            self.name_accounts(fields);
        }
        let (name, origin) = match found {
            Some((event, origin)) => (Some(event.name), origin),
            None => {
                let topic = log.topics.first().map(|it| Selector::Event(*it));
                let known = topic.and_then(|it| signatures.get(&it)?.first().cloned());
                let name = known.and_then(|it| Some(it.split_once('(')?.0.to_owned()));
                let origin = name.is_some().then_some(NameOrigin::FourByte);
                (name, origin)
            }
        };
        DecodedEvent {
            index: log.log_index.to(),
            emitter: self.party(log.address),
            name,
            origin,
            fields,
            topics: log.topics.clone(),
            data: log.data.clone(),
        }
    }

    /// Enters what an event says that moved, and says whether it turned a
    /// token into ETH.
    fn enter(&self, ledger: &mut Ledger, log: &Log, event: &DecodedEvent) -> bool {
        let token = Thing::Token(log.address);
        let mut unwraps = false;
        self.with_event(log, |standard, rule, place| {
            let Some(fields) = event.fields.as_deref() else {
                return;
            };
            match (standard.name.as_str(), fields) {
                ("Transfer", [from, to, last]) => {
                    if let (Some(from), Some(to), Some(last)) = (who(from), who(to), count(last)) {
                        match log.topics.len() {
                            4 => {
                                ledger.moves(from, to, Thing::Item(log.address, last), U256::ONE);
                            }
                            _ => ledger.moves(from, to, token, last),
                        }
                    }
                }
                // The token is made of ETH and turned back into it.
                ("Deposit", [account, wad]) if !rule.tokens(place).is_empty() => {
                    if let (Some(account), Some(wad)) = (who(account), count(wad)) {
                        ledger.moves(Address::ZERO, account, token, wad);
                    }
                }
                ("Withdrawal", [account, wad]) if !rule.tokens(place).is_empty() => {
                    if let (Some(account), Some(wad)) = (who(account), count(wad)) {
                        ledger.moves(account, Address::ZERO, token, wad);
                        unwraps = true;
                    }
                }
                _ => {}
            }
        });
        unwraps
    }

    /// Gives `with` the event of a standard that a log is, when it is one,
    /// with its rule and the emitter as the rule sees it.
    fn with_event(
        &self,
        log: &Log,
        with: impl FnOnce(&Event, &crate::units::Rule, &crate::units::Place<'_>),
    ) {
        if let Some((event, rule)) = self.engine.units.of_event(&log.topics) {
            let label = self.label(log.address);
            let pool = log.topics.get(1).copied();
            with(
                event,
                rule,
                &self.place(log.address, label.as_deref(), pool),
            );
        }
    }
}

fn who(shown: &Shown) -> Option<Address> {
    match shown.value {
        Value::Address(address) => Some(address),
        _ => None,
    }
}

fn count(shown: &Shown) -> Option<U256> {
    match shown.value {
        Value::Uint(count) => Some(count),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_goes_through_an_account_is_no_gain() {
        let [user, router, pool] = [1, 2, 3].map(Address::repeat_byte);
        let token = Thing::Token(Address::repeat_byte(9));
        let mut ledger = Ledger::default();
        ledger.moves(user, router, token, U256::from(5));
        ledger.moves(router, pool, token, U256::from(5));
        ledger.moves(
            Address::ZERO,
            user,
            Thing::Item(pool, U256::from(7)),
            U256::ONE,
        );
        assert_eq!(
            ledger.net(),
            [
                (
                    user,
                    vec![
                        (token, U256::from(5), true),
                        (Thing::Item(pool, U256::from(7)), U256::ONE, false)
                    ]
                ),
                (pool, vec![(token, U256::from(5), false)]),
            ]
        );
    }
}
