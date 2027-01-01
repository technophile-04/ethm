//! `why` by what a node says: in which blocks a View moved, and what happened
//! beside each move.
//!
//! A node says what a View returns at the end of a block, and not which step
//! of the block changed it. So the events that the contracts it reads emitted
//! in that block are named beside the move, and never as its cause. The step
//! itself takes a Change List and proof, and is a rule of `ethm-views`.

use std::{panic::resume_unwind, thread};

use alloy_primitives::{Address, B256};
use ethm_providers::{
    BlockRange, BlockRef, EvmRules, Head, Log, LogFilter, OrderedLogs, Pinned, in_parallel,
};
use ethm_views::{BlockEnv, ToldState, ViewSpec, eval_told};
use serde::{Deserialize, Serialize};

use crate::{
    answer::{Answer, Blocks, Data, Kind, NamedView, Party, Shown},
    badge::NameWord,
    call::CallText,
    engine::{Command, Meant, QueryError},
    logs::{BlocksAsked, Heard},
    target::Target,
};

/// How many blocks are looked at when nobody says.
pub const USUAL_WHY: u64 = 10;
/// The most blocks of one question. A View runs once in each.
const MOST_WHY: u64 = 100;
/// The most contracts whose events are looked for.
const MOST_READ: usize = 24;
/// The most transactions that are named for one move.
const MOST_BESIDE: usize = 8;

/// What `why` is asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhyAsked {
    /// Why a transaction reverted: its hash, or a handle of it.
    Transaction(String),
    /// What moved a View.
    View {
        /// The View.
        call: CallText,
        /// The blocks to look in.
        blocks: BlocksAsked,
    },
}

/// In which blocks a View moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhyCard {
    /// Whom it asks.
    pub contract: Party,
    /// The View.
    pub view: NamedView,
    /// The blocks that were looked at.
    pub blocks: Blocks,
    /// What it returned before the first of them.
    pub before: Ending,
    /// What it returned after the last one.
    pub after: Ending,
    /// The blocks in which it moved, the oldest first.
    pub moves: Vec<ViewStep>,
    /// The blocks that no node answered for, the oldest first. Whether it
    /// moved in one of them is not among the `moves`.
    pub gaps: Vec<ViewGap>,
    /// The contracts that it reads, when a run here could say.
    pub reads: Vec<Party>,
    /// Whether the blocks have Change Lists, so that the step can be had.
    pub has_change_lists: bool,
}

/// How a View ended after a block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// It returned this.
    Returned(Vec<Shown>),
    /// It did not return: it reverted, or what came back is not of its types.
    Failed,
    /// The node did not say.
    Unsaid,
}

impl Ending {
    /// What it returned, when it did.
    pub fn returned(&self) -> Option<&[Shown]> {
        match self {
            Self::Returned(values) => Some(values),
            Self::Failed | Self::Unsaid => None,
        }
    }
}

/// Blocks in a row at whose end the node did not say what a View returned.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewGap {
    /// The first of them.
    pub from: u64,
    /// The last one.
    pub to: u64,
    /// Whether it ends in another way after them than before. None when that
    /// is not known of one of the two sides.
    pub moved: Option<bool>,
}

/// One block in which a View moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewStep {
    /// The block's number.
    pub number: u64,
    /// Its hash.
    pub hash: B256,
    /// Its time in seconds.
    pub time: u64,
    /// What it returned before the block. None when it did not return.
    pub before: Option<Vec<Shown>>,
    /// What it returned after.
    pub after: Option<Vec<Shown>>,
    /// What the contracts it reads emitted in the block, with how often.
    pub beside: Vec<(Kind, usize)>,
    /// The first transactions that emitted these.
    pub transactions: Vec<B256>,
    /// How many there are.
    pub transactions_in_all: usize,
    /// Whether only the events are here that name an account of the question.
    /// There were others then.
    pub is_narrowed: bool,
}

impl WhyCard {
    /// The words for its names.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let mut names = vec![
            NameWord::of_party(&self.contract),
            self.view.names.and_then(NameWord::of),
        ];
        names.extend(self.reads.iter().map(NameWord::of_party));
        let beside = self.moves.iter().flat_map(|it| &it.beside);
        names.extend(beside.map(|(kind, _)| kind.word()));
        names
    }
}

impl Command<'_> {
    pub(crate) fn why(self, asked: &WhyAsked) -> Result<Answer, QueryError> {
        let (call, blocks) = match asked {
            WhyAsked::Transaction(text) => {
                let hash = match Target::read(text).map_err(QueryError::Usage)? {
                    Target::Transaction(hash) => hash,
                    Target::Handle(handle) => match self.handles.resolve(&handle)? {
                        Meant::Transaction(hash) => hash,
                        _ => return Err(no_transaction(text)),
                    },
                    _ => return Err(no_transaction(text)),
                };
                return self.why_reverted(hash);
            }
            WhyAsked::View { call, blocks } => (call, blocks),
        };
        self.why_moved(call, blocks)
    }

    fn why_moved(mut self, call: &CallText, blocks: &BlocksAsked) -> Result<Answer, QueryError> {
        let (contract, meaning) = self.meant(call)?;
        self.wants(contract, Some(meaning.function()));
        self.is_target(contract);
        self.pin()?;
        self.settle(&[contract])?;
        let (view, names) = self.view(contract, &meaning)?;
        let view = NamedView {
            resolved: self.resolved_in(&view),
            call: view,
            names,
        };
        let head = self.pin()?;
        let mut range = self.range(blocks, USUAL_WHY, head)?;
        // A chain of one's own can be shorter than what is looked at.
        if blocks.from.is_none() && range.to > 0 {
            range.from = range.from.max(1);
        }
        if range.from == 0 {
            return Err(QueryError::Usage("nothing was before block 0".into()));
        }
        if range.blocks() > MOST_WHY {
            return Err(QueryError::Usage(format!(
                "at most {MOST_WHY} blocks are looked at here, and that is {}",
                range.blocks()
            )));
        }

        // Which blocks these are, and what the View reads, at the same time.
        let numbers: Vec<u64> = (range.from - 1..=range.to).collect();
        let (heads, reads) = thread::scope(|scope| {
            let reads = scope.spawn(|| self.reads_of(&view.call.spec, head));
            let rpc = &self.rpc;
            let heads = in_parallel(&numbers, |it| rpc.head(BlockRef::Number(*it)));
            (heads, reads.join())
        });
        let heads = heads.into_iter().collect::<Result<Vec<Head>, _>>()?;
        let is_next = |pair: &[Head]| pair[1].parent_hash == pair[0].hash;
        let is_head = heads
            .last()
            .is_none_or(|it| it.number != head.number || it.hash == head.hash);
        if !heads.windows(2).all(is_next) || !is_head {
            return Err(QueryError::replaced(&self.rpc));
        }
        let reads = match reads.unwrap_or_else(|panic| resume_unwind(panic)) {
            Ok(reads) => reads,
            Err(reason) => {
                self.note(&format!(
                    "only the events of the contract itself are beside a move: {reason}"
                ));
                Vec::new()
            }
        };

        let points: Vec<Pinned> = heads.iter().map(Head::pinned).collect();
        let mut watched = self.values_in(vec![view.clone()], &points)?;
        let watched = watched.pop().expect("one View was asked");
        let ending = |number: u64| match watched.values.get(&number) {
            _ if watched.unsaid.contains(&number) => Ending::Unsaid,
            Some(values) => Ending::Returned(values.clone()),
            None => Ending::Failed,
        };
        let at = |number: u64| watched.values.get(&number).cloned();
        // Only two blocks in a row that are both known show a move.
        let is_known = |it: &Head| !watched.unsaid.contains(&it.number);
        let moved = heads.windows(2).filter(|pair| {
            let is_same = at(pair[0].number) == at(pair[1].number);
            pair.iter().all(is_known) && !is_same
        });
        let moved: Vec<(Head, Head)> = moved.map(|pair| (pair[0], pair[1])).collect();
        let gaps = gaps(&numbers, ending);

        let mut around: Vec<Address> = vec![contract];
        around.extend(reads.iter().copied().filter(|it| *it != contract));
        around.truncate(MOST_READ);
        let logs = self.beside(&around, &moved)?;
        let words = accounts_in(&view);
        let mut moves = Vec::new();
        self.learn_some(&around);
        for (before, after) in &moved {
            let own: Vec<&Log> = logs
                .iter()
                .filter(|it| it.block_hash == after.hash)
                .collect();
            let names_one = |it: &&&Log| names_any(it, &words);
            let about: Vec<&Log> = own.iter().filter(names_one).copied().collect();
            let is_narrowed = !about.is_empty() && about.len() < own.len();
            let shown = if about.is_empty() { own } else { about };
            let heard: Vec<Heard> = shown.iter().map(|it| self.hear((*it).clone())).collect();
            let mut transactions: Vec<B256> = Vec::new();
            for log in &shown {
                if !transactions.contains(&log.transaction_hash) {
                    transactions.push(log.transaction_hash);
                }
            }
            let transactions_in_all = transactions.len();
            transactions.truncate(MOST_BESIDE);
            moves.push(ViewStep {
                number: after.number,
                hash: after.hash,
                time: after.timestamp,
                before: at(before.number),
                after: at(after.number),
                beside: self.kinds(heard.iter()),
                transactions,
                transactions_in_all,
                is_narrowed,
            });
        }
        let (first, last) = (heads[0], heads[heads.len() - 1]);
        let card = WhyCard {
            contract: self.party(contract),
            view,
            blocks: Blocks {
                from: range.from,
                to: range.to,
                seconds: last.timestamp.checked_sub(heads[1].timestamp),
                asked: None,
            },
            before: ending(first.number),
            after: ending(last.number),
            moves,
            gaps,
            reads: around[1..].iter().map(|it| self.party(*it)).collect(),
            has_change_lists: last.has_change_list,
        };
        let names = card.names();
        Ok(self.finish(Data::Why(Box::new(card)), names))
    }

    /// The accounts that a View reads, by a run here on what the node says.
    fn reads_of(&self, spec: &ViewSpec, head: Head) -> Result<Vec<Address>, String> {
        let chain = &self.engine.chain;
        if chain.rules != EvmRules::Ethereum {
            return Err(format!("{} has rules of its own", chain.name));
        }
        let rpc = self.rpc.until(self.until);
        let env = BlockEnv::told(chain, &head).ok_or("its block cannot be run here")?;
        let state = ToldState::new(rpc, head.pinned());
        let ran = eval_told(&state, &env, spec).map_err(|it| it.to_string())?;
        Ok(ran.reads.accounts().into_iter().collect())
    }

    /// What some contracts emitted in the blocks of the moves. A node that
    /// does not say leaves the moves without it.
    fn beside(
        &mut self,
        contracts: &[Address],
        moved: &[(Head, Head)],
    ) -> Result<Vec<Log>, QueryError> {
        let filter = LogFilter {
            addresses: contracts.to_vec(),
            topics: Vec::new(),
        };
        let rpc = &self.rpc;
        let found = in_parallel(moved, |(_, block)| {
            let number = block.number;
            rpc.logs(
                &filter,
                BlockRange {
                    from: number,
                    to: number,
                },
            )
        });
        let mut all = OrderedLogs::default();
        let mut failed = None;
        for ((_, block), logs) in moved.iter().zip(found) {
            match logs {
                Ok(logs) => {
                    if logs.iter().any(|it| it.block_hash != block.hash) {
                        return Err(QueryError::replaced(&self.rpc));
                    }
                    let added = all.add(logs);
                    added.map_err(|_| QueryError::replaced(&self.rpc))?;
                }
                Err(failure) => failed = Some(failure),
            }
        }
        if let Some(failure) = failed {
            self.note(&format!(
                "not all that was emitted beside is here: {failure}"
            ));
        }
        Ok(all.into_places().into_values().collect())
    }
}

/// The stretches of these blocks that nothing is known of.
fn gaps(numbers: &[u64], ending: impl Fn(u64) -> Ending) -> Vec<ViewGap> {
    let endings: Vec<Ending> = numbers.iter().map(|it| ending(*it)).collect();
    let mut gaps = Vec::new();
    let mut at = 0;
    for run in endings.chunk_by(|one, next| (*one == Ending::Unsaid) == (*next == Ending::Unsaid)) {
        let after = at + run.len();
        if run[0] == Ending::Unsaid {
            let before = at.checked_sub(1).map(|it| &endings[it]);
            let sides = before.zip(endings.get(after));
            gaps.push(ViewGap {
                from: numbers[at],
                to: numbers[after - 1],
                moved: sides.map(|(before, after)| before != after),
            });
        }
        at = after;
    }
    gaps
}

fn no_transaction(text: &str) -> QueryError {
    QueryError::Usage(format!("{text} is no transaction"))
}

/// The accounts among the arguments of a View, each as the word that an event
/// has it as.
fn accounts_in(view: &NamedView) -> Vec<B256> {
    let words = view
        .call
        .spec
        .call
        .get(4..)
        .unwrap_or_default()
        .chunks_exact(32);
    // A small number is no address.
    let is_account =
        |it: &&[u8]| it[..12].iter().all(|it| *it == 0) && it[12..20].iter().any(|it| *it != 0);
    words.filter(is_account).map(B256::from_slice).collect()
}

/// Whether a log has one of these words.
fn names_any(log: &Log, words: &[B256]) -> bool {
    let in_data = |word: &B256| log.data.chunks_exact(32).any(|it| it == word.as_slice());
    words
        .iter()
        .any(|it| log.topics.contains(it) || in_data(it))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a node does not say is not what it says of a View that fails.
    #[test]
    fn what_a_node_does_not_say_is_a_gap_and_no_move() {
        let returned = || Ending::Returned(Vec::new());
        let gaps = |endings: &[Ending]| {
            let numbers: Vec<u64> = (10..10 + endings.len() as u64).collect();
            let all = gaps(&numbers, |it| endings[(it - 10) as usize].clone());
            all.into_iter()
                .map(|it| (it.from, it.to, it.moved))
                .collect::<Vec<_>>()
        };
        assert_eq!(gaps(&[returned(), Ending::Failed, returned()]), []);
        let unsaid = || Ending::Unsaid;
        assert_eq!(
            gaps(&[returned(), unsaid(), unsaid(), returned()]),
            [(11, 12, Some(false))]
        );
        assert_eq!(
            gaps(&[returned(), unsaid(), Ending::Failed]),
            [(11, 11, Some(true))]
        );
        assert_eq!(
            gaps(&[unsaid(), returned(), unsaid()]),
            [(10, 10, None), (12, 12, None)]
        );
    }
}
