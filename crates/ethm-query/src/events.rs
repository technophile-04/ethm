//! What logs say: which event each one is, what its contracts are called, and
//! what moved by it. Every question that shows logs decodes them here.

use std::collections::{BTreeMap, BTreeSet};

use alloy_json_abi::Event;
use alloy_primitives::{Address, B256, U256, U512};
use ethm_providers::{Log, NameOrigin, Selector, StateQuery};
use ethm_views::Value;

use crate::{
    answer::{DecodedEvent, Money, Moved, Shown},
    decode,
    engine::{Command, QueryError},
    known::Questions,
    total::Total,
    units::{Place, Rule},
};

/// The most tokens that are asked what they are for one transaction.
const MOST_TOKENS: usize = 60;

/// What moved of one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Thing {
    /// Of a token, or of the chain's own coin at the address zero.
    Token(Address),
    /// One item of a collection.
    Item(Address, U256),
}

/// What came to an account of one thing and what went.
#[derive(Clone, Copy, Debug, Default)]
struct Sum {
    total: Total,
    /// The most that moved at once: how much, whether it went, and by which
    /// transaction.
    largest: Option<(U256, bool, B256)>,
}

/// What is left of a thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Left {
    pub(crate) thing: Thing,
    pub(crate) total: Total,
    /// The most that moved at once, whether it went, and the transaction.
    pub(crate) largest: (U256, bool, B256),
}

/// The sum of what came and what went, by account and by thing.
#[derive(Default)]
pub(crate) struct Ledger {
    /// The accounts in the order they are met.
    accounts: Vec<Address>,
    known: BTreeSet<Address>,
    sums: BTreeMap<(Address, Thing), Sum>,
}

impl Ledger {
    /// Enters that a transaction moved something.
    pub(crate) fn moves(
        &mut self,
        from: Address,
        to: Address,
        thing: Thing,
        count: U256,
        by: B256,
    ) {
        for (account, is_gain) in [(from, false), (to, true)] {
            // Nobody holds what is minted or burned.
            if account.is_zero() || count.is_zero() {
                continue;
            }
            if self.known.insert(account) {
                self.accounts.push(account);
            }
            let sum = self.sums.entry((account, thing)).or_default();
            sum.total.add(count, !is_gain);
            if sum.largest.is_none_or(|(most, ..)| count > most) {
                sum.largest = Some((count, !is_gain, by));
            }
        }
    }

    /// What is left for each account.
    pub(crate) fn net(&self) -> Vec<(Address, Vec<Left>)> {
        let all = self.accounts.iter().map(|it| (*it, self.left(*it)));
        all.filter(|(_, left)| !left.is_empty()).collect()
    }

    /// What is left for one account.
    pub(crate) fn left(&self, account: Address) -> Vec<Left> {
        let first = (account, Thing::Token(Address::ZERO));
        let its = self.sums.range(first..);
        let its = its.take_while(|((of, _), _)| *of == account);
        its.filter_map(|((_, thing), sum)| {
            (!sum.total.is_zero()).then_some(Left {
                thing: *thing,
                total: sum.total,
                largest: sum.largest?,
            })
        })
        .collect()
    }
}

impl Command<'_> {
    /// Asks in one round trip what the contracts around some logs are called:
    /// those in `to`, those of the logs that the session has met, and the
    /// tokens that moved. None when one of them changed since it was known.
    pub(crate) fn names_around<'l>(
        &mut self,
        to: &[Address],
        logs: impl Iterator<Item = &'l Log> + Clone,
    ) -> Result<Option<Questions>, QueryError> {
        let mut questions = Questions::default();
        for log in logs.clone() {
            if questions.calls.len() < 3 * MOST_TOKENS {
                self.with_event(log, |_, rule, place| {
                    self.ask_rule(&mut questions, rule, place);
                });
            }
        }
        // An account that something moved from or to is in the topics.
        let in_topics = logs.clone().flat_map(|it| it.topics.iter().skip(1));
        let in_topics = in_topics.filter(|it| it[..12].iter().all(|byte| *byte == 0));
        let mut around: Vec<Address> = in_topics.map(|it| Address::from_word(*it)).collect();
        around.extend(logs.clone().map(|it| it.address));
        around.sort_unstable();
        around.dedup();
        let mut about = self.met_before(&around);
        about.extend(to);
        let look = self.look(&about, &mut questions);
        let needed = self.needed(logs.clone(), &|rule, place| self.named_before(rule, place));
        if questions.calls.is_empty() && look.hints.codes.is_empty() {
            self.hold_units(&needed);
            return Ok(Some(questions));
        }
        let query = StateQuery {
            calls: questions.calls.clone(),
            hints: look.hints.clone(),
            ..StateQuery::default()
        };
        let at = self.at;
        let mut answer = self.beside_spans(&needed, |rpc| rpc.read(at, &query))?;
        self.hold(answer.head);
        questions.hear(std::mem::take(&mut answer.calls));
        if !self.looked(&look, &answer, &questions)? {
            return Ok(None);
        }
        self.hear_tokens(&questions);
        let of_place = |rule: &Rule, place: &Place<'_>| {
            let named = rule.named(place, &|call| questions.returned(call));
            named.into_iter()
        };
        let mut named = Vec::new();
        for log in logs.clone() {
            self.with_event(log, |_, rule, place| named.extend(of_place(rule, place)));
        }
        let needed = self.needed(logs, &|rule, place| {
            of_place(rule, place).map(|(_, token)| token).collect()
        });
        self.learn_named(named, &needed)?;
        self.hold_units(&needed);
        if let Some(failure) = questions.unanswered() {
            self.note(&format!("not every token was read: {failure}"));
        }
        Ok(Some(questions))
    }

    /// The event that a log is: by the ABI of the code that its emitter runs
    /// when that is known, or else by a standard, or by what the question itself says.
    pub(crate) fn event(&self, log: &Log) -> Option<(Event, Option<NameOrigin>)> {
        let met = self.runs_at(log.address);
        let of_abi = met.as_ref().and_then(|it| {
            let (abi, origin) = it.abi()?;
            Some((decode::event_of(abi, log)?.clone(), Some(origin)))
        });
        let of_standard = || {
            let (event, _) = self.engine.units.of_event(&log.topics)?;
            Some((event.clone(), None))
        };
        let of_question = || {
            let is_it = |it: &&Event| decode::is_of(it, log);
            Some((self.written.iter().find(is_it)?.clone(), None))
        };
        of_abi.or_else(of_standard).or_else(of_question)
    }

    /// The signatures of a database for the logs that nothing else names, and
    /// for `others`, in one question.
    pub(crate) fn signatures_around<'l>(
        &mut self,
        logs: impl Iterator<Item = &'l Log>,
        others: Vec<Selector>,
    ) -> BTreeMap<Selector, Vec<String>> {
        let mut open = others;
        let mut seen: BTreeSet<(Address, B256, usize)> = BTreeSet::new();
        for log in logs {
            if let Some(topic) = log.topics.first()
                && seen.insert((log.address, *topic, log.topics.len()))
                && self.event(log).is_none()
                && !open.contains(&Selector::Event(*topic))
            {
                open.push(Selector::Event(*topic));
            }
        }
        self.signatures(open)
    }

    /// A log with its names, and with its amounts by what was asked about the
    /// tokens around it.
    pub(crate) fn decoded(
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
            block: log.block_number.to(),
            block_hash: log.block_hash,
            transaction: log.transaction_hash,
            emitter: self.party(log.address),
            name,
            origin,
            fields,
            topics: log.topics.clone(),
            data: log.data.clone(),
        }
    }

    /// Enters what an event of a standard says that moved, and says whether it
    /// turned a token into ETH. None when it says nothing of who has what.
    pub(crate) fn enter(&self, ledger: &mut Ledger, log: &Log) -> Option<bool> {
        let token = Thing::Token(log.address);
        let by = log.transaction_hash;
        let mut entered = None;
        self.with_event(log, |standard, rule, place| {
            let Some(fields) = decode::fields(standard, log) else {
                return;
            };
            let is_its = || !rule.tokens(place).is_empty();
            match (standard.name.as_str(), &fields[..]) {
                ("Transfer", [from, to, last]) => {
                    if let (Some(from), Some(to), Some(last)) = (who(from), who(to), count(last)) {
                        let (thing, count) = match log.topics.len() {
                            4 => (Thing::Item(log.address, last), U256::ONE),
                            _ => (token, last),
                        };
                        ledger.moves(from, to, thing, count, by);
                        entered = Some(false);
                    }
                }
                // The token is made of ETH and turned back into it.
                ("Deposit", [account, wad]) if is_its() => {
                    if let (Some(account), Some(wad)) = (who(account), count(wad)) {
                        ledger.moves(Address::ZERO, account, token, wad, by);
                        entered = Some(false);
                    }
                }
                ("Withdrawal", [account, wad]) if is_its() => {
                    if let (Some(account), Some(wad)) = (who(account), count(wad)) {
                        ledger.moves(account, Address::ZERO, token, wad, by);
                        entered = Some(true);
                    }
                }
                _ => {}
            }
        });
        entered
    }

    /// So much of a thing, by what its token said of itself.
    pub(crate) fn money(&self, thing: Thing, count: U512, negative: bool) -> Money {
        match thing {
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
        }
    }

    /// What is left of each thing, with its name.
    pub(crate) fn monies(&self, left: &[Left]) -> Vec<Money> {
        let money = |it: &Left| self.money(it.thing, it.total.size(), it.total.is_negative());
        left.iter().map(money).collect()
    }

    pub(crate) fn moved(&self, net: &[(Address, Vec<Left>)]) -> Vec<Moved> {
        net.iter()
            .map(|(account, left)| Moved {
                account: self.party(*account),
                net: self.monies(left),
            })
            .collect()
    }

    /// Gives `with` the event of a standard that a log is, when it is one,
    /// with its rule and the emitter as the rule sees it.
    pub(crate) fn with_event(&self, log: &Log, with: impl FnOnce(&Event, &Rule, &Place<'_>)) {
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

pub(crate) fn who(shown: &Shown) -> Option<Address> {
    match shown.value {
        Value::Address(address) => Some(address),
        _ => None,
    }
}

pub(crate) fn count(shown: &Shown) -> Option<U256> {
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
        let item = Thing::Item(pool, U256::from(7));
        let by = B256::repeat_byte(1);
        let mut ledger = Ledger::default();
        ledger.moves(user, router, token, U256::from(5), by);
        ledger.moves(router, pool, token, U256::from(5), by);
        ledger.moves(Address::ZERO, user, item, U256::ONE, by);
        let left = |thing, count: u64, negative| {
            let count = U256::from(count);
            let mut total = Total::default();
            total.add(count, negative);
            Left {
                thing,
                total,
                largest: (count, negative, by),
            }
        };
        assert_eq!(
            ledger.net(),
            [
                (user, vec![left(token, 5, true), left(item, 1, false)]),
                (pool, vec![left(token, 5, false)]),
            ]
        );
    }

    /// A token can say that it moved more than there can be of anything.
    #[test]
    fn a_sum_is_exact_when_a_token_says_the_largest_number_twice() {
        let [one, other] = [1, 2].map(Address::repeat_byte);
        let token = Thing::Token(Address::repeat_byte(9));
        let mut ledger = Ledger::default();
        ledger.moves(one, other, token, U256::MAX, B256::ZERO);
        ledger.moves(other, one, token, U256::MAX, B256::ZERO);
        assert_eq!(ledger.net(), []);
        ledger.moves(one, other, token, U256::ONE, B256::ZERO);
        let left = |it| {
            let [left] = ledger.left(it)[..] else {
                panic!("one thing moved");
            };
            (left.total.size(), left.total.is_negative())
        };
        assert_eq!(left(one), (U512::ONE, true));
        assert_eq!(left(other), (U512::ONE, false));

        ledger.moves(one, other, token, U256::MAX, B256::ZERO);
        let [left] = ledger.left(other)[..] else {
            panic!("one thing moved");
        };
        assert_eq!(left.total.size(), U512::ONE << 256_usize);
    }

    #[test]
    fn the_largest_move_is_kept_with_its_transaction() {
        let [one, other] = [1, 2].map(Address::repeat_byte);
        let token = Thing::Token(Address::repeat_byte(9));
        let mut ledger = Ledger::default();
        for (count, by) in [(3, 1), (9, 2), (4, 3)] {
            ledger.moves(one, other, token, U256::from(count), B256::repeat_byte(by));
        }
        ledger.moves(other, one, token, U256::from(8), B256::repeat_byte(4));
        let [left] = ledger.left(one)[..] else {
            panic!("one thing moved");
        };
        assert_eq!(
            (left.total.size(), left.total.is_negative()),
            (U512::from(8), true)
        );
        assert_eq!(left.largest, (U256::from(9), true, B256::repeat_byte(2)));
    }
}
