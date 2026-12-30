//! `verify` on blocks recorded from live networks, one per client wire shape.

mod common;

use alloy_primitives::B256;
use common::{Block, block};
use ethm_core::{ChangeList, ValueGrade, VerifyError, verify, wire};

const HOODI_GETH: &str = "hoodi-4318120-geth.json";
const HOODI_NETHERMIND: &str = "hoodi-4318120-nethermind.json";
const SEPOLIA_GETH: &str = "sepolia-12443005-geth.json";
const MAINNET_RETH: &str = "mainnet-26743249-reth.json";

fn checked_change_list(block: &Block) -> Result<ChangeList, VerifyError> {
    let header = verify::header(&block.header_rlp, block.hash)?;
    let rlp = wire::change_list_rlp(&block.change_list_json).unwrap();
    verify::change_list(&rlp, &header)
}

fn assert_matches_live_header(name: &str) {
    let block = block(name);
    let change_list = checked_change_list(&block).unwrap();

    assert!(
        block.header_commitment.is_some(),
        "{name} has no commitment to match"
    );
    assert_eq!(Some(change_list.hash()), block.header_commitment);
    assert_eq!(change_list.grade(), ValueGrade::Chain);
    assert!(!change_list.accounts().is_empty());
}

#[test]
fn hoodi_change_list_from_geth_matches_the_live_header() {
    assert_matches_live_header(HOODI_GETH);
}

#[test]
fn hoodi_change_list_from_nethermind_matches_the_live_header() {
    assert_matches_live_header(HOODI_NETHERMIND);
}

#[test]
fn sepolia_change_list_from_geth_matches_the_live_header() {
    assert_matches_live_header(SEPOLIA_GETH);
}

#[test]
fn two_clients_serve_different_json_and_the_same_change_list() {
    let (geth, nethermind) = (block(HOODI_GETH), block(HOODI_NETHERMIND));

    assert_eq!(geth.hash, nethermind.hash);
    assert_ne!(geth.change_list_json, nethermind.change_list_json);
    assert_eq!(
        checked_change_list(&geth).unwrap(),
        checked_change_list(&nethermind).unwrap()
    );
}

#[test]
fn nethermind_pads_words_that_the_commitment_leaves_out() {
    let json = String::from_utf8(block(HOODI_NETHERMIND).change_list_json).unwrap();

    // A slot key below 2^16, written as 32 bytes. The check above passes only
    // because the leading zeros are gone before hashing.
    assert!(
        json.contains(r#""key":"0x000000000000000000000000000000000000000000000000000000000000"#)
    );
}

#[test]
fn mainnet_before_the_fork_has_no_commitment_and_is_unverified() {
    let block = block(MAINNET_RETH);
    let header = verify::header(&block.header_rlp, block.hash).unwrap();
    let rlp = wire::change_list_rlp(&block.change_list_json).unwrap();

    assert_eq!(header.change_list_hash(), None);
    assert_eq!(
        verify::change_list(&rlp, &header),
        Err(VerifyError::NotCommitted)
    );

    let change_list = ChangeList::unverified(&rlp).unwrap();
    assert_eq!(change_list.grade(), ValueGrade::Unverified);
    assert!(!change_list.accounts().is_empty());
}

#[test]
fn a_change_list_checked_against_another_block_is_refused() {
    let hoodi = block(HOODI_GETH);
    let sepolia = block(SEPOLIA_GETH);
    let sepolia_header = verify::header(&sepolia.header_rlp, sepolia.hash).unwrap();
    let hoodi_rlp = wire::change_list_rlp(&hoodi.change_list_json).unwrap();

    assert!(matches!(
        verify::change_list(&hoodi_rlp, &sepolia_header),
        Err(VerifyError::ChangeListHash { expected, .. }) if Some(expected) == sepolia.header_commitment
    ));
}

#[test]
fn a_header_is_refused_under_a_block_hash_it_does_not_hash_to() {
    let block = block(HOODI_GETH);
    let other_hash = B256::repeat_byte(0x11);

    assert!(matches!(
        verify::header(&block.header_rlp, other_hash),
        Err(VerifyError::HeaderHash { expected, computed }) if expected == other_hash && computed == block.hash
    ));
}

#[test]
fn unverified_bytes_with_a_trailing_byte_are_refused() {
    let mut rlp = wire::change_list_rlp(&block(MAINNET_RETH).change_list_json).unwrap();
    rlp.push(0x80);

    assert!(ChangeList::unverified(&rlp).is_err());
}
