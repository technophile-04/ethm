//! `diff`: what a contract says at one block and at another, and what it
//! emitted between the two.

use std::{panic::resume_unwind, thread};

use alloy_primitives::{B256, b256};
use ethm_providers::{BlockRange, BlockRef, Enough, FunctionName, LogFilter, Resolved};
use serde::{Deserialize, Serialize};

use crate::{
    answer::{
        Answer, At, Blocks, ContractCard, Data, DecodedEvent, DiffCard, Kind, Read, ReadChange,
        RunChange,
    },
    engine::{Asked, Command, QueryError},
    logs::{BlocksAsked, Heard, Last, MOST_EVENTS},
    target::BlockAt,
};

/// How many blocks are between the two when nobody says.
pub const USUAL_DIFF: u64 = 10;
/// How many kinds of event have one of them shown.
const SAMPLES: usize = 4;
/// `Upgraded(address)`.
const UPGRADED: B256 = b256!("bc7cd75a20ee27fd9adebab32041f755214dbc6bffa90cc0225b39da2e5c2d3b");

/// What `diff` is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffAsked {
    /// The contract.
    pub target: String,
    /// The block at whose end it starts.
    pub after: Option<BlockAt>,
    /// How far it goes back, when nobody names the start.
    pub last: Option<Last>,
    /// The block at whose end it ends.
    pub to: Option<BlockAt>,
}

impl Command<'_> {
    pub(crate) fn diff(mut self, asked: &DiffAsked) -> Result<Answer, QueryError> {
        let head = self.pin()?;
        let resolved = self.address(&asked.target)?;
        // One block more than there are between the two.
        let blocks = BlocksAsked {
            last: asked.last.map(|last| match last {
                Last::Blocks(count) => Last::Blocks(count.saturating_add(1)),
                seconds => seconds,
            }),
            from: asked.after,
            to: asked.to,
        };
        let range = self.range(&blocks, USUAL_DIFF + 1, head)?;
        if range.from == range.to {
            return Err(QueryError::Usage(format!(
                "`diff` compares two blocks, and both are block {}",
                range.to
            )));
        }
        if range.to != head.number {
            self.head = None;
            self.at = BlockRef::Number(range.to);
        }
        let mut before = self.engine.command(&Asked {
            at: BlockRef::Number(range.from).into(),
            handles: self.handles,
            until: self.until,
        })?;
        let between = BlockRange {
            from: range.from + 1,
            to: range.to,
        };
        let filter = LogFilter {
            addresses: vec![resolved.address],
            topics: Vec::new(),
        };
        let enough = Enough {
            logs: Some(MOST_EVENTS),
            until: self.until,
            ..Enough::default()
        };
        // Neither end says anything about what to ask at the other.
        let rpc = self.rpc.clone();
        before.rpc = rpc.clone();
        let (new, old, newest) = thread::scope(|scope| {
            let old = scope.spawn(|| before.card_of(&resolved));
            let newest = scope.spawn(|| rpc.newest_logs(&filter, between, enough));
            (self.card_of(&resolved), old.join(), newest.join())
        });
        let new = new?;
        // An old block can be out of reach, and the events are there still.
        let old = match old.unwrap_or_else(|panic| resume_unwind(panic)) {
            Ok(old) => Some(old),
            Err(QueryError::Node(failure)) => {
                self.note(&format!(
                    "what it returned at block {} is not compared: {failure}",
                    range.from
                ));
                None
            }
            Err(_) if before.wallets.contains_key(&resolved.address) => {
                self.note(&format!("there was no contract at block {}", range.from));
                None
            }
            Err(error) => return Err(error),
        };
        for note in &before.notes {
            self.note(note);
        }
        let from = match before.head {
            Some(head) => head,
            None => self.rpc.head(BlockRef::Number(range.from))?,
        };
        let to = self.pin()?;
        let newest = newest.unwrap_or_else(|panic| resume_unwind(panic))?;
        let is_other = |it: &ethm_providers::Log| {
            it.block_number.to::<u64>() == to.number && it.block_hash != to.hash
        };
        if newest.logs.iter().any(is_other) {
            return Err(QueryError::replaced(&self.rpc));
        }
        let heard: Vec<Heard> = newest.logs.into_iter().map(|it| self.hear(it)).collect();
        let kinds = self.kinds(heard.iter());
        let mut samples: Vec<&Heard> = Vec::new();
        for it in heard.iter().rev() {
            let topic = it.log.topics.first();
            if samples.len() < SAMPLES && samples.iter().all(|it| it.log.topics.first() != topic) {
                samples.push(it);
            }
        }
        let logs = || samples.iter().map(|it| &it.log);
        self.amounts_in(logs());
        let questions = self.settled(|command| command.names_around(&[], logs()))?;
        let signatures = self.signatures_around(logs(), Vec::new());
        let samples = logs().map(|log| self.decoded(log, &questions, &signatures));
        let mut samples: Vec<_> = samples.collect();
        let place = |it: &DecodedEvent| {
            let is_it =
                |(kind, _): &(Kind, usize)| kind.name == it.name && kind.origin == it.origin;
            kinds.iter().position(is_it).unwrap_or(kinds.len())
        };
        samples.sort_by_key(place);

        let compared = old.as_ref().map(|old| reads(old, &new));
        let (changed, same) = compared.unwrap_or_default();
        let at = |head: ethm_providers::Head| At {
            number: head.number,
            hash: head.hash,
            time: Some(head.timestamp),
            is_final: None,
        };
        let runs = old.as_ref().and_then(|old| run_change(old, &new, &heard));
        let card = DiffCard {
            from: at(from),
            to: at(to),
            blocks: Blocks {
                from: newest.from,
                to: between.to,
                seconds: to.timestamp.checked_sub(from.timestamp),
                asked: (newest.from != between.from).then_some(between.from),
            },
            is_compared: old.is_some(),
            runs,
            balance: old.map_or(new.balance, |old| old.balance),
            changed,
            same,
            count: heard.len(),
            kinds,
            samples,
            has_change_lists: to.has_change_list,
            after: new,
        };
        let names = card.names();
        Ok(self.finish(Data::Diff(Box::new(card)), names))
    }

    fn card_of(&mut self, resolved: &Resolved) -> Result<ContractCard, QueryError> {
        let address = resolved.address;
        self.wants(address, None::<FunctionName>);
        self.is_target(address);
        self.settled(|command| {
            command.learn(&[address])?;
            if command.wallets.contains_key(&address) {
                return Err(QueryError::Usage(format!(
                    "`diff` compares a contract at two blocks, and there is none at {address}: `ethm tail {address}` has what an account did"
                )));
            }
            command.contract_card(resolved)
        })
    }
}

/// The functions that return another thing at both ends, and how many return the
/// same.
fn reads(old: &ContractCard, new: &ContractCard) -> (Vec<ReadChange>, usize) {
    let find = |card: &ContractCard, function: &str| {
        let mut reads = card.reads.iter();
        let read = reads.find(|it| it.function == function);
        read.map(|it| it.outputs.clone())
    };
    let is_gone = |it: &&Read| new.reads.iter().all(|now| now.function != it.function);
    let all = new.reads.iter().chain(old.reads.iter().filter(is_gone));
    let mut changed: Vec<ReadChange> = all
        .map(|it| ReadChange {
            function: it.function.clone(),
            before: find(old, &it.function),
            after: find(new, &it.function),
        })
        .collect();
    let all = changed.len();
    changed.retain(|it| it.before != it.after);
    let same = all - changed.len();
    (changed, same)
}

/// Whose code it ran before and runs now, when that is not the same.
fn run_change(old: &ContractCard, new: &ContractCard, heard: &[Heard]) -> Option<RunChange> {
    let behind = |card: &ContractCard| {
        let proxy = card.proxy.as_ref()?;
        proxy.implementation.clone()
    };
    let code = |card: &ContractCard| {
        let behind = card.proxy.as_ref().and_then(|it| it.code.clone());
        (card.code.hash, behind.map(|it| it.hash))
    };
    let address = |card: &ContractCard| behind(card).map(|it| it.address);
    if address(old) == address(new) && code(old) == code(new) {
        return None;
    }
    // By the standard a proxy says so itself, in the transaction that did it.
    // The ABI of the code it runs now need not have that event.
    let is_it = |it: &&Heard| {
        let topics = &it.log.topics;
        let word = address(new).map(|it| it.into_word());
        topics.first() == Some(&UPGRADED) && topics.get(1).copied() == word
    };
    let by = heard.iter().rev().find(is_it);
    Some(RunChange {
        before: behind(old),
        after: behind(new),
        by: by.map(|it| -> (u64, B256) { (it.log.block_number.to(), it.log.transaction_hash) }),
    })
}
