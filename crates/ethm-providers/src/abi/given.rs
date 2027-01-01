//! An ABI in a file that the user names.

use std::{fs, io::Read, path::Path, sync::Arc};

use alloy_json_abi::JsonAbi;
use alloy_primitives::Address;
use serde::Deserialize;

use super::{Code, Described, NameOrigin, local::Artifact as Built};

/// The ABI of a file. [`AbiLookup`](super::AbiLookup) says which contracts it
/// is for.
#[derive(Clone, Debug)]
pub struct GivenAbi {
    described: Described,
    /// The build it is from, when the file has the deployed code too.
    built: Option<Arc<Built>>,
}

/// The most that is read of all files of a command. An artifact with the whole
/// syntax tree of a contract is a few megabytes.
const MOST_ABI: u64 = 32 << 20;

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
    /// It is larger than any ABI, or all of them together are.
    #[error("with {file} the ABI files have {bytes} bytes, and {MOST_ABI} is the most")]
    TooLong {
        /// The file that was too much.
        file: String,
        /// The size of the files up to it.
        bytes: u64,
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
        let bytes = Self::bytes(&[file])?.concat();
        Self::read(&file.display().to_string(), &bytes)
    }

    /// The bytes of files that can have an ABI in them. All of them together
    /// have one limit, and their sizes are looked at before anything is read.
    pub fn bytes(files: &[impl AsRef<Path>]) -> Result<Vec<Vec<u8>>, GivenAbiError> {
        let failed = |file: &Path, source| GivenAbiError::File {
            file: file.display().to_string(),
            source,
        };
        let too_long = |file: &Path, bytes| GivenAbiError::TooLong {
            file: file.display().to_string(),
            bytes,
        };
        let mut all = 0_u64;
        for file in files.iter().map(AsRef::as_ref) {
            let size = fs::metadata(file).map_err(|source| failed(file, source))?;
            all = all.saturating_add(size.len());
            if all > MOST_ABI {
                return Err(too_long(file, all));
            }
        }
        // A pipe has no size, and a file can grow.
        let mut left = MOST_ABI;
        let mut every = Vec::new();
        for file in files.iter().map(AsRef::as_ref) {
            let mut read = Vec::new();
            let open = fs::File::open(file).map_err(|source| failed(file, source))?;
            let limit = left + 1;
            let read_all = open.take(limit).read_to_end(&mut read);
            let count = read_all.map_err(|source| failed(file, source))? as u64;
            if count > left {
                return Err(too_long(file, MOST_ABI - left + count));
            }
            left -= count;
            every.push(read);
        }
        Ok(every)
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
        Ok(Self {
            // A list of entries has no code to compare.
            built: (!is_list)
                .then(|| Built::parse(bytes, "").map(Arc::new))
                .flatten(),
            described: Described {
                origin: NameOrigin::GivenAbi,
                name: artifact.contract_name,
                abi: artifact.abi,
                compiler: String::new(),
                files: Default::default(),
                changed: Vec::new(),
                storage_layout: None,
                implementations: Vec::new(),
            },
        })
    }

    pub(super) fn abi(&self) -> &JsonAbi {
        &self.described.abi
    }

    pub(super) fn described(&self) -> Described {
        self.described.clone()
    }

    /// Whether the file has the code that runs at `address`.
    pub(super) fn is_of(&self, address: Address, code: &Code) -> bool {
        let built = self.built.as_ref();
        built.is_some_and(|it| it.is_of(address, code.bytes()))
    }
}
