//! Loads one recorded block and the layouts given for it, and checks every
//! part before anything is decoded.

use std::{fs, path::Path};

use alloy_primitives::{B256, hex};
use ethm_core::{BlockInput, ChangeList, LayoutSet, ValueGrade, verify, wire};
use ethm_eip8317::{Layout, LayoutEnvelope};
use serde_json::Value;

use crate::{Failure, text};

/// The networks a fixture may be from. The name is printed in the first
/// line of every answer, so it is one of these words and never text from the
/// fixture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Network {
    Mainnet,
    Sepolia,
    Hoodi,
}

impl Network {
    const ALL: [Self; 3] = [Self::Mainnet, Self::Sepolia, Self::Hoodi];

    pub(crate) fn name(self) -> &'static str {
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

    /// Reads a fixture's `network` and checks it names the chain the
    /// fixture's transactions are signed for.
    fn of(name: &str, chain_id: u64) -> Result<Self, Failure> {
        let network = Self::ALL
            .into_iter()
            .find(|network| network.name() == name)
            .ok_or_else(|| {
                Failure::usage(format!(
                    "the fixture's `network` is {}, not one of mainnet, sepolia, hoodi",
                    text::quoted(name)
                ))
            })?;
        if network.chain_id() != chain_id {
            return Err(Failure::usage(format!(
                "the fixture's `network` is {name} and its `chain_id` is {chain_id}, which is another network"
            )));
        }
        Ok(network)
    }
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
    let network = Network::of(text("network")?, chain_id)?;

    let header = verify::header(&header_rlp, hash).map_err(Failure::check)?;
    let wire = |error: wire::WireError| Failure::usage(error.to_string());
    let transactions = verify::transactions(
        &wire::transactions_2718(&json("transactions")?).map_err(wire)?,
        &header,
    )
    .map_err(Failure::check)?;
    let receipts = verify::receipts(
        &wire::receipts_2718(&json("receipts")?).map_err(wire)?,
        &header,
    )
    .map_err(Failure::check)?;
    let rlp = wire::change_list_rlp(&json("change_list")?).map_err(wire)?;
    let input = if header.change_list_hash().is_some() {
        let list = verify::change_list(&rlp, &header).map_err(Failure::check)?;
        BlockInput::checked(chain_id, &header, list, &transactions, &receipts)
    } else {
        let list = ChangeList::unverified(&rlp)
            .map_err(|error| Failure::usage(format!("the change list is not RLP: {error}")))?;
        BlockInput::unverified(chain_id, &header, list, &transactions, &receipts)
    }
    .map_err(Failure::check)?;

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
            .map_err(|error| Failure::usage(format!("{name}: {}", text::layout_error(&error))))?;
        let beside = file.with_extension("envelope.json");
        let envelope = match fs::read(&beside) {
            Ok(bytes) => Some(LayoutEnvelope::parse(&bytes).map_err(|error| {
                Failure::usage(format!(
                    "{}: {}",
                    beside.display(),
                    text::envelope_error(&error)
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
                            text::assign_error(&error)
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
