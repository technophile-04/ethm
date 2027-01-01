//! `source`: what code is that?
//!
//! Both paths give the same parts of a source here. What they say differently
//! is whose code runs: a node says so on the told path, and a header does on
//! the proven one. The source of it is somebody's claim on both, and is used
//! only when it is for code with the same bytes.

mod functions;

use std::collections::BTreeMap;

use alloy_primitives::{Address, B256};
use ethm_registry::from_source;
use ethm_state::Source;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    answer::{Answer, CodeCard, Data, Party, ProxyCard, SourceCard},
    badge::NameWord,
    engine::{Command, QueryError},
    target::Target,
    writes,
};

/// The most files with other text than was compiled that are named.
const NAMED: usize = 3;

/// A part of a source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceWant {
    /// The paths of the files and their sizes.
    Files,
    /// One file, by its path or the end of it.
    File(String),
    /// Every function with this name.
    Function(String),
    /// The ABI.
    Abi,
    /// The storage layout as an EIP-8317 file.
    Layout,
    /// Every file with its text.
    Whole,
}

/// A part of a source, as its author wrote it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourcePart {
    /// Paths and sizes in bytes.
    Files(Vec<(String, usize)>),
    /// One file.
    File {
        /// Its path.
        path: String,
        /// Its text.
        text: String,
    },
    /// The functions with one name: those with a body first.
    Functions {
        /// The name.
        name: String,
        /// Where they are.
        found: Vec<SourceLines>,
    },
    /// The ABI, as JSON.
    Abi(Value),
    /// The storage layout, as an EIP-8317 file.
    Layout(Value),
    /// The text of every file, by its path.
    Whole(BTreeMap<String, String>),
}

/// Some lines of a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLines {
    /// The file.
    pub path: String,
    /// The first line, counted from one.
    pub first: usize,
    /// The whole lines.
    pub text: String,
    /// Whether it is more than declared there.
    pub has_body: bool,
}

/// The source of the code that a contract runs, by what a node says it runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceFound {
    /// The contract.
    pub account: Party,
    /// The code at its address.
    pub code: CodeCard,
    /// Whose code it runs in place of that.
    pub proxy: Option<ProxyCard>,
    /// Where the source is from.
    pub source: SourceCard,
    /// The part that was asked for.
    pub part: SourcePart,
}

/// A source, whoever had it.
pub(crate) struct Sourced<'a> {
    /// The name of the contract in it.
    pub(crate) name: &'a str,
    pub(crate) files: &'a BTreeMap<String, String>,
    pub(crate) abi: &'a dyn Fn() -> Value,
    /// The layout that the compiler gave, when there is one.
    pub(crate) layout: &'a dyn Fn() -> Option<Source>,
}

impl SourcePart {
    pub(crate) fn of(source: &Sourced<'_>, want: &SourceWant) -> Result<Self, QueryError> {
        let files = source.files;
        Ok(match want {
            SourceWant::Abi => Self::Abi((source.abi)()),
            SourceWant::Layout => {
                let given = (source.layout)().ok_or_else(|| {
                    QueryError::NoSource("the source has no storage layout".into())
                })?;
                let converted =
                    from_source(&given).map_err(|error| QueryError::NoSource(error.to_string()))?;
                Self::Layout(serde_json::from_slice(&converted.file).unwrap_or_default())
            }
            _ if files.is_empty() => {
                return Err(QueryError::NoSource(format!(
                    "nobody has the files that {} was compiled from, and only its ABI is known: --abi",
                    source.name
                )));
            }
            SourceWant::Files => {
                let size = |(path, text): (&String, &String)| (path.clone(), text.len());
                Self::Files(files.iter().map(size).collect())
            }
            SourceWant::Whole => Self::Whole(files.clone()),
            SourceWant::File(wanted) => {
                let (path, text) = file(files, wanted)?;
                Self::File {
                    path: path.clone(),
                    text: text.clone(),
                }
            }
            SourceWant::Function(name) => {
                let is_name = |it: u8| it.is_ascii_alphanumeric() || it == b'_' || it == b'$';
                if name.is_empty() || !name.bytes().all(is_name) {
                    return Err(QueryError::Usage(format!(
                        "{name} is no name of a function: give it without its arguments, and all that are called so are shown"
                    )));
                }
                let found = functions::called(files, source.name, name);
                if found.is_empty() {
                    return Err(QueryError::NoSource(format!(
                        "no function is called {name} in the source of {}: --abi lists those that it has",
                        source.name
                    )));
                }
                Self::Functions {
                    name: name.clone(),
                    found,
                }
            }
        })
    }
}

/// What to say of the files that are not as they were compiled.
fn left_out(changed: &[String]) -> Option<String> {
    let named = &changed[..changed.len().min(NAMED)];
    let more = match changed.len() - named.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    (!changed.is_empty()).then(|| {
        format!(
            "not the text that was compiled any more, so it is left out: {}{more}",
            named.join(", ")
        )
    })
}

/// The file with this path. The end of it is enough when only one file has it.
fn file<'a>(
    files: &'a BTreeMap<String, String>,
    wanted: &str,
) -> Result<(&'a String, &'a String), QueryError> {
    if let Some(exact) = files.get_key_value(wanted) {
        return Ok(exact);
    }
    let ends = |path: &str| {
        let before = path.strip_suffix(wanted);
        before.is_some_and(|before| before.ends_with('/'))
    };
    let mut matching = files.iter().filter(|(path, _)| ends(path));
    match (matching.next(), matching.next()) {
        (Some(one), None) => Ok(one),
        (None, _) => Err(QueryError::NoSource(format!(
            "the source has no file {wanted}"
        ))),
        (Some((one, _)), Some((other, _))) => Err(QueryError::Usage(format!(
            "{wanted} can be {one} or {other}, give more of the path"
        ))),
    }
}

impl SourceFound {
    /// The words for its names.
    fn names(&self) -> Vec<Option<NameWord>> {
        vec![
            NameWord::of(self.source.origin),
            NameWord::of_party(&self.account),
        ]
    }
}

impl Command<'_> {
    pub(crate) fn source(mut self, target: &str, want: &SourceWant) -> Result<Answer, QueryError> {
        let target = Target::read(target).map_err(QueryError::Usage)?;
        let resolved = self.account(&target)?;
        let address = resolved.address;
        let head = self.pin()?;
        self.sources = Some(BTreeMap::new());
        self.settle(&[address])?;
        let contract = self.contract(address).ok_or_else(|| {
            let delegate = self.wallets.get(&address).copied().flatten();
            QueryError::NoSource(match delegate {
                Some(to) => {
                    format!("{address} is a wallet and runs the code of {to}: ask for that")
                }
                None => format!(
                    "{address} has no code at block {}, so it has no source",
                    head.number
                ),
            })
        })?;
        let (holder, code) = match (&contract.running, contract.beacon) {
            (Some(running), _) => (running.address, running.code.as_ref()),
            (None, Some(beacon)) => {
                return Err(QueryError::NoSource(format!(
                    "{address} is a beacon proxy, and its beacon {beacon} names no code"
                )));
            }
            (None, None) => (address, Some(&contract.code)),
        };
        let code = code.cloned().ok_or_else(|| {
            QueryError::NoSource(format!(
                "{address} is a proxy for {holder}, and there is no code"
            ))
        })?;
        let described = self.described(holder, code.hash)?.ok_or_else(|| {
            QueryError::NoSource(format!(
                "nobody has the source of {holder}, whose code hash is {}",
                code.hash
            ))
        })?;
        let left_out = left_out(&described.changed);
        if *want != SourceWant::Abi
            && let Some(left_out) = &left_out
        {
            self.note(left_out);
        }
        let card = SourceCard::from(&described);
        let layout = match (&described.storage_layout, want) {
            (Some(layout), SourceWant::Layout) => writes::compiled(&card, layout, code.hash),
            (None, SourceWant::Layout) => self.verified(holder, code.hash).map_err(|()| {
                QueryError::NoSource(format!(
                    "the repository that has the storage layout of {} gave no answer",
                    described.name
                ))
            })?,
            _ => None,
        };
        let sourced = Sourced {
            name: &described.name,
            files: &described.files,
            abi: &|| serde_json::to_value(&described.abi).unwrap_or_default(),
            layout: &|| layout.clone(),
        };
        let part = SourcePart::of(&sourced, want).map_err(|error| match (error, left_out) {
            // It can be in the file that is not shown.
            (QueryError::NoSource(why), Some(left_out)) => {
                QueryError::NoSource(format!("{why} ({left_out})"))
            }
            (error, _) => error,
        })?;
        let found = SourceFound {
            account: self.party(address),
            code: contract.code.clone(),
            proxy: self.proxy_card(&contract),
            source: card,
            part,
        };
        let names = found.names();
        Ok(self.finish(Data::Source(Box::new(found)), names))
    }

    /// The compiler's own words on code with this hash, by the repository that
    /// has storage layouts.
    fn verified(&self, holder: Address, code_hash: B256) -> Result<Option<Source>, ()> {
        let Some(web) = self.engine.web.as_deref() else {
            return Ok(None);
        };
        writes::verified(web, self.engine.chain.chain_id, holder, code_hash)
    }
}
