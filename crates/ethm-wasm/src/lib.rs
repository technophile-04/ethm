//! Browser bindings for `ethm-eip8317` and `ethm-core`, so a wallet runs the
//! same checks as the CLI. This crate owns the JavaScript type mapping and
//! nothing else.

use ethm_core::{verify, wire};
use wasm_bindgen::prelude::*;

/// Checks a block's Change List against its header.
///
/// `change_list_json` is the `result` of `eth_getBlockAccessList` in any
/// client shape, `header_rlp` is the block header, and `trusted_block_hash` is
/// a 32-byte block hash the caller already trusts. Returns the 32-byte Change
/// List hash the header commits to, and throws when any check fails.
#[wasm_bindgen(js_name = verifyChangeList)]
pub fn verify_change_list(
    change_list_json: &[u8],
    header_rlp: &[u8],
    trusted_block_hash: &[u8],
) -> Result<Vec<u8>, JsError> {
    let trusted_hash = trusted_block_hash
        .try_into()
        .map_err(|_| JsError::new("the trusted block hash must be 32 bytes"))?;
    let header = verify::header(header_rlp, trusted_hash)?;
    let rlp = wire::change_list_rlp(change_list_json)?;
    let change_list = verify::change_list(&rlp, &header)?;
    Ok(change_list.hash().to_vec())
}
