//! The checks beyond the Change List: transactions and receipts against the
//! header's roots, accounts and slots against the state root, and the three
//! ways to build a `BlockInput`.

mod common;

use alloy_primitives::{B256, Bytes, U256, address, b256, keccak256};
use common::{BLOCKS, HOODI_GETH, MAINNET_RETH, SEPOLIA_GETH, block, proof};
use ethm_core::{BlockInput, ChangeList, InputError, ValueGrade, VerifyError, verify, wire};
use serde_json::Value;

const TEST_DOLLAR_PROOF: &str = "sepolia-12443495-0x4eef93356089c7997528b764cbd937416c259d61.json";
const ABSENT_PROOF: &str = "sepolia-12443495-0x000000000000000000000000000000dead00be02.json";
const SMALL_VALUE_PROOF: &str = "mainnet-26748443-0xdac17f958d2ee523a2206206994597c13d831ec7.json";

#[test]
fn transactions_and_receipts_hash_to_the_roots_in_the_header() {
    for name in BLOCKS {
        let block = block(name);
        let header = verify::header(&block.header_rlp, block.hash).unwrap();
        let served: Vec<Value> = serde_json::from_slice(&block.transactions_json).unwrap();

        let encoded = wire::transactions_2718(&block.transactions_json).unwrap();
        let transactions = verify::transactions(&encoded, &header).unwrap();
        let receipts =
            verify::receipts(&wire::receipts_2718(&block.receipts_json).unwrap(), &header).unwrap();

        assert_eq!(transactions.txs().len(), served.len(), "{name}");
        assert_eq!(receipts.receipts().len(), served.len(), "{name}");
        // The node's own `hash` field is the independent value.
        for (tx, served) in transactions.txs().iter().zip(&served) {
            let hash: B256 = served["hash"].as_str().unwrap().parse().unwrap();
            assert_eq!(tx.hash, hash, "{name}");
        }
    }
}

#[test]
fn one_changed_byte_in_a_transaction_or_a_receipt_is_refused() {
    let block = block(SEPOLIA_GETH);
    let header = verify::header(&block.header_rlp, block.hash).unwrap();
    let flip = |mut items: Vec<Bytes>| {
        let mut bytes = items[3].to_vec();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        items[3] = bytes.into();
        items
    };

    let transactions = flip(wire::transactions_2718(&block.transactions_json).unwrap());
    assert!(matches!(
        verify::transactions(&transactions, &header),
        Err(VerifyError::TransactionsRoot { .. })
    ));
    let receipts = flip(wire::receipts_2718(&block.receipts_json).unwrap());
    assert!(matches!(
        verify::receipts(&receipts, &header),
        Err(VerifyError::ReceiptsRoot { .. })
    ));
}

#[test]
fn only_a_list_the_header_commits_to_gives_the_chain_grade() {
    assert_eq!(block(SEPOLIA_GETH).input().value(), ValueGrade::Chain);
    assert_eq!(block(HOODI_GETH).input().value(), ValueGrade::Chain);
    // Mainnet before the fork: the header has no commitment.
    assert_eq!(block(MAINNET_RETH).input().value(), ValueGrade::Unverified);
}

#[test]
fn a_checked_input_refuses_parts_that_were_not_checked_against_its_header() {
    let sepolia = block(SEPOLIA_GETH);
    let header = verify::header(&sepolia.header_rlp, sepolia.hash).unwrap();
    let transactions = verify::transactions(
        &wire::transactions_2718(&sepolia.transactions_json).unwrap(),
        &header,
    )
    .unwrap();
    let receipts = verify::receipts(
        &wire::receipts_2718(&sepolia.receipts_json).unwrap(),
        &header,
    )
    .unwrap();
    let rlp = wire::change_list_rlp(&sepolia.change_list_json).unwrap();
    let list = || verify::change_list(&rlp, &header).unwrap();

    // The same bytes, never checked.
    let unchecked = ChangeList::unverified(&rlp).unwrap();
    assert_eq!(
        BlockInput::new(
            sepolia.chain_id,
            &header,
            unchecked,
            &transactions,
            &receipts
        ),
        Err(InputError::ChangeListNotChecked)
    );

    // A list checked against another block's header.
    let hoodi = block(HOODI_GETH);
    let other = verify::header(&hoodi.header_rlp, hoodi.hash).unwrap();
    let other_list = verify::change_list(
        &wire::change_list_rlp(&hoodi.change_list_json).unwrap(),
        &other,
    )
    .unwrap();
    assert_eq!(
        BlockInput::new(
            sepolia.chain_id,
            &header,
            other_list,
            &transactions,
            &receipts
        ),
        Err(InputError::ChangeListNotChecked)
    );

    // Transactions checked against another block's header.
    let other_transactions = verify::transactions(
        &wire::transactions_2718(&hoodi.transactions_json).unwrap(),
        &other,
    )
    .unwrap();
    assert_eq!(
        BlockInput::new(
            sepolia.chain_id,
            &header,
            list(),
            &other_transactions,
            &receipts
        ),
        Err(InputError::OtherBlock("transactions"))
    );

    // The right parts under the wrong chain.
    assert_eq!(
        BlockInput::new(1, &header, list(), &transactions, &receipts),
        Err(InputError::ChainId {
            expected: 1,
            found: sepolia.chain_id
        })
    );
    assert!(BlockInput::new(sepolia.chain_id, &header, list(), &transactions, &receipts).is_ok());
}

#[test]
fn an_account_and_its_slots_are_proven_against_the_state_root() {
    let recorded = proof(TEST_DOLLAR_PROOF);
    let header = verify::header(&recorded.header_rlp, recorded.hash).unwrap();
    let (claim, slots) = wire::proof(&recorded.proof_json).unwrap();

    let state = verify::account(&claim, header.state_root()).unwrap();
    assert!(state.exists());
    assert_eq!(
        state.address(),
        address!("4eef93356089c7997528b764cbd937416c259d61")
    );
    // `cast codehash` of the same account.
    assert_eq!(
        state.code_hash(),
        b256!("a893523fa921e7ba83fee2bc943e6e9515db43b283be1c6c6ea57be0c6d7eda6")
    );
    assert_eq!(state.nonce(), 1);

    // Slot 2 holds the supply, slot 5 is a mapping base and holds nothing.
    assert_eq!(slots[0].slot, U256::from(2));
    assert_eq!(
        verify::storage(&slots[0], state.storage_root()).unwrap(),
        U256::from(0x1ea26e9276065_u64)
    );
    assert_eq!(
        verify::storage(&slots[1], state.storage_root()).unwrap(),
        U256::ZERO
    );
}

#[test]
fn a_proof_for_another_claim_is_refused() {
    let recorded = proof(TEST_DOLLAR_PROOF);
    let header = verify::header(&recorded.header_rlp, recorded.hash).unwrap();
    let (claim, slots) = wire::proof(&recorded.proof_json).unwrap();
    let state = verify::account(&claim, header.state_root()).unwrap();
    let refused = |result: Result<_, VerifyError>| matches!(result, Err(VerifyError::Proof(_)));

    let mut richer = claim.clone();
    richer.balance = U256::from(1);
    assert!(refused(
        verify::account(&richer, header.state_root()).map(|_| ())
    ));

    let mut other_root = claim.clone();
    other_root.storage_root = B256::repeat_byte(1);
    assert!(refused(
        verify::account(&other_root, header.state_root()).map(|_| ())
    ));

    let mut cut = claim.clone();
    cut.proof.pop();
    assert!(refused(
        verify::account(&cut, header.state_root()).map(|_| ())
    ));

    assert!(refused(
        verify::account(&claim, B256::repeat_byte(2)).map(|_| ())
    ));

    let mut more = slots[0].clone();
    more.value += U256::from(1);
    assert!(refused(
        verify::storage(&more, state.storage_root()).map(|_| ())
    ));

    // A slot that holds a value, claimed empty.
    let mut empty = slots[0].clone();
    empty.value = U256::ZERO;
    assert!(refused(
        verify::storage(&empty, state.storage_root()).map(|_| ())
    ));

    // An empty slot, claimed to hold a value.
    let mut full = slots[1].clone();
    full.value = U256::from(7);
    assert!(refused(
        verify::storage(&full, state.storage_root()).map(|_| ())
    ));
}

/// Reth lists the last node of a small value by itself too, although it is
/// shorter than a hash and so stands inside the node before it.
#[test]
fn a_node_that_is_listed_again_after_its_parent_is_no_failed_proof() {
    let recorded = proof(SMALL_VALUE_PROOF);
    let header = verify::header(&recorded.header_rlp, recorded.hash).unwrap();
    let (claim, slots) = wire::proof(&recorded.proof_json).unwrap();
    let root = verify::account(&claim, header.state_root())
        .unwrap()
        .storage_root();
    let small = &slots[0];
    assert!(small.proof.last().unwrap().len() < 32);
    assert_eq!(verify::storage(small, root).unwrap(), U256::from(0x40));

    // What clients serve that do not list it.
    let mut once = small.clone();
    once.proof.pop();
    assert_eq!(verify::storage(&once, root).unwrap(), U256::from(0x40));

    // The parent is what proves the value.
    let mut no_parent = small.clone();
    no_parent.proof.remove(small.proof.len() - 2);
    let mut more = small.clone();
    more.value += U256::from(1);
    let mut empty = small.clone();
    empty.value = U256::ZERO;
    for wrong in [no_parent, more, empty] {
        assert!(matches!(
            verify::storage(&wrong, root),
            Err(VerifyError::Proof("storage value"))
        ));
    }
}

#[test]
fn an_account_that_does_not_exist_is_proven_absent() {
    let recorded = proof(ABSENT_PROOF);
    let header = verify::header(&recorded.header_rlp, recorded.hash).unwrap();
    let (claim, _) = wire::proof(&recorded.proof_json).unwrap();

    let state = verify::account(&claim, header.state_root()).unwrap();
    assert!(!state.exists());

    // The same nodes do not prove that it holds a balance.
    let mut funded = claim.clone();
    funded.balance = U256::from(1);
    assert!(matches!(
        verify::account(&funded, header.state_root()),
        Err(VerifyError::Proof(_))
    ));
}

/// A block hash is the hash of one header. Bytes after the header are under
/// the same hash, and no header.
#[test]
fn a_header_with_bytes_after_it_is_refused() {
    let block = block(SEPOLIA_GETH);
    let mut longer = block.header_rlp.clone();
    longer.push(0x80);

    assert!(matches!(
        verify::header(&longer, keccak256(&longer)),
        Err(VerifyError::MalformedHeader(_))
    ));
}

/// A header that commits to `items` as both its transactions and its
/// receipts.
fn header_of(items: &[Bytes]) -> ethm_core::Header {
    let root = alloy_trie::root::ordered_trie_root_with_encoder(items, |item, out| {
        out.extend_from_slice(item)
    });
    let fields = alloy_consensus::Header {
        transactions_root: root,
        receipts_root: root,
        ..Default::default()
    };
    let rlp = alloy_rlp::encode(&fields);
    verify::header(&rlp, keccak256(&rlp)).unwrap()
}

/// The root covers a transaction's bytes whatever they are. One this build
/// cannot read is refused, as a receipt is: read as a transaction with no
/// recipient and no calldata, it would pass for a contract creation.
#[test]
fn a_transaction_this_build_cannot_read_is_refused_as_a_receipt_is() {
    let unknown = [Bytes::from_static(&[0x7e, 0xc0])];
    let header = header_of(&unknown);
    assert!(matches!(
        verify::transactions(&unknown, &header),
        Err(VerifyError::MalformedTransaction { index: 0, .. })
    ));
    assert!(matches!(
        verify::receipts(&unknown, &header),
        Err(VerifyError::MalformedReceipt { index: 0, .. })
    ));

    // A real transaction with one byte after it is not that transaction.
    let block = block(SEPOLIA_GETH);
    let mut served = wire::transactions_2718(&block.transactions_json).unwrap();
    served.truncate(2);
    assert!(verify::transactions(&served, &header_of(&served)).is_ok());
    let mut longer = served[1].to_vec();
    longer.push(0);
    served[1] = longer.into();
    assert!(matches!(
        verify::transactions(&served, &header_of(&served)),
        Err(VerifyError::MalformedTransaction { index: 1, .. })
    ));
}
