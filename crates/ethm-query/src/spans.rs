//! Whether a token had one unit in all the blocks that amounts of it are of.
//!
//! A token can say other decimals in every block. An amount is in those that
//! its token had when it moved, so a number of an older block is scaled by the
//! decimals of the block of the answer only when the token said the same in
//! both, and amounts are added up only when it said so in the block of each.
//! What nobody said is not taken for the same: then an amount is a whole
//! number.

use std::{
    collections::{BTreeMap, BTreeSet},
    thread,
    time::Instant,
};

use alloy_primitives::{Address, B256, U256};
use ethm_providers::{CallBlock, Called, ContractCall, Failure, Log, Pinned, Rpc, RpcFailure};

use crate::{
    engine::Command,
    known::DECIMALS,
    units::{self, Place, Rule, Source},
};

/// The most blocks that a token is asked for its decimals at the end of. It is
/// one call for each, which takes a node a second or two.
const MOST_BLOCKS: usize = 1_000;
/// How many blocks to ask about in one round trip.
const TOGETHER: usize = 144;

/// Whose token an amount is: that of a contract, of the pool in it when it
/// holds many, and which one of them. A pair is a token too, and names two
/// others.
type Spot = (Address, Option<B256>, Source);

/// What is known of the blocks that the amounts of an answer are of.
#[derive(Default)]
pub(crate) struct Spans {
    /// The blocks of each that there are amounts of.
    of: BTreeMap<Spot, BTreeSet<Pinned>>,
    /// What tokens said in this command.
    said: BTreeMap<(Moment, Address), Said>,
    /// Why nobody says more, once a node did not.
    failed: Option<RpcFailure>,
}

/// When each token has to have had the decimals that it has now.
pub(crate) type Needed = BTreeMap<Address, BTreeSet<Moment>>;

/// The state before a block or after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Moment {
    block: Pinned,
    is_after: bool,
}

/// What a token said of its decimals. None when it has none.
pub(crate) type Said = Option<U256>;

impl Moment {
    /// The end of a block.
    pub(crate) fn after(block: Pinned) -> Self {
        Self {
            block,
            is_after: true,
        }
    }

    /// Both sides of what happened in a block, since a token can change in the
    /// block itself. Nothing was before the first one.
    fn around(block: Pinned) -> impl Iterator<Item = Self> {
        let before = Self {
            block,
            is_after: false,
        };
        let before = (block.number > 0).then_some(before);
        before.into_iter().chain([Self::after(block)])
    }

    fn call_block(self) -> CallBlock {
        match self.is_after {
            true => CallBlock::At(self.block),
            false => CallBlock::Before(self.block),
        }
    }
}

impl Command<'_> {
    /// Notes in which blocks something says amounts, so that no token of them
    /// has a unit that is not the one of each. It has to be all that is added
    /// up or put in order, and not only what is shown.
    pub(crate) fn amounts_in<'l>(&mut self, logs: impl IntoIterator<Item = &'l Log>) {
        for log in logs {
            let block = Pinned {
                number: log.block_number.to(),
                hash: log.block_hash,
            };
            if let Some((_, rule)) = self.engine.units.of_event(&log.topics) {
                for spot in spots(rule, log.address, log.topics.get(1).copied()) {
                    self.spans.of.entry(spot).or_default().insert(block);
                }
            }
        }
    }

    /// The tokens of some logs, with the blocks that they have amounts in.
    /// `named` gives the tokens that a contract has to be asked for.
    pub(crate) fn needed<'l>(
        &self,
        logs: impl Iterator<Item = &'l Log>,
        named: &dyn Fn(&Rule, &Place<'_>) -> Vec<Address>,
    ) -> Needed {
        let mut needed = Needed::new();
        let mut seen: BTreeSet<Spot> = BTreeSet::new();
        for log in logs {
            self.with_event(log, |_, rule, place| {
                let spots: BTreeSet<Spot> = spots(rule, place.contract, place.pool).collect();
                if spots.is_subset(&seen) {
                    return;
                }
                // Another event can be about one of them alone, so all of them
                // are held to the blocks of each.
                let blocks = spots.iter().filter_map(|it| self.spans.of.get(it));
                let blocks: BTreeSet<Pinned> = blocks.flatten().copied().collect();
                for token in rule.tokens(place).into_iter().chain(named(rule, place)) {
                    let around = blocks.iter().flat_map(|it| Moment::around(*it));
                    needed.entry(token).or_default().extend(around);
                }
                seen.extend(spots);
            });
        }
        needed
    }

    /// The same, for tokens that say their amounts themselves.
    pub(crate) fn needed_by(&self, tokens: &[Address]) -> Needed {
        let of = |token: &Address| {
            let blocks = self.spans.of.get(&(*token, None, Source::Own))?.iter();
            Some((*token, blocks.flat_map(|it| Moment::around(*it)).collect()))
        };
        tokens.iter().filter_map(of).collect()
    }

    /// The tokens that a contract named before, for a question that goes out
    /// before it names them again.
    pub(crate) fn named_before(&self, rule: &Rule, place: &Place<'_>) -> Vec<Address> {
        let named = |it: ContractCall| self.engine.named.get(&(it.to, it.data));
        let questions = rule.questions(place).into_iter();
        questions.filter_map(named).flatten().collect()
    }

    /// Runs `ask`, and beside it asks tokens for the decimals they had in the
    /// blocks where they are needed.
    pub(crate) fn beside_spans<T>(&mut self, needed: &Needed, ask: impl FnOnce(&Rpc) -> T) -> T {
        let open = self.open(needed);
        if open.is_empty() {
            return ask(&self.rpc);
        }
        let (rpc, until) = (&self.rpc, self.until);
        let (answer, heard) = thread::scope(|scope| {
            let heard = scope.spawn(|| decimals_in(rpc, &open, until));
            (ask(rpc), heard.join())
        });
        let (said, failed) = heard.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        for ((moment, token), it) in &said {
            // A block of a chain on somebody's own machine can be changed.
            if self.rpc.is_public() {
                self.engine.decimals.keep((*moment, *token), *it);
            }
        }
        self.spans.said.extend(said);
        self.spans.failed = self.spans.failed.take().or(failed);
        answer
    }

    /// What tokens were not asked yet. When one is asked in a block, so are the
    /// others that are needed there: it is one call, and the same one whatever
    /// was asked before. One with amounts in too many blocks is not asked.
    fn open(&self, needed: &Needed) -> BTreeMap<Moment, Vec<Address>> {
        let mut open: BTreeMap<Moment, Vec<Address>> = BTreeMap::new();
        if self.has_no_units() || self.spans.failed.is_some() {
            return open;
        }
        for (token, moments) in needed {
            let moments = self.apart(moments);
            if token.is_zero() || moments.len() > MOST_BLOCKS {
                continue;
            }
            for moment in moments {
                open.entry(moment).or_default().push(*token);
            }
        }
        open.retain(|moment, tokens| {
            let mut tokens = tokens.iter();
            tokens.any(|token| self.said_in(*moment, *token).is_none())
        });
        open
    }

    /// Those that are not the same as another one. Before a block is after the
    /// last one, when that is there too. The end of the block of the answer is
    /// where tokens are asked what they are.
    fn apart(&self, moments: &BTreeSet<Moment>) -> Vec<Moment> {
        let ends = moments.iter().filter(|it| it.is_after);
        let ends: BTreeSet<u64> = ends.map(|it| it.block.number).collect();
        let head = self.head.map(|it| it.pinned());
        let is_apart = |it: &&Moment| match it.is_after {
            true => Some(it.block) != head,
            false => !ends.contains(&(it.block.number - 1)),
        };
        moments.iter().filter(is_apart).copied().collect()
    }

    fn said_in(&self, moment: Moment, token: Address) -> Option<Said> {
        let said = self.spans.said.get(&(moment, token)).copied();
        said.or_else(|| {
            let kept = self.engine.decimals.get(&(moment, token));
            kept.filter(|_| self.rpc.is_public())
        })
    }

    /// Takes the unit from every token that had another one in a block where it
    /// is needed, or of which nobody says that it had not. A note says so. The
    /// tokens were asked what they are before this.
    pub(crate) fn hold_units(&mut self, needed: &Needed) {
        if self.has_no_units() {
            return;
        }
        self.beside_spans(needed, |_| ());
        for (token, moments) in needed {
            let Some(now) = self.token(*token).filter(|_| !token.is_zero()) else {
                continue;
            };
            let now = U256::from(now.decimals);
            let is_same = |moment: Moment| match self.said_in(moment, *token) {
                // It may not have been there before.
                Some(None) => Some(!moment.is_after),
                Some(Some(then)) => Some(then == now),
                None => None,
            };
            let each: Vec<_> = self.apart(moments).into_iter().map(is_same).collect();
            let why = if each.contains(&Some(false)) {
                format!(
                    "{token} changed its decimals in these blocks, so amounts of it are whole numbers"
                )
            } else if !each.contains(&None) {
                continue;
            } else if each.len() > MOST_BLOCKS {
                format!(
                    "amounts are whole numbers where a token moved in more than {MOST_BLOCKS} blocks, since it can have other decimals in each: ask for fewer blocks"
                )
            } else {
                match &self.spans.failed {
                    Some(it) if it.failure == Failure::TooOld => "the node has no state of some of these blocks any more, and a token can have had other decimals then, so amounts are whole numbers: ask for newer blocks, or name an archive node with --rpc".into(),
                    Some(it) => format!("amounts are whole numbers, since a token can have had other decimals in some of these blocks: {it}"),
                    None => "amounts are whole numbers, since there was no time to see whether a token had other decimals in some of these blocks".into(),
                }
            };
            self.note(&why);
            self.take_unit(*token);
        }
    }
}

/// Whose tokens the amounts of an event with this rule are.
fn spots(rule: &Rule, contract: Address, pool: Option<B256>) -> impl Iterator<Item = Spot> {
    let pool = pool.filter(|_| rule.is_of_pool());
    rule.sources().map(move |source| (contract, pool, source))
}

type Heard = (BTreeMap<(Moment, Address), Said>, Option<RpcFailure>);

/// What tokens say of their decimals, the oldest blocks first: a node that has
/// lost the state of some has lost that of the oldest. The first failure ends
/// it, since one block that nobody knows is enough for a token to have no unit.
fn decimals_in(rpc: &Rpc, open: &BTreeMap<Moment, Vec<Address>>, until: Option<Instant>) -> Heard {
    let mut heard = Heard::default();
    let rpc = rpc.until(until);
    let open: Vec<_> = open.iter().collect();
    for some in open.chunks(TOGETHER) {
        if until.is_some_and(|until| Instant::now() >= until) {
            break;
        }
        let asked = some.iter().map(|(moment, tokens)| {
            let calls = tokens.iter().map(|it| ContractCall::new(*it, DECIMALS));
            (moment.call_block(), calls.collect())
        });
        let asked: Vec<_> = asked.collect();
        for ((moment, tokens), said) in some.iter().zip(rpc.call_in_blocks(&asked)) {
            for (token, said) in tokens.iter().zip(said) {
                let said = match said {
                    Ok(Called::Returned(bytes)) => units::decimals(&bytes),
                    Ok(Called::Reverted(_)) => None,
                    Err(failure) => {
                        heard.1.get_or_insert(failure);
                        continue;
                    }
                };
                heard.0.insert((**moment, *token), said);
            }
        }
        if heard.1.is_some() {
            break;
        }
    }
    heard
}
