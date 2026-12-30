//! Stored mutants: one changed byte in a checked input must be refused.
//!
//! Each file in `fixtures/mutants` names a recorded block, the input to
//! corrupt, the byte to flip and the error that must come back. The block has
//! to pass untouched first, so a mutant is never caught for the wrong reason.

mod common;

use std::{fs, path::Path};

use alloy_primitives::B256;
use common::block;
use ethm_core::{VerifyError, verify, wire};
use serde_json::Value;

/// Runs both checks and returns the Change List hash they agree on.
fn check(header_rlp: &[u8], change_list_rlp: &[u8], hash: B256) -> Result<B256, VerifyError> {
    let header = verify::header(header_rlp, hash)?;
    Ok(verify::change_list(change_list_rlp, &header)?.hash())
}

#[test]
fn every_stored_mutant_is_caught() {
    let mutants = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mutants");
    let mut files: Vec<_> = fs::read_dir(mutants)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no stored mutants to run");

    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let mutant: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let block = block(mutant["block"].as_str().unwrap());
        let mut header_rlp = block.header_rlp.clone();
        let mut change_list_rlp = wire::change_list_rlp(&block.change_list_json).unwrap();
        assert_eq!(
            check(&header_rlp, &change_list_rlp, block.hash).ok(),
            block.header_commitment,
            "{name}: the block must pass untouched"
        );

        let input = match mutant["input"].as_str().unwrap() {
            "header" => &mut header_rlp,
            "change_list" => &mut change_list_rlp,
            other => panic!("{name}: unknown input {other}"),
        };
        let offset = mutant["offset"].as_u64().unwrap() as usize;
        input[offset] ^= mutant["xor"].as_u64().unwrap() as u8;

        let caught = match check(&header_rlp, &change_list_rlp, block.hash) {
            Ok(_) => panic!("{name}: the mutant passed every check"),
            Err(VerifyError::HeaderHash { .. }) => "header_hash",
            Err(VerifyError::ChangeListHash { .. }) => "change_list_hash",
            Err(other) => panic!("{name}: caught as {other}, which no stored mutant expects"),
        };
        assert_eq!(caught, mutant["caught_as"].as_str().unwrap(), "{name}");
    }
}
