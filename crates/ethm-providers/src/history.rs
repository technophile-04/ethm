//! What an account did: the seam to those who keep an index of it.

use alloy_primitives::{Address, B256};

use crate::{
    ProviderError,
    answers::{BlockRange, Receipt},
};

/// Transactions that had to do with an account, over a stretch of blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    /// The blocks that were looked at, which can be fewer than were asked for.
    pub range: BlockRange,
    /// The newest first, with everything each of them emitted.
    pub transactions: Vec<Receipt>,
    /// Whether there were more than were asked for.
    pub more: bool,
}

/// An account's past, which a node cannot give cheaply. Nobody has to have
/// one.
pub trait HistoryProvider: Send + Sync {
    /// Who that is.
    fn name(&self) -> &str;

    /// What an account did in these blocks, `most` transactions of it.
    fn activity(
        &self,
        chain_id: u64,
        account: Address,
        range: BlockRange,
        most: usize,
    ) -> Result<Activity, ProviderError>;

    /// Tokens the account may hold. How much of each is always asked of the
    /// node.
    fn holdings(&self, chain_id: u64, account: Address) -> Result<Vec<Address>, ProviderError>;
}

/// The history in the receipts of some recorded blocks.
pub struct RecordedHistory {
    chain_id: u64,
    range: BlockRange,
    /// In the order of the chain.
    receipts: Vec<Receipt>,
}

impl RecordedHistory {
    /// The history in `receipts`, which are all those of the blocks in
    /// `range`, in any order.
    pub fn new(chain_id: u64, range: BlockRange, mut receipts: Vec<Receipt>) -> Self {
        receipts.sort_by_key(|it| (it.block_number, it.transaction_index));
        Self {
            chain_id,
            range,
            receipts,
        }
    }

    fn of(&self, chain_id: u64, account: Address) -> impl Iterator<Item = &Receipt> {
        let word = account.into_word();
        let receipts = self.receipts.iter().rev();
        receipts.filter(move |it| chain_id == self.chain_id && names(it, account, word))
    }
}

impl HistoryProvider for RecordedHistory {
    fn name(&self) -> &str {
        "a recording"
    }

    fn activity(
        &self,
        chain_id: u64,
        account: Address,
        range: BlockRange,
        most: usize,
    ) -> Result<Activity, ProviderError> {
        let range = BlockRange {
            from: range.from.max(self.range.from),
            to: range.to.min(self.range.to),
        };
        let inside = |it: &&Receipt| {
            let number = it.block_number.to();
            (range.from..=range.to).contains(&number)
        };
        let mut found = self.of(chain_id, account).filter(inside).cloned();
        Ok(Activity {
            range,
            transactions: found.by_ref().take(most).collect(),
            more: found.next().is_some(),
        })
    }

    fn holdings(&self, chain_id: u64, account: Address) -> Result<Vec<Address>, ProviderError> {
        let word = account.into_word();
        let logs = self.of(chain_id, account).flat_map(|it| &it.logs);
        // A `Transfer` has who receives in its third topic.
        let received = logs.filter(|log| log.topics.get(2) == Some(&word));
        let mut tokens: Vec<Address> = received.map(|log| log.address).collect();
        tokens.sort();
        tokens.dedup();
        Ok(tokens)
    }
}

/// Whether a transaction is of an account, called it, or emitted its address.
fn names(receipt: &Receipt, account: Address, word: B256) -> bool {
    receipt.from == account
        || receipt.to == Some(account)
        || receipt.logs.iter().any(|log| log.topics.contains(&word))
}
