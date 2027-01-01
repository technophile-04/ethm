//! What an answer is about: some writes, and where they come from.

use std::collections::BTreeSet;

use alloy_primitives::{Address, B256};
use ethm_core::{Class, Coverage, CrossCheck, Fact, FactStream, LayoutSet, ValueGrade};
use ethm_eip8317::{Contradiction, Layout, LayoutId};
use ethm_query::proven::{
    BlockLine, Card, Changes, Inspected, Names, RangeDiff, SourceAnswer, Standing, Tail, TailBlock,
    Viewed, Written,
};
use ethm_state::Chain;

use crate::{Failure, block, text, words};

/// A reader's own rule for an answer that is whole.
///
/// Each policy is one predicate over the scope. `dark` asks for no Dark
/// Write, `unnamed` for no write without a proven name, which is the dark
/// and the located ones, and `unverified` for no value the header does not
/// commit to. `unverified` says nothing about names, so a checked block
/// passes it with any number of dark writes, and a block nothing vouches for
/// fails it with no write at all: that there is none is not proven either.
/// An ENS name in the question fails it too, since a node alone said whose
/// address that is.
#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Strict {
    Dark,
    Unnamed,
    Unverified,
}

/// Where the Facts of a scope sit.
#[derive(Clone, Copy)]
pub(crate) enum Span<'a> {
    /// In one block, with the hash of each of its transactions.
    Block(&'a [B256]),
    /// In a range: the transaction of each Fact, in their order.
    Range(&'a [Option<B256>]),
}

/// What a command looked at: a block, a transaction of it, one contract's
/// part of it, or what a contract changed over several blocks.
pub(crate) struct Scope<'a> {
    pub(crate) chain: Chain,
    pub(crate) block: BlockLine,
    pub(crate) span: Span<'a>,
    /// The transaction asked for, as its index in the block.
    pub(crate) tx: Option<u32>,
    pub(crate) facts: Vec<&'a Fact>,
    pub(crate) checks: Vec<&'a CrossCheck>,
    /// What the block showed wrong about the layouts used in the scope.
    pub(crate) contradictions: Vec<(LayoutId, &'a Contradiction)>,
    /// What contracts are called.
    pub(crate) names: Option<&'a Names>,
    /// Whether the answer comes from a session, which can give handles.
    pub(crate) handles: bool,
    /// The one contract the answer is about, when it is about one.
    pub(crate) alone: Option<Address>,
    /// Where an account's code changed and an upgrade line says so.
    pub(crate) upgraded: Vec<(Address, u32)>,
}

impl<'a> Scope<'a> {
    /// A recorded block, or one transaction of it.
    pub(crate) fn recorded(
        block: &'a block::Block,
        layouts: &LayoutSet,
        stream: &'a FactStream,
        tx: Option<u32>,
    ) -> Self {
        let holds = |idx: u32| tx.is_none_or(|tx| tx + 1 == idx);
        let facts: Vec<&Fact> = stream
            .facts
            .iter()
            .filter(|fact| holds(fact.at.idx))
            .collect();
        // One write that shows an entry wrong takes its names out of the
        // whole block, and the stream keeps the first such write. So a
        // transaction that wrote under the same layout is told about it,
        // whichever transaction it was.
        let used: BTreeSet<LayoutId> = facts
            .iter()
            .filter(|fact| fact.storage().is_some())
            .filter_map(|fact| layouts.at(fact.account, fact.at.idx))
            .flat_map(Layout::parts)
            .copied()
            .collect();
        Self {
            chain: block.chain,
            block: BlockLine {
                number: block.input.number(),
                hash: block.input.hash(),
                // Nobody asked a chain about it.
                finalized: true,
                standing: if block.committed() {
                    Standing::Checked
                } else {
                    Standing::NoCommitment
                },
            },
            span: Span::Block(&block.transactions),
            tx,
            facts,
            checks: stream
                .header
                .checks
                .iter()
                .filter(|check| holds(check.idx))
                .collect(),
            contradictions: stream
                .contradictions
                .iter()
                .filter(|(layout, _)| used.contains(layout))
                .map(|(layout, contradiction)| (*layout, contradiction))
                .collect(),
            names: None,
            handles: false,
            alone: None,
            upgraded: Vec::new(),
        }
    }

    /// The daemon's answer to `show` for a block, a transaction or a write.
    pub(crate) fn changes(chain: Chain, changes: &'a Changes) -> Self {
        let holds = |idx: u32| changes.tx.is_none_or(|tx| tx + 1 == idx);
        let (facts, checks) = match &changes.write {
            Some(write) => (vec![write], Vec::new()),
            None => (
                changes
                    .stream
                    .facts
                    .iter()
                    .filter(|fact| holds(fact.at.idx))
                    .collect(),
                changes
                    .stream
                    .header
                    .checks
                    .iter()
                    .filter(|check| holds(check.idx))
                    .collect(),
            ),
        };
        Self {
            chain,
            block: changes.block,
            span: Span::Block(&changes.transactions),
            tx: changes.tx,
            facts,
            checks,
            contradictions: borrowed(&changes.contradictions),
            names: Some(&changes.names),
            handles: true,
            alone: None,
            upgraded: Vec::new(),
        }
    }

    /// One block of the daemon's answer to `tail`.
    pub(crate) fn tail(chain: Chain, block: &'a TailBlock, tail: &'a Tail) -> Self {
        Self {
            chain,
            block: block.block,
            span: Span::Block(block.transactions.as_deref().unwrap_or_default()),
            tx: None,
            facts: block.facts.iter().collect(),
            checks: Vec::new(),
            contradictions: borrowed(&block.contradictions),
            names: Some(&tail.names),
            handles: true,
            alone: match tail.contracts[..] {
                [contract] => Some(contract),
                _ => None,
            },
            upgraded: block
                .upgrades
                .iter()
                .map(|found| (found.after.account, found.idx))
                .collect(),
        }
    }

    /// The daemon's answer to `diff` for a contract.
    pub(crate) fn range(chain: Chain, range: &'a RangeDiff) -> Self {
        Self {
            chain,
            block: range.to,
            span: Span::Range(&range.by),
            tx: None,
            facts: range.facts.iter().collect(),
            checks: Vec::new(),
            contradictions: borrowed(&range.contradictions),
            names: Some(&range.names),
            handles: true,
            alone: Some(range.account),
            upgraded: Vec::new(),
        }
    }

    pub(crate) fn coverage(&self) -> Coverage {
        Coverage::of(self.facts.iter().copied())
    }

    /// What an account is called, as text that is safe to print.
    pub(crate) fn name_of(&self, account: Address) -> Option<String> {
        Some(words::label(self.names?.get(&account)?))
    }
}

fn borrowed(all: &[(B256, Contradiction)]) -> Vec<(LayoutId, &Contradiction)> {
    all.iter()
        .map(|(layout, found)| (LayoutId(*layout), found))
        .collect()
}

/// What a refusal looks at, over everything an answer shows.
#[derive(Default)]
struct Tally {
    dark: u64,
    located: u64,
    /// Values no header commits to.
    unverified: u64,
    /// The first block that is not checked, and what it lacks.
    unchecked: Option<(u64, Standing)>,
    /// What the answer shows wrong about layouts.
    wrong: Vec<String>,
    /// The first ENS name that the question took an address from.
    resolved: Option<String>,
}

impl Tally {
    /// Of an answer whose question had this ENS name, if it had one.
    fn by_name(name: Option<&str>) -> Self {
        Self {
            resolved: name.map(words::label_of_name),
            ..Self::default()
        }
    }

    fn block(&mut self, block: BlockLine) {
        if block.standing != Standing::Checked && self.unchecked.is_none() {
            self.unchecked = Some((block.number, block.standing));
        }
    }

    /// A block that only proven state is read from. That needs the header
    /// and no Change List.
    fn state(&mut self, block: BlockLine, values: usize) {
        if block.standing == Standing::UntrustedHeader {
            self.block(block);
            self.unverified += values as u64;
        }
    }

    fn facts<'a>(&mut self, facts: impl Iterator<Item = &'a Fact> + Clone) {
        let coverage = Coverage::of(facts.clone());
        self.dark += coverage.dark;
        self.located += coverage.located;
        self.unverified += facts.filter(|fact| fact.value != ValueGrade::Chain).count() as u64;
    }

    fn contradictions<'a>(&mut self, span: Span, all: impl IntoIterator<Item = &'a Contradiction>) {
        let lines = all
            .into_iter()
            .map(|found| text::contradiction(span, found, words::Room::Ends));
        self.wrong.extend(lines);
    }

    /// A layout the contract shows wrong, then the reader's own policy.
    fn refusal(self, policy: Option<Strict>) -> Option<Failure> {
        if let Some(first) = self.wrong.first() {
            return Some(Failure::contradiction(format!(
                "{}: {first}",
                match self.wrong.len() {
                    1 => "a layout contradiction".into(),
                    count => format!("{count} layout contradictions, the first"),
                },
            )));
        }
        let (dark, located) = (self.dark, self.located);
        let refused = match policy? {
            Strict::Dark => (dark > 0).then(|| format!("{} in scope", dark_writes(dark))),
            Strict::Unnamed => (dark + located > 0).then(|| {
                format!(
                    "writes in scope with no proven name: {} ({dark} dark, {located} located)",
                    dark + located
                )
            }),
            Strict::Unverified => self.unchecked.map_or_else(
                || {
                    let name = self.resolved?;
                    Some(format!(
                        "the address of {name} is what a node said, and nothing verified it"
                    ))
                },
                |(block, standing)| {
                    let what = match self.unverified {
                        0 => format!("block {block} is not verified"),
                        1 => "1 value in scope is not verified".into(),
                        values => format!("{values} values in scope are not verified"),
                    };
                    let why = match standing {
                        Standing::UntrustedHeader => "nothing vouches for the header",
                        _ => "the header commits to no Change List",
                    };
                    Some(format!("{what}: {why}"))
                },
            ),
        };
        refused.map(Failure::strict)
    }
}

fn dark_writes(count: u64) -> String {
    format!("{count} dark write{}", if count == 1 { "" } else { "s" })
}

/// What an answer about writes itself gives to fail on, if anything. `name` is
/// the ENS name that it was asked by. It counts where there is no write too.
pub(crate) fn refusal<'a>(
    scopes: impl IntoIterator<Item = &'a Scope<'a>>,
    name: Option<&str>,
    policy: Option<Strict>,
) -> Option<Failure> {
    let mut tally = Tally::by_name(name);
    for scope in scopes {
        tally.block(scope.block);
        tally.facts(scope.facts.iter().copied());
        let wrong = scope.contradictions.iter().map(|(_, found)| *found);
        tally.contradictions(scope.span, wrong);
    }
    tally.refusal(policy)
}

/// The same for an account's card: its values, and its recent writes.
pub(crate) fn card_refusal(card: &Card, policy: Option<Strict>) -> Option<Failure> {
    let mut tally = Tally::by_name(card.name.as_deref());
    tally.state(card.block, card.values.len());
    if let Some(recent) = card.recent {
        tally.dark = recent.dark;
        tally.located = recent.located;
    }
    let wrong = card.contradictions.iter().map(|(_, found)| found);
    tally.contradictions(Span::Range(&[]), wrong);
    tally.refusal(policy)
}

/// The same for what is behind a handle.
pub(crate) fn inspect_refusal(found: &Inspected, policy: Option<Strict>) -> Option<Failure> {
    let mut tally = Tally::default();
    let wrong = match found {
        Inspected::Write {
            block,
            fact,
            contradictions,
            ..
        } => {
            tally.block(*block);
            tally.facts(std::iter::once(&**fact));
            contradictions
        }
        Inspected::Transaction {
            block,
            coverage,
            contradictions,
            ..
        } => {
            tally.block(*block);
            tally.dark = coverage.dark;
            tally.located = coverage.located;
            if tally.unchecked.is_some() {
                tally.unverified = coverage.writes;
            }
            contradictions
        }
    };
    tally.contradictions(Span::Range(&[]), wrong.iter().map(|(_, found)| found));
    tally.refusal(policy)
}

/// The same for a View: its value, and the writes that moved it.
pub(crate) fn viewed_refusal(viewed: &Viewed, policy: Option<Strict>) -> Option<Failure> {
    let name = viewed.resolved.first();
    let mut tally = Tally::by_name(name.map(|it| it.name.as_str()));
    if viewed.checked {
        tally.state(viewed.block, 1);
    } else {
        tally.block(BlockLine {
            standing: Standing::UntrustedHeader,
            ..viewed.block
        });
        tally.unverified += 1;
    }
    for moved in &viewed.moves {
        // A change without steps is between two proven values.
        if moved.delta.steps.is_some() && !moved.committed {
            tally.block(BlockLine {
                number: moved.block.number,
                hash: moved.block.hash,
                finalized: false,
                standing: Standing::NoCommitment,
            });
        }
        tally.facts(moved.facts.iter());
    }
    let wrong = viewed.contradictions.iter().map(|(_, found)| found);
    tally.contradictions(Span::Range(&[]), wrong);
    tally.refusal(policy)
}

/// The same for one write and the transaction behind it.
pub(crate) fn written_refusal(written: &Written, policy: Option<Strict>) -> Option<Failure> {
    let mut tally = Tally::default();
    tally.block(written.block);
    tally.facts(std::iter::once(&*written.fact));
    let wrong = written.contradictions.iter().map(|(_, found)| found);
    tally.contradictions(Span::Range(&[]), wrong);
    tally.refusal(policy)
}

/// The same for source, whose code is proven from the header.
pub(crate) fn source_refusal(found: &SourceAnswer, policy: Option<Strict>) -> Option<Failure> {
    let mut tally = Tally::by_name(found.name.as_deref());
    tally.state(found.block, 0);
    tally.refusal(policy)
}

/// The same answer with only the writes of one class. Its counts stay those
/// of all of them.
pub(crate) fn only(mut tail: Tail, class: Class) -> Tail {
    for block in &mut tail.blocks {
        block.facts.retain(|fact| fact.class() == Some(class));
    }
    tail
}
