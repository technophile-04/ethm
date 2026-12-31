//! Names that rules or a user's own files give to addresses.

use std::{collections::BTreeMap, fs, path::Path};

use alloy_primitives::Address;
use serde::Deserialize;

use super::{NameProvider, Resolution, Resolved, ResolvedBy};
use crate::{ProviderError, answers::BlockRef};

/// The version of the format.
const VERSION: u32 = 1;

/// The labels that come with `ethm`, by chain id.
const BUILT_IN: [(u64, &str); 6] = [
    (1, include_str!("../../labels/mainnet.json")),
    (10, include_str!("../../labels/optimism.json")),
    (8453, include_str!("../../labels/base.json")),
    (42161, include_str!("../../labels/arbitrum.json")),
    (560_048, include_str!("../../labels/hoodi.json")),
    (11_155_111, include_str!("../../labels/sepolia.json")),
];

/// A name for an address.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Label {
    /// The name.
    pub name: String,
    /// The address on this chain.
    pub address: Address,
    /// What is there.
    pub kind: LabelKind,
}

/// What a label is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LabelKind {
    /// A token that an account can hold.
    Token,
    /// Another contract, or an account.
    Contract,
}

/// A file of labels that cannot be used.
#[derive(Debug, thiserror::Error)]
#[error("the labels in {file} cannot be used: {problem}")]
pub struct LabelsError {
    file: String,
    problem: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    chain_id: u64,
    labels: Vec<Label>,
}

/// The labels of one chain.
///
/// A name that two files have is the user's, then the one that comes with
/// `ethm`, then the project's. A project can be somebody else's, and must not
/// say what `USDC` is, or `usdc`.
#[derive(Clone, Debug, Default)]
pub struct Labels(Vec<Label>);

impl Labels {
    /// The labels of a chain: those of the file `own`, when it is there, those
    /// that come with `ethm`, and what the scripts of the Foundry project in
    /// `project` deployed.
    pub fn open(
        chain_id: u64,
        own: Option<&Path>,
        project: Option<&Path>,
    ) -> Result<Self, LabelsError> {
        let own = match own {
            Some(file) if file.exists() => {
                let name = file.display().to_string();
                let text = fs::read_to_string(file).map_err(|error| LabelsError {
                    file: name.clone(),
                    problem: error.to_string(),
                })?;
                read(&name, chain_id, &text)?
            }
            _ => Vec::new(),
        };
        let built_in = match BUILT_IN.iter().find(|(id, _)| *id == chain_id) {
            Some((_, text)) => read("the built-in file", chain_id, text)?,
            None => Vec::new(),
        };
        let project = project.map(|project| deployed(&project.join("broadcast"), chain_id));
        let mut labels: Vec<Label> = Vec::new();
        for mut later in [own, built_in, project.unwrap_or_default()] {
            later.retain(|label| {
                let is_same = |known: &Label| known.name.eq_ignore_ascii_case(&label.name);
                !labels.iter().any(is_same)
            });
            labels.extend(later);
        }
        Ok(Self(labels))
    }

    /// The tokens among them.
    pub fn tokens(&self) -> impl Iterator<Item = &Label> {
        self.0.iter().filter(|label| label.kind == LabelKind::Token)
    }

    /// The label with this name. How it is written matters only when two
    /// names differ in nothing else.
    fn named(&self, name: &str) -> Option<&Label> {
        let exact = self.0.iter().find(|label| label.name == name);
        exact.or_else(|| {
            let mut like = self
                .0
                .iter()
                .filter(|it| it.name.eq_ignore_ascii_case(name));
            let first = like.next()?;
            like.all(|other| other.address == first.address)
                .then_some(first)
        })
    }
}

impl NameProvider for Labels {
    fn name(&self) -> &str {
        "the labels"
    }

    fn resolve(&self, name: &str, _: BlockRef) -> Result<Resolution, ProviderError> {
        Ok(match self.named(name) {
            Some(label) => Resolution::Found(Resolved {
                name: label.name.clone(),
                address: label.address,
                by: ResolvedBy::Label,
            }),
            None => Resolution::Nothing("no label of this chain is called that"),
        })
    }

    fn reverse(
        &self,
        addresses: &[Address],
        _: BlockRef,
    ) -> Result<Vec<Option<String>>, ProviderError> {
        let name = |address: &Address| {
            let label = self.0.iter().find(|label| label.address == *address)?;
            Some(label.name.clone())
        };
        Ok(addresses.iter().map(name).collect())
    }
}

/// Reads a file of labels. One that can be taken for another way to name an
/// address is refused.
fn read(file: &str, chain_id: u64, text: &str) -> Result<Vec<Label>, LabelsError> {
    let failed = |problem: String| LabelsError {
        file: file.into(),
        problem,
    };
    let read: File = serde_json::from_str(text).map_err(|error| failed(error.to_string()))?;
    if read.version != VERSION {
        return Err(failed(format!(
            "it is version {}, and this is version {VERSION}",
            read.version
        )));
    }
    if read.chain_id != chain_id {
        return Err(failed(format!(
            "it is for chain {}, and this is chain {chain_id}",
            read.chain_id
        )));
    }
    for label in &read.labels {
        if !is_name(&label.name) {
            return Err(failed(format!(
                "{:?} is no name for a label, which is letters, digits, - and _",
                label.name
            )));
        }
    }
    Ok(read.labels)
}

/// A dot makes an ENS name, `0x` an address and `@` a handle.
fn is_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|it| it.is_ascii_alphanumeric() || it == b'-' || it == b'_')
}

#[derive(Deserialize)]
struct Run {
    transactions: Vec<Sent>,
    #[serde(default)]
    timestamp: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sent {
    transaction_type: String,
    contract_name: Option<String>,
    contract_address: Option<Address>,
}

/// The contracts that the last run of each script made on a chain. The newest
/// one has the name.
fn deployed(broadcast: &Path, chain_id: u64) -> Vec<Label> {
    let mut runs: Vec<Run> = fs::read_dir(broadcast)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|script| {
            let run = script.path().join(format!("{chain_id}/run-latest.json"));
            serde_json::from_slice(&fs::read(run).ok()?).ok()
        })
        .collect();
    // Foundry wrote seconds before it wrote milliseconds.
    let time = |run: &Run| match run.timestamp {
        seconds @ 0..100_000_000_000 => seconds * 1000,
        milliseconds => milliseconds,
    };
    runs.sort_by_key(time);
    let mut newest: BTreeMap<String, Address> = BTreeMap::new();
    for sent in runs.into_iter().flat_map(|run| run.transactions) {
        if matches!(sent.transaction_type.as_str(), "CREATE" | "CREATE2")
            && let (Some(name), Some(address)) = (sent.contract_name, sent.contract_address)
            && is_name(&name)
        {
            newest.insert(name, address);
        }
    }
    let label = |(name, address)| Label {
        name,
        address,
        kind: LabelKind::Contract,
    };
    newest.into_iter().map(label).collect()
}
