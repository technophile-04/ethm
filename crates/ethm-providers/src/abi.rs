//! What code is called inside: the seam to ABIs and signatures, and the order
//! in which they are looked for.

mod given;
mod local;
mod sourcify;

use std::collections::BTreeMap;

use alloy_json_abi::JsonAbi;
use alloy_primitives::{Address, B256, Bytes, FixedBytes, keccak256};
use serde::{Deserialize, Serialize};

pub use given::{GivenAbi, GivenAbiError};
pub use local::LocalArtifacts;
pub use sourcify::Sourcify;

use crate::{ProviderError, cache::ToldCache};

/// Where a name came from. It is a claim about names alone and earns no
/// grade, see ADR 0015.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NameOrigin {
    /// A file the user gave for it.
    GivenAbi,
    /// A build artifact on this machine with the same deployed bytecode.
    LocalAbi,
    /// Source that compiles to exactly this code.
    Exact,
    /// Source that matches all but its metadata. The names may be those of
    /// another version.
    PartialAbi,
    /// A signature database matched the selector. Others may match it too.
    #[serde(rename = "4byte")]
    FourByte,
    /// The rules or a user's own files give the address this name.
    Label,
}

impl NameOrigin {
    /// The word on a Trust Badge. Exact source has none.
    pub fn word(self) -> Option<&'static str> {
        match self {
            Self::Exact => None,
            Self::GivenAbi => Some("given abi"),
            Self::LocalAbi => Some("local abi"),
            Self::PartialAbi => Some("partial abi"),
            Self::FourByte => Some("4byte"),
            Self::Label => Some("label"),
        }
    }
}

/// Code with its hash, which is always the hash of these bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Code {
    bytes: Bytes,
    hash: B256,
}

impl Code {
    /// The code in these bytes.
    pub fn new(bytes: Bytes) -> Self {
        let hash = keccak256(&bytes);
        Self { bytes, hash }
    }

    /// The bytes.
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// Their hash.
    pub fn hash(&self) -> B256 {
        self.hash
    }
}

/// What somebody says of a piece of code.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Described {
    /// Where the names came from.
    pub origin: NameOrigin,
    /// The contract's name in its source. Empty when nobody says.
    pub name: String,
    /// Its functions, events and errors.
    pub abi: JsonAbi,
    /// The language and the version of the compiler.
    #[serde(default)]
    pub compiler: String,
    /// The source by path.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    /// What the repository says the contract at this address forwards to.
    /// Which code a proxy runs at a block is for the chain to say, and this
    /// can be out of date. The rest is about the code, and this is about one
    /// deployment of it. So it is never kept, and it is empty when the rest
    /// comes from what was.
    #[serde(skip)]
    pub implementations: Vec<Address>,
}

/// The first bytes of a call or a revert, or the first topic of a log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Selector {
    /// Of a function, or of an error. They are made the same way.
    Function(FixedBytes<4>),
    /// Of an event.
    Event(B256),
}

impl Selector {
    /// Whether a signature hashes to it.
    fn is_of(self, signature: &str) -> bool {
        let hash = keccak256(signature);
        match self {
            Self::Function(selector) => hash[..4] == selector[..],
            Self::Event(topic) => hash == topic,
        }
    }
}

/// ABIs and source for code, and signatures for selectors.
pub trait AbiProvider: Send + Sync {
    /// Who that is.
    fn name(&self) -> &str;

    /// What is known of the code that runs at `address`. None is for a
    /// provider that has nothing, or that has it of other code.
    fn contract(
        &self,
        chain_id: u64,
        address: Address,
        code: &Code,
    ) -> Result<Option<Described>, ProviderError>;

    /// The signatures that each selector may be of, the likeliest first. Each
    /// one hashes to its selector, and several can.
    fn signatures(
        &self,
        _selectors: &[Selector],
    ) -> Result<BTreeMap<Selector, Vec<String>>, ProviderError> {
        Ok(BTreeMap::new())
    }
}

/// What a lookup came to. A provider that did not answer takes nothing away
/// but what it knows.
#[derive(Clone, Debug, PartialEq)]
pub struct Looked<T> {
    /// What was found.
    pub found: T,
    /// Who did not answer.
    pub silent: Vec<ProviderError>,
}

/// Every provider of ABIs, asked in one order: the file that was given, the
/// artifacts on this machine, then the repositories, where an exact match goes
/// before a partial one. The first that is found wins. A selector that no ABI
/// has goes to their signature databases.
pub struct AbiLookup {
    given: Option<GivenAbi>,
    local: Option<LocalArtifacts>,
    repositories: Vec<Box<dyn AbiProvider>>,
    cache: Option<ToldCache>,
}

impl AbiLookup {
    /// Looks in these. What a repository says of code is kept in `cache`.
    pub fn new(
        given: Option<GivenAbi>,
        local: Option<LocalArtifacts>,
        repositories: Vec<Box<dyn AbiProvider>>,
        cache: Option<ToldCache>,
    ) -> Self {
        Self {
            given,
            local,
            repositories,
            cache,
        }
    }

    /// What the code at an address is.
    pub fn contract(
        &self,
        chain_id: u64,
        address: Address,
        code: &Code,
    ) -> Looked<Option<Described>> {
        let mut silent = Vec::new();
        let mut ask = |provider: &dyn AbiProvider| {
            let said = provider.contract(chain_id, address, code);
            said.unwrap_or_else(|error| {
                silent.push(error);
                None
            })
        };
        let given = self.given.as_ref().and_then(|given| ask(given));
        let mut found = given.or_else(|| self.local.as_ref().and_then(|local| ask(local)));
        if found.is_none() {
            let kept = self.cache.as_ref().and_then(|it| it.of_code(code.hash()));
            if kept
                .as_ref()
                .is_some_and(|it| it.origin == NameOrigin::Exact)
            {
                return Looked {
                    found: kept,
                    silent,
                };
            }
            for repository in &self.repositories {
                let said = ask(&**repository);
                let is_exact = said
                    .as_ref()
                    .is_some_and(|it| it.origin == NameOrigin::Exact);
                if is_exact || found.is_none() {
                    found = said.or(found);
                }
                if is_exact {
                    break;
                }
            }
            // One that did not answer may have it better.
            if silent.is_empty()
                && let (Some(cache), Some(found)) = (&self.cache, &found)
            {
                cache.keep_of_code(code.hash(), found);
            }
            // Somebody can have given the exact source since, so a partial
            // match that was kept is only for when nobody says more.
            found = found.or(kept);
        }
        Looked { found, silent }
    }

    /// The signatures that selectors may be of.
    pub fn signatures(&self, selectors: &[Selector]) -> Looked<BTreeMap<Selector, Vec<String>>> {
        let mut looked = Looked {
            found: BTreeMap::new(),
            silent: Vec::new(),
        };
        for repository in &self.repositories {
            let has = |it: &&Selector| !looked.found.contains_key(*it);
            let open: Vec<Selector> = selectors.iter().filter(has).copied().collect();
            if open.is_empty() {
                break;
            }
            match repository.signatures(&open) {
                Ok(found) => looked.found.extend(found),
                Err(error) => looked.silent.push(error),
            }
        }
        looked
    }
}
