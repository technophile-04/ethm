//! Loads one recorded block and the layouts given for it, and checks every
//! part before anything is decoded.

use std::{fs, path::Path};

use alloy_primitives::{B256, hex};
use ethm_core::{BlockError, BlockInput, LayoutSet, RawBlock, ValueGrade, verify};
use ethm_eip8317::{Layout, LayoutEnvelope};
use ethm_state::Network;
use serde_json::Value;

use crate::{Failure, words};

/// Reads a fixture's `network` and checks it names the chain the fixture's
/// transactions are signed for. The name is printed in the first line of
/// every answer, so it is one of the known words and never text from the
/// fixture.
fn network(name: &str, chain_id: u64) -> Result<Network, Failure> {
    let network: Network = name.parse().map_err(|_| {
        Failure::usage(format!(
            "the fixture's `network` is {}, not one of mainnet, sepolia, hoodi",
            words::quoted(name)
        ))
    })?;
    if network.chain_id() != chain_id {
        return Err(Failure::usage(format!(
            "the fixture's `network` is {name} and its `chain_id` is {chain_id}, which is another network"
        )));
    }
    Ok(network)
}

/// A recorded block whose parts were checked against its header.
pub(crate) struct Block {
    pub(crate) network: Network,
    pub(crate) input: BlockInput,
    /// The hash of each transaction, in block order.
    pub(crate) transactions: Vec<B256>,
}

impl Block {
    /// Whether the header commits to the Change List.
    pub(crate) fn committed(&self) -> bool {
        self.input.value() == ValueGrade::Chain
    }
}

fn field<'a>(fixture: &'a Value, name: &str) -> Result<&'a Value, Failure> {
    fixture
        .get(name)
        .filter(|value| !value.is_null())
        .ok_or_else(|| Failure::usage(format!("the fixture has no `{name}`")))
}

/// Reads a fixture written by `cargo xtask record` and checks it: the header
/// against the block hash, then the Change List, the transactions and the
/// receipts against the header. A part that fails its check is exit code 4,
/// and nothing is decoded from it.
pub(crate) fn load(path: &Path) -> Result<Block, Failure> {
    let bytes =
        fs::read(path).map_err(|error| Failure::missing(format!("{}: {error}", path.display())))?;
    let fixture: Value = serde_json::from_slice(&bytes)
        .map_err(|error| Failure::usage(format!("{}: not a fixture: {error}", path.display())))?;
    let text = |name: &str| -> Result<&str, Failure> {
        field(&fixture, name)?
            .as_str()
            .ok_or_else(|| Failure::usage(format!("the fixture's `{name}` is not a string")))
    };
    let json = |name: &str| -> Result<Vec<u8>, Failure> {
        serde_json::to_vec(field(&fixture, name)?)
            .map_err(|error| Failure::usage(error.to_string()))
    };

    let hash: B256 = text("block_hash")?
        .parse()
        .map_err(|_| Failure::usage("the fixture's `block_hash` is not a hash".into()))?;
    let header_rlp = hex::decode(text("header_rlp")?)
        .map_err(|_| Failure::usage("the fixture's `header_rlp` is not hex".into()))?;
    let chain_id = field(&fixture, "chain_id")?
        .as_u64()
        .ok_or_else(|| Failure::usage("the fixture's `chain_id` is not a number".into()))?;
    let network = self::network(text("network")?, chain_id)?;
    // A header that does not hash to the block hash is refused below, with
    // the parts that hang off it.
    if let Ok(header) = verify::header(&header_rlp, hash)
        && network.misses_commitment(&header)
    {
        return Err(Failure::no_commitment(header.number(), network));
    }

    let (input, transactions) = RawBlock {
        chain_id,
        hash,
        header_rlp: &header_rlp,
        change_list: &json("change_list")?,
        transactions: &json("transactions")?,
        receipts: &json("receipts")?,
    }
    .check()
    .map_err(|error| match error {
        // Bytes no client serves are a broken file. Bytes that do not match
        // what the block committed to are a failed check.
        BlockError::Wire(_) | BlockError::ChangeList(_) => Failure::usage(error.to_string()),
        BlockError::Verify(_) | BlockError::Input(_) => Failure::check(error),
    })?;

    Ok(Block {
        network,
        transactions: transactions.txs().iter().map(|tx| tx.hash).collect(),
        input,
    })
}

/// Reads each Layout File, with the envelope beside it when there is one
/// (`name.json` and `name.envelope.json`), and assigns it to every account
/// of the block its `context` names.
///
/// A layout with no envelope has earned no name grade, so its names place
/// values and are not printed as trusted.
pub(crate) fn layouts(files: &[impl AsRef<Path>], block: &Block) -> Result<LayoutSet, Failure> {
    let mut set = LayoutSet::empty();
    for file in files {
        let file = file.as_ref();
        let name = file.display();
        let bytes = fs::read(file).map_err(|error| Failure::missing(format!("{name}: {error}")))?;
        let layout = Layout::parse(&bytes)
            .map_err(|error| Failure::usage(format!("{name}: {}", words::layout_error(&error))))?;
        let beside = file.with_extension("envelope.json");
        let envelope = match fs::read(&beside) {
            Ok(bytes) => Some(LayoutEnvelope::parse(&bytes).map_err(|error| {
                Failure::usage(format!(
                    "{}: {}",
                    beside.display(),
                    words::envelope_error(&error)
                ))
            })?),
            Err(_) => None,
        };
        let mut assigned = false;
        for account in block.input.change_list().accounts() {
            if layout.applies(block.input.chain_id(), account.address, None, None) {
                // Assigning checks the envelope against the layout.
                set = set
                    .assign(account.address, 0, layout.clone(), envelope.clone())
                    .map_err(|error| {
                        Failure::usage(format!(
                            "{}: {}",
                            beside.display(),
                            words::assign_error(&error)
                        ))
                    })?;
                assigned = true;
            }
        }
        if !assigned {
            return Err(Failure::usage(format!(
                "{name}: its context names no account of this block"
            )));
        }
    }
    Ok(set)
}
