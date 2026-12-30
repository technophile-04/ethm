//! Stored mutants: one changed byte in a checked input must be refused.
//!
//! Each file in `fixtures/mutants` names a recorded block or proof, the input
//! to corrupt, the byte to flip and the error that must come back. The input
//! has to pass untouched first, so a mutant is never caught for the wrong
//! reason.

mod common;

use std::{fs, path::Path};

use alloy_primitives::Bytes;
use common::{block, proof};
use ethm_core::{
    CanonError, Class, FactStream, HintSet, LayoutSet, Prestate, VerifyError, decode, verify, wire,
};
use serde_json::Value;

/// What refused the input, as the stored mutants name it.
fn caught(error: &VerifyError) -> &'static str {
    match error {
        VerifyError::HeaderHash { .. } => "header_hash",
        VerifyError::ChangeListHash { .. } => "change_list_hash",
        VerifyError::TransactionsRoot { .. } => "transactions_root",
        VerifyError::ReceiptsRoot { .. } => "receipts_root",
        VerifyError::Proof(_) => "proof",
        other => panic!("caught as {other}, which no stored mutant expects"),
    }
}

/// Every check of one recorded block, on inputs a mutant may have changed.
fn check_block(
    block: &common::Block,
    header_rlp: &[u8],
    change_list_rlp: &[u8],
    transactions: &[Bytes],
    receipts: &[Bytes],
) -> Result<(), VerifyError> {
    let header = verify::header(header_rlp, block.hash)?;
    if header.change_list_hash().is_some() {
        verify::change_list(change_list_rlp, &header)?;
    }
    verify::transactions(transactions, &header)?;
    verify::receipts(receipts, &header)?;
    Ok(())
}

fn block_mutant(name: &str, mutant: &Value) -> &'static str {
    let block = block(mutant["block"].as_str().unwrap());
    let mut header_rlp = block.header_rlp.clone();
    let mut change_list_rlp = wire::change_list_rlp(&block.change_list_json).unwrap();
    let mut transactions = wire::transactions_2718(&block.transactions_json).unwrap();
    let mut receipts = wire::receipts_2718(&block.receipts_json).unwrap();
    check_block(
        &block,
        &header_rlp,
        &change_list_rlp,
        &transactions,
        &receipts,
    )
    .unwrap_or_else(|error| panic!("{name}: the block must pass untouched: {error}"));

    let offset = mutant["offset"].as_u64().unwrap() as usize;
    let xor = mutant["xor"].as_u64().unwrap() as u8;
    let item = mutant["item"].as_u64().unwrap_or(0) as usize;
    let flip = |items: &mut Vec<Bytes>| {
        let mut bytes = items[item].to_vec();
        bytes[offset] ^= xor;
        items[item] = bytes.into();
    };
    match mutant["input"].as_str().unwrap() {
        "header" => header_rlp[offset] ^= xor,
        "change_list" => change_list_rlp[offset] ^= xor,
        "transaction" => flip(&mut transactions),
        "receipt" => flip(&mut receipts),
        other => panic!("{name}: unknown input {other}"),
    }
    match check_block(
        &block,
        &header_rlp,
        &change_list_rlp,
        &transactions,
        &receipts,
    ) {
        Ok(()) => panic!("{name}: the mutant passed every check"),
        Err(error) => caught(&error),
    }
}

fn proof_mutant(name: &str, mutant: &Value) -> &'static str {
    let recorded = proof(mutant["proof"].as_str().unwrap());
    let header = verify::header(&recorded.header_rlp, recorded.hash).unwrap();
    let (mut account, mut slots) = wire::proof(&recorded.proof_json).unwrap();
    let state = verify::account(&account, header.state_root())
        .unwrap_or_else(|error| panic!("{name}: the proof must pass untouched: {error}"));
    verify::storage(&slots[0], state.storage_root()).unwrap();

    let node = mutant["node"].as_u64().unwrap() as usize;
    let offset = mutant["offset"].as_u64().unwrap() as usize;
    let xor = mutant["xor"].as_u64().unwrap() as u8;
    let flip = |nodes: &mut Vec<Bytes>| {
        let mut bytes = nodes[node].to_vec();
        bytes[offset] ^= xor;
        nodes[node] = bytes.into();
    };
    let result = match mutant["input"].as_str().unwrap() {
        "account_proof" => {
            flip(&mut account.proof);
            verify::account(&account, header.state_root()).map(|_| ())
        }
        "storage_proof" => {
            flip(&mut slots[0].proof);
            verify::storage(&slots[0], state.storage_root()).map(|_| ())
        }
        other => panic!("{name}: unknown input {other}"),
    };
    match result {
        Ok(()) => panic!("{name}: the mutant passed every check"),
        Err(error) => caught(&error),
    }
}

/// A stream that lost one Dark Write and kept its header: P12 at the bytes.
fn stream_mutant(name: &str, mutant: &Value) -> &'static str {
    let input = block(mutant["block"].as_str().unwrap()).input();
    let mut stream = decode(
        &input,
        &LayoutSet::empty(),
        &HintSet::default(),
        &Prestate::empty(),
    );
    FactStream::decode(&stream.encode())
        .unwrap_or_else(|error| panic!("{name}: the stream must pass untouched: {error}"));

    let nth = mutant["drop_dark"].as_u64().unwrap() as usize;
    let position = stream
        .facts
        .iter()
        .enumerate()
        .filter(|(_, fact)| fact.class() == Some(Class::Dark))
        .map(|(position, _)| position)
        .nth(nth)
        .unwrap_or_else(|| panic!("{name}: the block has no such dark write"));
    stream.facts.remove(position);
    match FactStream::decode(&stream.encode()) {
        Ok(_) => panic!("{name}: a stream that dropped a dark write was accepted"),
        Err(CanonError::Form(_)) => "stream_counts",
        Err(other) => panic!("{name}: caught as {other}, which no stored mutant expects"),
    }
}

#[test]
fn every_stored_mutant_is_caught() {
    let mutants = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mutants");
    let mut files: Vec<_> = fs::read_dir(mutants)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    assert!(files.len() >= 9, "stored mutants are missing");

    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let mutant: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let caught = match mutant["input"].as_str().unwrap() {
            "account_proof" | "storage_proof" => proof_mutant(&name, &mutant),
            "stream" => stream_mutant(&name, &mutant),
            _ => block_mutant(&name, &mutant),
        };
        assert_eq!(caught, mutant["caught_as"].as_str().unwrap(), "{name}");
    }
}
