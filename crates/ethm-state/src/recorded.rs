//! One block in a file: a fixture, or a block of an archive.

use alloy_primitives::{B256, Bytes, hex};
use ethm_core::{BlockInput, verify, verify::Transactions};
use serde_json::{Value, json};

use crate::{backend::ServedBlock, network::Network, state::StateError};

/// Why bytes are not a recorded block.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecordedError {
    /// Not JSON.
    #[error("not a fixture: {0}")]
    Json(String),
    /// A field is not there.
    #[error("the fixture has no `{0}`")]
    Missing(&'static str),
    /// A field has another type.
    #[error("the fixture's `{0}` is not {1}")]
    Type(&'static str, &'static str),
    /// A network this build does not know. The name is from the file.
    #[error("the fixture's `network` is {0:?}, not one of mainnet, sepolia, hoodi")]
    Network(String),
    /// The chain id is another network's.
    #[error(
        "the fixture's `network` is {network} and its `chain_id` is {chain_id}, which is another network"
    )]
    Chain {
        /// The network it names.
        network: Network,
        /// The chain id it has.
        chain_id: u64,
    },
}

/// Who said that a hash is a block's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderFrom {
    /// A light client checked who signed for it.
    LightClient,
    /// A node named it, and nobody signed for it. No value of the block is
    /// then graded `chain`.
    Rpc,
    /// The file does not say, as a fixture does not. Whoever keeps the file
    /// vouches for the hash.
    Keeper,
}

impl HeaderFrom {
    /// Reads `header_from`. A word this build does not know is refused: it
    /// may be the name of something that proves less.
    fn read(said: Option<&Value>) -> Result<Self, RecordedError> {
        match said.map(Value::as_str) {
            None => Ok(Self::Keeper),
            Some(Some("light client")) => Ok(Self::LightClient),
            Some(Some("rpc")) => Ok(Self::Rpc),
            Some(_) => Err(RecordedError::Type(
                "header_from",
                "`light client` or `rpc`",
            )),
        }
    }

    /// The word in a file.
    fn word(self) -> Option<&'static str> {
        match self {
            Self::LightClient => Some("light client"),
            Self::Rpc => Some("rpc"),
            Self::Keeper => None,
        }
    }
}

/// A block as a node served it, with its hash and its network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedBlock {
    /// The network.
    pub network: Network,
    /// The block hash.
    pub hash: B256,
    /// Who vouches for it.
    pub header_from: HeaderFrom,
    /// The parts.
    pub served: ServedBlock,
}

impl RecordedBlock {
    /// Reads a file. Nothing in it is checked yet.
    pub fn read(bytes: &[u8]) -> Result<Self, RecordedError> {
        let file: Value = serde_json::from_slice(bytes)
            .map_err(|error| RecordedError::Json(error.to_string()))?;
        let field = |name: &'static str| {
            file.get(name)
                .filter(|value| !value.is_null())
                .ok_or(RecordedError::Missing(name))
        };
        let text = |name| {
            field(name)?
                .as_str()
                .ok_or(RecordedError::Type(name, "a string"))
        };
        let part = |name| Ok::<_, RecordedError>(field(name)?.to_string().into_bytes());
        let hash = text("block_hash")?
            .parse()
            .map_err(|_| RecordedError::Type("block_hash", "a hash"))?;
        let header_rlp = hex::decode(text("header_rlp")?)
            .map_err(|_| RecordedError::Type("header_rlp", "hex"))?;
        let chain_id = field("chain_id")?
            .as_u64()
            .ok_or(RecordedError::Type("chain_id", "a number"))?;
        let name = text("network")?;
        let network: Network = name
            .parse()
            .map_err(|_| RecordedError::Network(name.into()))?;
        if network.chain_id() != chain_id {
            return Err(RecordedError::Chain { network, chain_id });
        }
        Ok(Self {
            network,
            hash,
            header_from: HeaderFrom::read(file.get("header_from"))?,
            served: ServedBlock {
                header_rlp: Bytes::from(header_rlp),
                change_list: part("change_list")?,
                transactions: part("transactions")?,
                receipts: part("receipts")?,
            },
        })
    }

    /// The file. The same block gives the same bytes.
    pub fn to_json(&self) -> Vec<u8> {
        let part = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).unwrap_or(Value::Null);
        let mut file = json!({
            "network": self.network.name(),
            "chain_id": self.network.chain_id(),
            "block_hash": self.hash,
            "header_rlp": self.served.header_rlp,
            "change_list": part(&self.served.change_list),
            "transactions": part(&self.served.transactions),
            "receipts": part(&self.served.receipts),
        });
        if let Some(word) = self.header_from.word() {
            file["header_from"] = word.into();
        }
        file.to_string().into_bytes()
    }

    /// Checks the header against the hash and every part against the header.
    /// A block after the fork whose header commits to no Change List is
    /// refused, and that is said before anything about its parts.
    pub fn check(&self) -> Result<(BlockInput, Transactions), StateError> {
        if let Ok(header) = verify::header(&self.served.header_rlp, self.hash)
            && self.network.misses_commitment(&header)
        {
            return Err(StateError::NoCommitment {
                number: header.number(),
                network: self.network,
            });
        }
        let (input, transactions) = self
            .served
            .check(self.network.chain_id(), self.hash)
            .map_err(|source| StateError::Block {
                block: self.hash,
                source,
            })?;
        let input = if self.header_from == HeaderFrom::Rpc {
            input.untrusted()
        } else {
            input
        };
        Ok((input, transactions))
    }
}
