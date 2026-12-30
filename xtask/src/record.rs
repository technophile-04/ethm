//! Records one live block as a fixture.
//!
//! A fixture is refused unless it checks out: the header must hash to the
//! block hash, and a Change List the header commits to must hash to that
//! commitment. What a node says about itself and its data is written down
//! verbatim, so each fixture shows the wire shape of the client that served it.

use std::fs;

use alloy_primitives::{B256, hex};
use alloy_rlp::Encodable;
use ethm_core::{ChangeList, verify, wire};
use serde_json::{Value, json};

use crate::{Result, root};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The network the endpoint must be on.
    #[arg(long, value_enum)]
    network: Network,
    /// A JSON-RPC endpoint that answers `eth_getBlockAccessList`.
    #[arg(long, value_name = "URL")]
    rpc: String,
    /// The block number. Defaults to the latest finalized block.
    #[arg(long, value_name = "NUMBER")]
    block: Option<u64>,
    /// Record a state proof for this account at the block, in place of the
    /// block itself.
    #[arg(long, value_name = "ADDRESS")]
    prove: Option<String>,
    /// A storage slot of that account to prove. Repeatable.
    #[arg(long, value_name = "SLOT", requires = "prove")]
    slot: Vec<String>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Network {
    Mainnet,
    Sepolia,
    Hoodi,
}

impl Network {
    fn name(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Sepolia => "sepolia",
            Self::Hoodi => "hoodi",
        }
    }

    fn chain_id(self) -> u64 {
        match self {
            Self::Mainnet => 1,
            Self::Sepolia => 11_155_111,
            Self::Hoodi => 560_048,
        }
    }
}

pub(crate) fn run(args: &Args) -> Result {
    let rpc = |method: &str, params: Value| call(&args.rpc, method, params);

    let chain_id = quantity(&rpc("eth_chainId", json!([]))?)?;
    if chain_id != args.network.chain_id() {
        return Err(format!(
            "{} is chain {chain_id}, not {}",
            args.rpc,
            args.network.name()
        )
        .into());
    }

    let block_id = args
        .block
        .map_or("finalized".into(), |number| format!("{number:#x}"));
    let client = rpc("web3_clientVersion", json!([]))?;
    let mut header = rpc("eth_getBlockByNumber", json!([block_id, true]))?;
    let block_id = header["number"].clone();
    let receipts = rpc("eth_getBlockReceipts", json!([block_id]))?;
    let change_list = rpc("eth_getBlockAccessList", json!([block_id]))?;
    // A load balancer can spread these calls over several clients, and the
    // fixture would then carry the wrong client's name.
    if rpc("web3_clientVersion", json!([]))? != client {
        return Err("the endpoint switched clients between calls, record again".into());
    }
    if let Some(account) = &args.prove {
        return prove(args, &rpc, account, header, &block_id);
    }
    let transactions = header["transactions"].take();
    header
        .as_object_mut()
        .ok_or("the block is not an object")?
        .remove("transactions");

    let block_hash: B256 = serde_json::from_value(header["hash"].clone())?;
    let mut header_rlp = Vec::new();
    serde_json::from_value::<alloy_consensus::Header>(header.clone())?.encode(&mut header_rlp);
    let checked_header = verify::header(&header_rlp, block_hash)?;

    let change_list_rlp = wire::change_list_rlp(&serde_json::to_vec(&change_list)?)?;
    let check = match checked_header.change_list_hash() {
        Some(commitment) => {
            verify::change_list(&change_list_rlp, &checked_header)?;
            format!("change list matches the header commitment {commitment}")
        }
        None => {
            ChangeList::unverified(&change_list_rlp)?;
            "the header has no commitment, the change list is unverified".into()
        }
    };

    let client = client
        .as_str()
        .ok_or("the client version is not a string")?;
    let slug = client.split('/').next().unwrap_or(client).to_lowercase();
    let number = checked_header.number();
    let file = format!(
        "fixtures/blocks/{}-{number}-{slug}.json",
        args.network.name()
    );
    let fixture = json!({
        "network": args.network.name(),
        "chain_id": chain_id,
        "rpc": args.rpc,
        "client": client,
        "block_number": number,
        "block_hash": block_hash,
        "header_rlp": hex::encode_prefixed(&header_rlp),
        "header": header,
        "change_list": change_list,
        "transactions": transactions,
        "receipts": receipts,
    });
    let bytes = serde_json::to_vec(&fixture)?;
    fs::write(root().join(&file), &bytes)?;

    println!(
        "{file}: {:.1} KB from {client}",
        bytes.len() as f64 / 1024.0
    );
    println!("header hashes to {block_hash}");
    println!("{check}");
    Ok(())
}

/// Records `eth_getProof` for one account, after checking the proof against
/// the state root of a header that hashes to the block hash.
fn prove(
    args: &Args,
    rpc: &dyn Fn(&str, Value) -> Result<Value>,
    account: &str,
    mut header: Value,
    block_id: &Value,
) -> Result {
    header["transactions"].take();
    let block_hash: B256 = serde_json::from_value(header["hash"].clone())?;
    let mut header_rlp = Vec::new();
    serde_json::from_value::<alloy_consensus::Header>(header)?.encode(&mut header_rlp);
    let checked_header = verify::header(&header_rlp, block_hash)?;

    let proof = rpc("eth_getProof", json!([account, args.slot, block_id]))?;
    let (claim, slots) = wire::proof(&serde_json::to_vec(&proof)?)?;
    let state = verify::account(&claim, checked_header.state_root())?;
    for slot in &slots {
        verify::storage(slot, state.storage_root())?;
    }

    let number = checked_header.number();
    let file = format!(
        "fixtures/proofs/{}-{number}-{}.json",
        args.network.name(),
        account.to_lowercase()
    );
    let fixture = json!({
        "network": args.network.name(),
        "chain_id": args.network.chain_id(),
        "rpc": args.rpc,
        "block_number": number,
        "block_hash": block_hash,
        "header_rlp": hex::encode_prefixed(&header_rlp),
        "proof": proof,
    });
    fs::create_dir_all(root().join("fixtures/proofs"))?;
    fs::write(root().join(&file), serde_json::to_vec(&fixture)?)?;
    println!(
        "{file}: the account and {} slots are proven against state root {}",
        slots.len(),
        checked_header.state_root()
    );
    Ok(())
}

fn call(url: &str, method: &str, params: Value) -> Result<Value> {
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut response: Value = ureq::post(url)
        .send_json(&request)?
        .body_mut()
        .read_json()?;
    match response["result"].take() {
        Value::Null => Err(format!("{method} gave no result: {response}").into()),
        result => Ok(result),
    }
}

fn quantity(value: &Value) -> Result<u64> {
    let hex = value
        .as_str()
        .and_then(|text| text.strip_prefix("0x"))
        .ok_or("not a quantity")?;
    Ok(u64::from_str_radix(hex, 16)?)
}
