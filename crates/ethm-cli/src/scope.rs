//! What an answer is about: some writes, and where they come from.

use std::collections::BTreeSet;

use alloy_primitives::{Address, B256};
use ethm_core::{Coverage, CrossCheck, Fact, FactStream, LayoutSet, ValueGrade};
use ethm_daemon::{BlockLine, Changes, Names, RangeDiff, Standing, Tail, TailBlock};
use ethm_eip8317::{Contradiction, Layout, LayoutId};
use ethm_state::Network;

use crate::{Failure, block, words};

/// A reader's own rule for an answer that is whole.
///
/// Each policy is one predicate over the scope. `dark` asks for no Dark
/// Write, `unnamed` for no write without a proven name, which is the dark
/// and the located ones, and `unverified` for no value the header does not
/// commit to. `unverified` says nothing about names, so a checked block
/// passes it with any number of dark writes.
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
    pub(crate) network: Network,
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
            network: block.network,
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
    pub(crate) fn changes(network: Network, changes: &'a Changes) -> Self {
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
            network,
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
    pub(crate) fn tail(network: Network, block: &'a TailBlock, tail: &'a Tail) -> Self {
        Self {
            network,
            block: block.block,
            span: Span::Block(&block.transactions),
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
    pub(crate) fn range(network: Network, range: &'a RangeDiff) -> Self {
        Self {
            network,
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

/// What an answer itself gives to fail on, if anything: a layout the writes
/// show wrong, then the reader's `--strict` policy.
pub(crate) fn refusal<'a>(
    scopes: impl IntoIterator<Item = &'a Scope<'a>>,
    policy: Option<Strict>,
) -> Option<Failure> {
    let (mut dark, mut located, mut unverified) = (0u64, 0u64, 0usize);
    let mut shown = Vec::new();
    for scope in scopes {
        shown.extend(
            scope
                .contradictions
                .iter()
                .map(|(_, found)| crate::text::contradiction(scope, found)),
        );
        let coverage = scope.coverage();
        dark += coverage.dark;
        located += coverage.located;
        unverified += scope
            .facts
            .iter()
            .filter(|fact| fact.value != ValueGrade::Chain)
            .count();
    }
    if let Some(first) = shown.first() {
        return Some(Failure::contradiction(format!(
            "{}: {first}",
            match shown.len() {
                1 => "a layout contradiction".into(),
                count => format!("{count} layout contradictions, the first"),
            },
        )));
    }
    strict(policy?, dark, located, unverified).map(Failure::strict)
}

/// What a policy turns down, if anything.
pub(crate) fn strict(policy: Strict, dark: u64, located: u64, unverified: usize) -> Option<String> {
    match policy {
        Strict::Dark if dark > 0 => Some(format!("{dark} dark writes in scope")),
        Strict::Unnamed if dark + located > 0 => Some(format!(
            "writes in scope with no proven name: {} ({dark} dark, {located} located)",
            dark + located
        )),
        Strict::Unverified if unverified > 0 => Some(format!(
            "{unverified} values in scope are not committed to: the header commits to no Change List"
        )),
        _ => None,
    }
}
