//! A transaction that reverted, run again to learn why.
//!
//! A receipt says that it reverted and nothing more. So it runs once more on
//! the state before its block, as the only one of that block. It can succeed
//! there, and then that is said and nothing about why: what came before it in
//! its block was not replayed.

use alloy_primitives::{Address, B256, Bytes};
use ethm_providers::{
    BlockRef, Called, ChainProfile, Failure, GasPrice, NextBlock, Pinned, Rpc, RpcFailure,
    StateOverrides, Transaction, Unsent,
};
use ethm_views::{Basis, BlockEnv, Frame, NotSent, Outcome, RunError, ToldState, simulate};
use serde::{Deserialize, Serialize};

use crate::{
    answer::{Answer, Data},
    badge::NameWord,
    engine::{Command, QueryError},
    sim::{Ended, FrameCard},
};

/// The types of transactions with something that is not in what is replayed:
/// the hashes of blobs (EIP-4844), and who lets it set the code of accounts
/// (EIP-7702).
const HAS_BLOBS: u64 = 3;
const SETS_CODE: u64 = 4;

/// What a transaction did when it ran again on the state before its block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayCard {
    /// Whether it ran here. The node ran it otherwise, and says no calls.
    pub is_here: bool,
    /// How it ended this time.
    pub ended: Ended,
    /// The calls down to the one that failed.
    pub path: Vec<FrameCard>,
}

impl ReplayCard {
    /// The words for its names.
    pub(crate) fn names(&self) -> Vec<Option<NameWord>> {
        let mut names = vec![self.ended.name()];
        names.extend(self.path.iter().flat_map(FrameCard::names));
        names
    }
}

/// A replay before anything in it has a name.
pub(crate) struct Again {
    is_here: bool,
    outcome: Outcome,
    pub(crate) path: Vec<Frame>,
}

/// Runs a transaction again on the state before its block, or says why not.
pub(crate) fn again(
    chain: &ChainProfile,
    rpc: Rpc,
    sent: &Transaction,
    block: Pinned,
) -> Result<Again, String> {
    match sent.kind.map(|it| it.to::<u64>()) {
        Some(HAS_BLOBS) => return Err("it has blobs, and those are not replayed".into()),
        Some(SETS_CODE) => {
            return Err("it sets the code of accounts, and that is not replayed".into());
        }
        _ => {}
    }
    let missing = |failure: RpcFailure| match failure.failure {
        Failure::TooOld => format!(
            "the node has no state of block {} any more: name an archive node with --rpc",
            block.number.saturating_sub(1)
        ),
        _ => failure.to_string(),
    };
    let facts = rpc.head(BlockRef::At(block)).map_err(missing)?;
    let parent = Pinned {
        number: block.number.saturating_sub(1),
        hash: facts.parent_hash,
    };
    let unsent = Unsent {
        from: sent.from,
        to: sent.to,
        value: sent.value,
        data: sent.input.clone(),
        gas: Some(sent.gas),
        // The block says what it came to, whichever way it was named.
        gas_price: sent.gas_price.map(|it| GasPrice::Flat(it.saturating_to())),
        access_list: sent.access_list.clone().unwrap_or_default(),
    };
    let unsent = std::slice::from_ref(&unsent);
    let taken = StateOverrides::default();
    let Some(env) = BlockEnv::told(chain, &facts) else {
        let next = NextBlock {
            number: facts.number,
            timestamp: facts.timestamp,
            gas_limit: facts.gas_limit,
            beneficiary: facts.beneficiary,
        };
        let ran = rpc.simulate(unsent, &taken, Some(next), parent);
        let ran = ran.map_err(missing)?.pop();
        let ran = ran.ok_or("the node said nothing of it")?;
        return Ok(Again {
            is_here: false,
            outcome: match ran.outcome {
                Called::Returned(bytes) => Outcome::Returned(bytes),
                Called::Reverted(bytes) => Outcome::Reverted(bytes),
            },
            path: Vec::new(),
        });
    };
    let state = ToldState::new(rpc, parent);
    let mut ran = simulate(Basis::Told(&state), &env, &taken, unsent).map_err(|it| match it {
        RunError::Node(failure) => missing(failure),
        RunError::View(error) => error.to_string(),
    })?;
    match (ran.runs.pop(), ran.stopped) {
        (Some(ran), _) => Ok(Again {
            is_here: true,
            outcome: ran.outcome,
            path: ran.path,
        }),
        (None, Some(NotSent::NotEnough { .. })) => {
            Err("its sender did not have what it sends before that block".into())
        }
        (None, Some(NotSent::Invalid(problem))) => Err(problem),
        (None, None) => Err("nothing ran".into()),
    }
}

/// Whose errors a revert is looked up by first: the contract furthest down
/// that failed with the same bytes. What it says is passed on by the others.
pub(crate) fn source_of(path: &[Frame], data: &Bytes) -> Option<Address> {
    let same = |it: &&Frame| matches!(&it.outcome, Outcome::Reverted(own) if own == data);
    path.iter().rev().find(same)?.code
}

impl Command<'_> {
    /// A replay with its names.
    pub(crate) fn replayed(&mut self, again: &Again, to: Option<Address>) -> ReplayCard {
        let around: Vec<Address> = again
            .path
            .iter()
            .filter_map(|it| it.code.or(it.to))
            .collect();
        self.learn_some(&around);
        ReplayCard {
            is_here: again.is_here,
            ended: self.failed(&again.outcome, &again.path, to),
            path: self.frames(&again.path),
        }
    }

    /// Why a transaction reverted: the calls down to the one that failed.
    pub(crate) fn why_reverted(self, hash: B256) -> Result<Answer, QueryError> {
        let mut answer = self.transaction(hash)?;
        let Data::Transaction(card) = answer.data else {
            unreachable!("a transaction is answered with one");
        };
        match card.succeeded {
            Some(false) => {}
            Some(true) => {
                return Err(QueryError::Usage(format!(
                    "{hash} did not revert: `ethm show {hash}` says what it did"
                )));
            }
            None => {
                let why = match (answer.at, card.lacks_receipt) {
                    (None, _) => "it is in no block yet",
                    (_, true) => {
                        "nobody who was asked keeps its receipt: name an archive node with --rpc"
                    }
                    (_, false) => "its receipt does not say",
                };
                return Err(QueryError::Usage(format!(
                    "nobody says that {hash} reverted: {why}"
                )));
            }
        }
        answer.data = Data::Path(card);
        Ok(answer)
    }
}
