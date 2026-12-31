//! Loads one recorded block and the layouts given for it, and checks every
//! part before anything is decoded.

use std::{fs, path::Path};

use alloy_primitives::B256;
use ethm_core::{BlockError, BlockInput, LayoutSet, ValueGrade};
use ethm_eip8317::{Layout, LayoutEnvelope};
use ethm_state::{Network, RecordedBlock, RecordedError, StateError};

use crate::{Failure, words};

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

/// Reads a fixture written by `cargo xtask record`, or a block of an archive,
/// and checks it: the header against the block hash, then the Change List,
/// the transactions and the receipts against the header. A part that fails
/// its check is exit code 4, and nothing is decoded from it.
pub(crate) fn load(path: &Path) -> Result<Block, Failure> {
    let bytes =
        fs::read(path).map_err(|error| Failure::missing(format!("{}: {error}", path.display())))?;
    let recorded = RecordedBlock::read(&bytes).map_err(|error| match error {
        // The name is printed in the first line of every answer, so it is one
        // of the known words and never text from the fixture.
        RecordedError::Network(name) => Failure::usage(format!(
            "the fixture's `network` is {}, not one of mainnet, sepolia, hoodi",
            words::quoted(&name)
        )),
        RecordedError::Json(_) => Failure::usage(format!("{}: {error}", path.display())),
        error => Failure::usage(error.to_string()),
    })?;
    let (input, transactions) = recorded.check().map_err(|error| match error {
        StateError::NoCommitment { number, network } => Failure::no_commitment(number, network),
        StateError::Block { source, .. } => match source {
            // Bytes no client serves are a broken file. Bytes that do not
            // match what the block committed to are a failed check.
            BlockError::Wire(_) | BlockError::ChangeList(_) => Failure::usage(source.to_string()),
            BlockError::Verify(_) | BlockError::Input(_) => Failure::check(source),
        },
        error => Failure::check(error),
    })?;
    Ok(Block {
        network: recorded.network,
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
