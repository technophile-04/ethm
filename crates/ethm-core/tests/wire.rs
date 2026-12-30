//! Client wire shapes normalise to the canonical bytes of EIP-7928.

mod common;

use alloy_primitives::{B256, keccak256};
use ethm_core::{verify, wire};

/// One account with one storage write, `slot 0x5ae = 0x2bc` at block access
/// index 0, encoded by hand from the EIP-7928 layout
/// `[address, storage_changes, storage_reads, balance_changes, nonce_changes, code_changes]`.
const ONE_WRITE_RLP: [u8; 38] = [
    0xe5, // list, 37 bytes: the block access list
    0xe4, // list, 36 bytes: one account
    0x94, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,    // address
    0xca, // list, 10 bytes: storage_changes
    0xc9, // list, 9 bytes: one slot
    0x82, 0x05, 0xae, // slot, minimal big-endian
    0xc5, // list, 5 bytes: changes
    0xc4, // list, 4 bytes: one change
    0x80, // block access index 0
    0x82, 0x02, 0xbc, // new value, minimal big-endian
    0xc0, 0xc0, 0xc0, 0xc0, // storage_reads, balance_changes, nonce_changes, code_changes
];

#[test]
fn geth_field_names_with_short_hex_give_canonical_rlp() {
    let json = br#"[{
        "address": "0x0000000000000000000000000000000000000001",
        "storageChanges": [{"slot": "0x5ae", "slotChanges": [{"blockAccessIndex": "0x0", "postValue": "0x2bc"}]}],
        "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": []
    }]"#;

    assert_eq!(wire::change_list_rlp(json).unwrap(), ONE_WRITE_RLP);
}

#[test]
fn spec_field_names_with_padded_words_give_the_same_rlp() {
    let json = br#"[{
        "address": "0x0000000000000000000000000000000000000001",
        "storageChanges": [{
            "key": "0x00000000000000000000000000000000000000000000000000000000000005ae",
            "changes": [{"index": "0x0", "value": "0x00000000000000000000000000000000000000000000000000000000000002bc"}]
        }],
        "storageReads": [], "balanceChanges": [], "nonceChanges": [], "codeChanges": []
    }]"#;

    assert_eq!(wire::change_list_rlp(json).unwrap(), ONE_WRITE_RLP);
}

#[test]
fn json_that_is_not_a_block_access_list_is_refused() {
    assert!(wire::change_list_rlp(br#"{"result": null}"#).is_err());
}

/// The node's own `hash` and `parentHash` are the independent values: the
/// RLP made here has to hash to the one, and a checked header has to name the
/// other.
#[test]
fn a_block_object_becomes_the_rlp_its_hash_is_of() {
    for name in common::BLOCKS {
        let block = common::block(name);
        let json = serde_json::to_vec(&block.header_json).unwrap();
        let rlp = wire::header_rlp(&json).unwrap();
        assert_eq!(keccak256(&rlp), block.hash, "{name}");
        let parent: B256 = block.header_json["parentHash"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let header = verify::header(&rlp, block.hash).unwrap();
        assert_eq!(header.parent_hash(), parent, "{name}");
    }
    assert!(wire::header_rlp(b"null").is_err());
}
