//! An account's past, from the receipts of a recorded block.

mod common;

use alloy_primitives::Address;
use common::rpc;
use ethm_providers::{BlockRange, HistoryProvider, RecordedHistory};

#[test]
fn an_account_has_the_transactions_it_had_to_do_with() {
    let (rpc, _, at) = rpc("hoodi-block");
    let receipts = rpc.block_receipts(at).unwrap();
    let whole = BlockRange {
        from: at.number,
        to: at.number,
    };
    let history = RecordedHistory::new(560_048, whole, receipts.clone());
    let asked = BlockRange {
        from: at.number - 50,
        to: at.number,
    };
    let sender = receipts[0].from;
    let sent = receipts.iter().filter(|it| it.from == sender).count();
    let activity = history.activity(560_048, sender, asked, 100).unwrap();
    // It says how far it looked, which is not as far as it was asked.
    assert_eq!(activity.range, whole);
    assert!(activity.transactions.len() >= sent);
    assert!(!activity.more);
    let newest = history.activity(560_048, sender, asked, 0).unwrap();
    assert!(newest.transactions.is_empty() && newest.more);
    let nobody = Address::repeat_byte(0x11);
    let activity = history.activity(560_048, nobody, asked, 100).unwrap();
    assert!(activity.transactions.is_empty());
    assert_eq!(history.holdings(1, sender), Ok(Vec::new()));
}

/// Whoever has the receipts can have them in any order.
#[test]
fn the_newest_transactions_are_given_whatever_order_they_came_in() {
    let (rpc, _, at) = rpc("hoodi-block");
    let mut receipts = rpc.block_receipts(at).unwrap();
    let newest = receipts.last().unwrap().clone();
    receipts.reverse();
    let mut older = receipts[0].clone();
    older.block_number = alloy_primitives::U64::from(at.number - 1);
    older.transaction_hash = alloy_primitives::B256::ZERO;
    receipts.insert(0, older);
    let range = BlockRange {
        from: at.number - 1,
        to: at.number,
    };
    let history = RecordedHistory::new(560_048, range, receipts);
    let activity = history.activity(560_048, newest.from, range, 1).unwrap();
    assert_eq!(activity.transactions, [newest]);
}
