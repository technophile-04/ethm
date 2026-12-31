//! Verified source: the files, the ABI and the compiler's storage layout of
//! code that is running.
//!
//! The question is always "what is the source of the code with this hash",
//! never "of this address". A proxy's own source says nothing about the
//! implementation behind it, and an address can hold other code than it did
//! when it was verified.

use std::{collections::BTreeMap, sync::Arc};

use alloy_primitives::{Address, B256, hex, keccak256};
use ethm_providers::{Endpoint, Fetch, FetchFrom, Web};
use serde_json::Value;

use crate::backend::BackendError;

/// The public Sourcify server.
const SOURCIFY: &str = "https://sourcify.dev/server";

/// How the compiled source compares with the code on chain, as the
/// repository says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceMatch {
    /// Every byte, with the metadata hash, so names and comments are the
    /// ones that were compiled.
    Exact,
    /// All but the metadata hash. The names can be others.
    Partial,
}

impl SourceMatch {
    /// The word as printed, and as a layout envelope records it.
    pub fn word(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Partial => "partial",
        }
    }
}

/// The source of one piece of code.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// `keccak256` of the code this is the source of.
    pub code_hash: B256,
    /// How well it matches.
    pub matched: SourceMatch,
    /// The contract's name in the source.
    pub name: String,
    /// The language, such as `Solidity`.
    pub language: String,
    /// The compiler's version.
    pub compiler: String,
    /// The ABI.
    pub abi: Value,
    /// The compiler's own storage layout, when it emitted one.
    pub storage_layout: Option<Value>,
    /// The files by path.
    pub files: BTreeMap<String, String>,
}

/// Where source comes from.
pub trait SourceRepo: Send + Sync {
    /// What the repository says of the contract at `address`, for a caller
    /// that wants the source of `code_hash`. `None` when it has nothing.
    fn fetch(
        &self,
        chain_id: u64,
        address: Address,
        code_hash: B256,
    ) -> Result<Option<Vec<u8>>, BackendError>;

    /// The same before the code hash is known, from a repository that is
    /// asked by address and does not need it. The reader compares the answer
    /// with the hash once that is proven.
    fn fetch_ahead(&self, _chain_id: u64, _address: Address) -> Option<Fetched> {
        None
    }
}

/// What a repository answered.
pub type Fetched = Result<Option<Vec<u8>>, BackendError>;

/// The Sourcify API, version 2.
pub struct Sourcify(Endpoint);

impl Default for Sourcify {
    fn default() -> Self {
        Self(Endpoint::new(SOURCIFY))
    }
}

/// What is asked of a contract: all that [`Source::read`] reads.
fn path(chain_id: u64, address: Address) -> String {
    format!(
        "/v2/contract/{chain_id}/{address}?fields=abi,storageLayout,sources,compilation,runtimeBytecode.onchainBytecode"
    )
}

impl Sourcify {
    /// Where the source of a contract is, for whoever fetches it by itself.
    pub fn url(chain_id: u64, address: Address) -> String {
        format!("{SOURCIFY}{}", path(chain_id, address))
    }
}

/// The same by way of the seam of the told path, for a recording of what
/// Sourcify said.
pub struct SourcifyOver(pub Arc<dyn Web>);

impl SourceRepo for SourcifyOver {
    fn fetch(
        &self,
        chain_id: u64,
        address: Address,
        _: B256,
    ) -> Result<Option<Vec<u8>>, BackendError> {
        let (status, body) = self.0.fetch(&Fetch {
            url: Sourcify::url(chain_id, address),
            body: None,
            from: FetchFrom::Us,
        })?;
        match status {
            200 => Ok(Some(body)),
            404 => Ok(None),
            status => Err(BackendError::Unreachable {
                endpoint: SOURCIFY.into(),
                problem: format!("it answered with status {status}"),
            }),
        }
    }
}

impl SourceRepo for Sourcify {
    fn fetch(
        &self,
        chain_id: u64,
        address: Address,
        _: B256,
    ) -> Result<Option<Vec<u8>>, BackendError> {
        Ok(self.0.get(&path(chain_id, address))?)
    }

    fn fetch_ahead(&self, chain_id: u64, address: Address) -> Option<Fetched> {
        Some(self.fetch(chain_id, address, B256::ZERO))
    }
}

impl Source {
    /// Reads a repository's answer. `None` when it is for other code: the
    /// bytecode in it must hash to `code_hash`.
    pub fn read(body: &[u8], code_hash: B256) -> Option<Self> {
        let answer: Value = serde_json::from_slice(body).ok()?;
        let code = hex::decode(answer["runtimeBytecode"]["onchainBytecode"].as_str()?).ok()?;
        if keccak256(code) != code_hash {
            return None;
        }
        let matched = match answer["runtimeMatch"].as_str()? {
            "exact_match" => SourceMatch::Exact,
            "match" => SourceMatch::Partial,
            _ => return None,
        };
        let text = |field: &str| {
            answer["compilation"][field]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        Some(Self {
            code_hash,
            matched,
            name: text("name"),
            language: text("language"),
            compiler: text("compilerVersion"),
            abi: answer["abi"].clone(),
            storage_layout: Some(&answer["storageLayout"])
                .filter(|layout| layout.is_object())
                .cloned(),
            files: answer["sources"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(path, file)| {
                    Some((path.clone(), file["content"].as_str()?.to_owned()))
                })
                .collect(),
        })
    }
}
