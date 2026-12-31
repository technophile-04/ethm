//! A block, from its header and its receipts alone.

use std::collections::BTreeMap;

use alloy_primitives::{Address, U256};
use ethm_providers::{BlockRef, Head};

use crate::{
    answer::{Answer, BlockCard, Data},
    badge::NameWord,
    engine::{Command, QueryError},
};

/// How many contracts are named by how much they emitted. A card shows all of
/// them, so that the badge speaks of no name that is not there.
const BUSIEST: usize = 3;

impl Command<'_> {
    /// One round trip. Names come from Labels and from what the session has
    /// met, for asking what each contract is would take more.
    pub(super) fn block(mut self) -> Result<Answer, QueryError> {
        let whole = self.rpc.whole_block(self.at)?;
        let block = whole.block;
        self.head = Some(Head {
            number: block.number,
            hash: block.hash,
            parent_hash: block.parent_hash,
            timestamp: block.timestamp,
        });
        self.is_final = whole.is_final;
        self.at = BlockRef::Hash(block.hash);

        let receipts = match whole.receipts {
            Ok(receipts) => Some(receipts),
            Err(failure) => {
                self.note(&format!("what it emitted is missing: {failure}"));
                None
            }
        };
        let mut emitted: BTreeMap<Address, usize> = BTreeMap::new();
        let mut moved: BTreeMap<Address, usize> = BTreeMap::new();
        for log in receipts.iter().flatten().flat_map(|it| &it.logs) {
            *emitted.entry(log.address).or_default() += 1;
            let of_standard = self.engine.units.of_event(&log.topics);
            if of_standard.is_some_and(|(event, _)| event.name == "Transfer") {
                *moved.entry(log.address).or_default() += 1;
            }
        }
        let emitters = emitted.len();
        let mut busiest: Vec<(Address, usize)> = emitted.into_iter().collect();
        busiest.sort_by_key(|(address, count)| (std::cmp::Reverse(*count), *address));
        busiest.truncate(BUSIEST);
        let busiest: Vec<_> = busiest
            .into_iter()
            .map(|(address, count)| (self.party(address), count))
            .collect();

        // What a transaction that reverted would have sent stayed where it was.
        let has_reverted = |at: usize| {
            let receipt = receipts.as_ref().and_then(|all| all.get(at));
            receipt.is_some_and(|it| it.status.is_some_and(|status| status.is_zero()))
        };
        let sent = block.transactions.iter().enumerate();
        let sent = sent.filter(|(at, it)| !it.value.is_zero() && !has_reverted(*at));
        let sent: Vec<U256> = sent.map(|(_, it)| it.value).collect();
        let transactions = block.transactions.len();
        let names = busiest.iter().map(|(party, _)| NameWord::of_party(party));
        let names = names.collect();
        let card = BlockCard {
            parent: block.parent_hash,
            transactions,
            reverted: receipts
                .as_ref()
                .map(|_| (0..transactions).filter(|at| has_reverted(*at)).count()),
            gas_used: block.gas_used,
            gas_limit: block.gas_limit,
            base_fee: block.base_fee_per_gas,
            sent: sent
                .iter()
                .fold(U256::ZERO, |sum, it| sum.saturating_add(*it)),
            senders: sent.len(),
            token_transfers: receipts.as_ref().map(|_| moved.values().sum()),
            tokens: moved.len(),
            busiest,
            emitters,
        };
        Ok(self.finish(Data::Block(Box::new(card)), names))
    }
}
