//! Sourcify: a public repository of source and its signature database. Neither
//! wants a key.

use std::{collections::BTreeMap, sync::Arc};

use alloy_json_abi::JsonAbi;
use alloy_primitives::{Address, Bytes, keccak256};
use serde::Deserialize;

use super::{AbiProvider, Code, Described, NameOrigin, Selector};
use crate::{
    ProviderError,
    failure::unreadable,
    web::{Fetch, FetchFrom, LiveWeb, Web},
};

const REPOSITORY: &str = "https://sourcify.dev/server/v2/contract";
const SIGNATURES: &str = "https://api.4byte.sourcify.dev/signature-database/v1/lookup";
/// What is wanted of a contract. The bytecode says which code it is of.
const FIELDS: &str = "abi,proxyResolution,compilation,sources,runtimeBytecode.onchainBytecode";
/// The most selectors in one question. An event has 66 characters of a URL.
const TOGETHER: usize = 50;

/// The Sourcify server, version 2, and the signature database beside it.
pub struct Sourcify(Arc<dyn Web>);

impl Default for Sourcify {
    fn default() -> Self {
        Self::over(Arc::new(LiveWeb))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contract {
    runtime_match: Option<String>,
    abi: Option<JsonAbi>,
    compilation: Option<Compilation>,
    #[serde(default)]
    sources: Option<BTreeMap<String, File>>,
    proxy_resolution: Option<Proxy>,
    runtime_bytecode: Option<Bytecode>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Compilation {
    name: String,
    compiler: String,
    compiler_version: String,
}

#[derive(Deserialize)]
struct File {
    content: String,
}

#[derive(Deserialize)]
struct Proxy {
    #[serde(default)]
    implementations: Vec<Implementation>,
}

#[derive(Deserialize)]
struct Implementation {
    address: Address,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bytecode {
    onchain_bytecode: Bytes,
}

#[derive(Deserialize)]
struct Signatures {
    result: Kinds,
}

#[derive(Deserialize)]
struct Kinds {
    #[serde(default)]
    function: BTreeMap<String, Option<Vec<Signature>>>,
    #[serde(default)]
    event: BTreeMap<String, Option<Vec<Signature>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Signature {
    name: String,
    /// Whether some contract whose source is known has it. Anyone can add a
    /// signature that hashes to a selector and means nothing.
    #[serde(default)]
    has_verified_contract: bool,
}

impl Sourcify {
    /// The same, asked over `web`.
    pub fn over(web: Arc<dyn Web>) -> Self {
        Self(web)
    }

    fn get(&self, url: String) -> Result<Option<Vec<u8>>, ProviderError> {
        let (status, answer) = self.0.fetch(&Fetch {
            url,
            body: None,
            from: FetchFrom::Us,
        })?;
        match status {
            200 => Ok(Some(answer)),
            // A chain it does not know is no failure of it.
            400 | 404 => Ok(None),
            _ => Err(self.odd(format!("answered {status}"))),
        }
    }

    fn odd(&self, problem: String) -> ProviderError {
        ProviderError::Odd {
            provider: self.name().into(),
            problem,
        }
    }

    fn of(&self, selectors: &[Selector]) -> Result<BTreeMap<Selector, Vec<String>>, ProviderError> {
        let (mut functions, mut events) = (Vec::new(), Vec::new());
        for selector in selectors {
            match selector {
                Selector::Function(selector) => functions.push(selector.to_string()),
                Selector::Event(topic) => events.push(topic.to_string()),
            }
        }
        let list = |name: &str, all: Vec<String>| {
            (!all.is_empty()).then(|| format!("{name}={}", all.join(",")))
        };
        let query = [list("function", functions), list("event", events)];
        let query: Vec<String> = query.into_iter().flatten().collect();
        let Some(answer) = self.get(format!("{SIGNATURES}?{}", query.join("&")))? else {
            return Ok(BTreeMap::new());
        };
        let answer: Signatures =
            serde_json::from_slice(&answer).map_err(|error| self.odd(unreadable(&error)))?;
        let mut found = BTreeMap::new();
        for selector in selectors {
            let said = match selector {
                Selector::Function(it) => answer.result.function.get(&it.to_string()),
                Selector::Event(it) => answer.result.event.get(&it.to_string()),
            };
            let mut said: Vec<&Signature> = said.into_iter().flatten().flatten().collect();
            said.retain(|it| selector.is_of(&it.name));
            said.sort_by_key(|it| !it.has_verified_contract);
            if !said.is_empty() {
                found.insert(*selector, said.iter().map(|it| it.name.clone()).collect());
            }
        }
        Ok(found)
    }
}

impl AbiProvider for Sourcify {
    fn name(&self) -> &str {
        "Sourcify"
    }

    fn contract(
        &self,
        chain_id: u64,
        address: Address,
        code: &Code,
    ) -> Result<Option<Described>, ProviderError> {
        let url = format!("{REPOSITORY}/{chain_id}/{address}?fields={FIELDS}");
        let Some(answer) = self.get(url)? else {
            return Ok(None);
        };
        let answer: Contract =
            serde_json::from_slice(&answer).map_err(|error| self.odd(unreadable(&error)))?;
        let origin = match answer.runtime_match.as_deref() {
            Some("exact_match") => NameOrigin::Exact,
            Some("match") => NameOrigin::PartialAbi,
            _ => return Ok(None),
        };
        // An address can hold other code by now, and on a fork it can be
        // somebody else's.
        let is_it = |it: Bytecode| keccak256(&it.onchain_bytecode) == code.hash();
        let (true, Some(abi)) = (answer.runtime_bytecode.is_some_and(is_it), answer.abi) else {
            return Ok(None);
        };
        let compiled = answer.compilation.unwrap_or_default();
        let sources = answer.sources.into_iter().flatten();
        let proxied = answer.proxy_resolution.into_iter();
        Ok(Some(Described {
            origin,
            name: compiled.name,
            abi,
            compiler: format!("{} {}", compiled.compiler, compiled.compiler_version)
                .trim()
                .into(),
            files: sources.map(|(path, file)| (path, file.content)).collect(),
            changed: Vec::new(),
            storage_layout: None,
            implementations: proxied
                .flat_map(|it| it.implementations)
                .map(|it| it.address)
                .collect(),
        }))
    }

    fn signatures(
        &self,
        selectors: &[Selector],
    ) -> Result<BTreeMap<Selector, Vec<String>>, ProviderError> {
        let mut found = BTreeMap::new();
        for some in selectors.chunks(TOGETHER) {
            found.extend(self.of(some)?);
        }
        Ok(found)
    }
}
