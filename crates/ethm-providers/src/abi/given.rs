//! An ABI in a file that the user names.

use std::{fs, path::Path};

use alloy_json_abi::JsonAbi;
use alloy_primitives::Address;
use serde::Deserialize;

use super::{AbiProvider, Code, Described, NameOrigin};
use crate::ProviderError;

/// The ABI of a file. Whoever gave it said what it is for, so it answers for
/// whatever contract it is asked about.
#[derive(Clone, Debug)]
pub struct GivenAbi(Described);

/// A file that has no ABI in it.
#[derive(Debug, thiserror::Error)]
pub enum GivenAbiError {
    /// It cannot be read.
    #[error("{file} cannot be read")]
    File {
        /// The file.
        file: String,
        /// Why.
        source: std::io::Error,
    },
    /// It is something else.
    #[error("{file} is neither an ABI nor a build artifact with one")]
    Json {
        /// The file.
        file: String,
        /// Why.
        source: serde_json::Error,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Artifact {
    abi: JsonAbi,
    #[serde(default)]
    contract_name: String,
}

impl GivenAbi {
    /// Reads a list of ABI entries, or an artifact of Foundry or Hardhat.
    pub fn open(file: &Path) -> Result<Self, GivenAbiError> {
        let name = file.display().to_string();
        match fs::read(file) {
            Ok(bytes) => Self::read(&name, &bytes),
            Err(source) => Err(GivenAbiError::File { file: name, source }),
        }
    }

    /// The same from the bytes of a file that is called `name`.
    pub fn read(name: &str, bytes: &[u8]) -> Result<Self, GivenAbiError> {
        let is_list = bytes.trim_ascii_start().starts_with(b"[");
        let artifact = if is_list {
            serde_json::from_slice(bytes).map(|abi| Artifact {
                abi,
                contract_name: String::new(),
            })
        } else {
            serde_json::from_slice(bytes)
        };
        let artifact = artifact.map_err(|source| GivenAbiError::Json {
            file: name.into(),
            source,
        })?;
        Ok(Self(Described {
            origin: NameOrigin::GivenAbi,
            name: artifact.contract_name,
            abi: artifact.abi,
            compiler: String::new(),
            files: Default::default(),
            implementations: Vec::new(),
        }))
    }
}

impl AbiProvider for GivenAbi {
    fn name(&self) -> &str {
        "the given ABI"
    }

    fn contract(&self, _: u64, _: Address, _: &Code) -> Result<Option<Described>, ProviderError> {
        Ok(Some(self.0.clone()))
    }
}
