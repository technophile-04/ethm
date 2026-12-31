//! A block, from its header and its receipts alone.

use std::collections::{BTreeMap, BTreeSet};

use alloy_primitives::{Address, U256};
use ethm_providers::{Block, BlockRef, Head, Receipt, WholeBlock};

use crate::{
    answer::{Answer, BlockCard, BlockOutcome, Data, Sent},
    badge::NameWord,
    engine::{Command, QueryError},
};

/// How many contracts are named by how much they emitted. A card shows all of
/// them, so that the badge speaks of no name that is not there.
const BUSIEST: usize = 3;

impl Command<'_> {
    /// One round trip. Names come from Labels, for asking what each contract is
    /// would take more. One that the session has met is looked at again in
    /// this block, so that takes one more.
    pub(super) fn block(mut self) -> Result<Answer, QueryError> {
        let whole = self.rpc.whole_block(self.at)?;
        let block = &whole.block;
        self.head = Some(Head {
            number: block.number,
            hash: block.hash,
            parent_hash: block.parent_hash,
            timestamp: block.timestamp,
            has_change_list: block.block_access_list_hash.is_some(),
        });
        self.is_final = whole.is_final;
        self.at = BlockRef::Hash(block.hash);

        let card = self.block_card(&whole);
        let busiest = card.outcome.iter().flat_map(|it| &it.busiest);
        let names = busiest.map(|(party, _)| NameWord::of_party(party));
        let names = names.collect();
        Ok(self.finish(Data::Block(Box::new(card)), names))
    }

    /// What the header and the receipts of a block say.
    pub(crate) fn block_card(&mut self, whole: &WholeBlock) -> BlockCard {
        let block = &whole.block;
        let outcome = match &whole.receipts {
            Ok(receipts) => Some(self.outcome(block, receipts)),
            Err(failure) => {
                self.note(&format!("what came of it is missing: {failure}"));
                None
            }
        };
        BlockCard {
            parent: block.parent_hash,
            transactions: block.transactions.len(),
            gas_used: block.gas_used,
            gas_limit: block.gas_limit,
            base_fee: block.base_fee_per_gas,
            outcome,
        }
    }

    fn outcome(&mut self, block: &Block, receipts: &[Receipt]) -> BlockOutcome {
        let mut emitted: BTreeMap<Address, usize> = BTreeMap::new();
        for log in receipts.iter().flat_map(|it| &it.logs) {
            *emitted.entry(log.address).or_default() += 1;
        }
        let emitters = emitted.len();
        let mut busiest: Vec<(Address, usize)> = emitted.into_iter().collect();
        busiest.sort_by_key(|(address, count)| (std::cmp::Reverse(*count), *address));
        busiest.truncate(BUSIEST);
        let accounts: Vec<Address> = busiest.iter().map(|(address, _)| *address).collect();
        self.meet(&accounts);
        let busiest = busiest.into_iter();
        let sent = self.sent(block, receipts);
        if sent.is_none() {
            self.note("its receipts do not say which transactions succeeded");
        }
        BlockOutcome {
            sent,
            busiest: busiest
                .map(|(address, count)| (self.party(address), count))
                .collect(),
            emitters,
        }
    }

    /// What the transactions moved that say that they succeeded. What one that
    /// reverted would have moved stayed where it was. None when any does not
    /// say.
    fn sent(&self, block: &Block, receipts: &[Receipt]) -> Option<Sent> {
        let mut sent = Sent {
            reverted: 0,
            sum: U256::ZERO,
            senders: 0,
            token_transfers: 0,
            tokens: 0,
        };
        let mut tokens = BTreeSet::new();
        for (transaction, receipt) in block.transactions.iter().zip(receipts) {
            if !receipt.succeeded()? {
                sent.reverted += 1;
                continue;
            }
            if !transaction.value.is_zero() {
                sent.senders += 1;
                sent.sum = sent.sum.saturating_add(transaction.value);
            }
            for log in &receipt.logs {
                let of_standard = self.engine.units.of_event(&log.topics);
                if of_standard.is_some_and(|(event, _)| event.name == "Transfer") {
                    sent.token_transfers += 1;
                    tokens.insert(log.address);
                }
            }
        }
        sent.tokens = tokens.len();
        Some(sent)
    }
}
