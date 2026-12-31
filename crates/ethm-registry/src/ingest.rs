//! From Sourcify's export to layouts.
//!
//! Sourcify publishes its database once a day as Parquet files, one folder
//! for each table, see
//! <https://docs.sourcify.dev/docs/repository/download-dataset/>. The seven
//! tables that lead from a match to the code it is for and to the compiler's
//! layout are joined here by their ids. Only the columns that are used are
//! read.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use alloy_primitives::B256;
use ethm_state::{Source, SourceMatch};
use parquet::{
    file::reader::{FileReader, SerializedFileReader},
    record::Field,
    schema::types::Type,
};
use serde_json::Value;

use crate::{
    solc::{SolcError, from_source},
    tree::{LocalTree, RegistryError},
};

/// Why an import stopped.
#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// A file or a folder of the export cannot be read.
    #[error("{at}: {problem}")]
    Read {
        /// Which.
        at: PathBuf,
        /// Why not.
        problem: String,
    },
    /// The registry cannot be written, or what is there is damaged.
    #[error(transparent)]
    Registry(#[from] RegistryError),
}

/// What an import found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ingested {
    /// Layouts of source that matches its code exactly.
    pub exact: u64,
    /// Layouts of source that matches in all but the metadata.
    pub partial: u64,
    /// Of both, how many the tree did not have like this before.
    pub changed: u64,
    /// Contracts with no layout to keep, by the reason.
    pub skipped: BTreeMap<String, u64>,
    /// The code hashes for which there is more than one layout, each with the
    /// entries on which they do not agree.
    pub twins: BTreeMap<B256, BTreeSet<String>>,
}

impl Ingested {
    fn skip(&mut self, why: impl ToString) {
        *self.skipped.entry(why.to_string()).or_default() += 1;
    }

    fn keep(&mut self, source: &Source, tree: &LocalTree) -> Result<(), RegistryError> {
        let converted = match from_source(source) {
            Ok(converted) => converted,
            Err(error) => {
                self.skip(match error {
                    // Each of these has the contract's own text in it.
                    SolcError::Type(_) => "a type this build does not know".into(),
                    SolcError::Layout(_) => "not a layout EIP-8317 can hold".into(),
                    SolcError::None => error.to_string(),
                });
                return Ok(());
            }
        };
        let added = tree.add(&converted)?;
        match source.matched {
            SourceMatch::Exact => self.exact += 1,
            SourceMatch::Partial => self.partial += 1,
        }
        self.changed += u64::from(added.changed);
        // A layout that came later can have settled it.
        match added.twins {
            Some(entries) => self.twins.insert(source.code_hash, entries),
            None => self.twins.remove(&source.code_hash),
        };
        Ok(())
    }
}

/// Puts the layout of every contract in a folder of Sourcify's answers,
/// `<code hash>.json` each, into a tree.
pub fn ingest_answers(dir: &Path, tree: &LocalTree) -> Result<Ingested, IngestError> {
    let mut done = Ingested::default();
    for file in files(dir, "json")? {
        let bytes = fs::read(&file).map_err(|error| unread(&file, error))?;
        let hash = file
            .file_stem()
            .and_then(|name| name.to_str()?.parse().ok());
        match hash.and_then(|hash| Source::read(&bytes, hash)) {
            Some(source) => done.keep(&source, tree)?,
            None => done.skip("the answer is not for the code it is filed under"),
        }
    }
    Ok(done)
}

/// The code hashes a compilation is of, and whether one matches exactly.
type Codes = BTreeMap<B256, bool>;

/// Puts the layout of every contract in an export into a tree. `dir` has the
/// export's folders, each with any number of its files. A row whose other
/// half is in a file that is not there is counted and left out.
pub fn ingest_export(dir: &Path, tree: &LocalTree) -> Result<Ingested, IngestError> {
    let mut done = Ingested::default();
    // Each table is read for the ids the one before it asked for, so only
    // what leads somewhere stays in memory.
    let mut matched: HashMap<i64, SourceMatch> = HashMap::new();
    rows(
        dir,
        "sourcify_matches",
        &["verified_contract_id", "runtime_match"],
        |row| {
            let how = match text(&row[1]) {
                "perfect" => SourceMatch::Exact,
                "partial" => SourceMatch::Partial,
                _ => return Ok(()),
            };
            if let Field::Long(id) = row[0] {
                matched.insert(id, how);
            }
            Ok(())
        },
    )?;
    let mut deployments: HashMap<String, Vec<(String, SourceMatch)>> = HashMap::new();
    rows(
        dir,
        "verified_contracts",
        &["id", "deployment_id", "compilation_id"],
        |row| {
            if let Field::Long(id) = row[0]
                && let Some(how) = matched.get(&id)
            {
                let of = deployments.entry(text(&row[1]).into()).or_default();
                of.push((text(&row[2]).into(), *how));
            }
            Ok(())
        },
    )?;
    let mut contracts: HashMap<String, Vec<(String, SourceMatch)>> = HashMap::new();
    rows(dir, "contract_deployments", &["id", "contract_id"], |row| {
        if let Some(of) = deployments.remove(text(&row[0])) {
            contracts
                .entry(text(&row[1]).into())
                .or_default()
                .extend(of);
        }
        Ok(())
    })?;
    // The export names code by its SHA-256.
    let mut codes: HashMap<Vec<u8>, Vec<(String, SourceMatch)>> = HashMap::new();
    rows(dir, "contracts", &["id", "runtime_code_hash"], |row| {
        if let Some(of) = contracts.remove(text(&row[0])) {
            codes.entry(bytes(&row[1]).into()).or_default().extend(of);
        }
        Ok(())
    })?;
    let mut compilations: HashMap<String, Codes> = HashMap::new();
    rows(dir, "code", &["code_hash", "code_hash_keccak"], |row| {
        if let Ok(hash) = B256::try_from(bytes(&row[1]))
            && let Some(of) = codes.remove(bytes(&row[0]))
        {
            for (compilation, how) in of {
                // Two deployments of one code can match differently, and the
                // better match holds for the code.
                let codes = compilations.entry(compilation).or_default();
                *codes.entry(hash).or_default() |= how == SourceMatch::Exact;
            }
        }
        Ok(())
    })?;
    let lost = deployments.len() + contracts.len() + codes.len();
    if lost > 0 {
        done.skipped.insert(
            "the row it refers to is not in the files".into(),
            lost as u64,
        );
    }
    drop((matched, deployments, contracts, codes));

    // A type a contract defines is only told by its source, and the rest
    // need none.
    let mut waiting: HashMap<String, Source> = HashMap::new();
    let found =
        |mut source: Source, codes: Codes, done: &mut Ingested| -> Result<(), IngestError> {
            for (code_hash, exact) in codes {
                source.code_hash = code_hash;
                source.matched = if exact {
                    SourceMatch::Exact
                } else {
                    SourceMatch::Partial
                };
                done.keep(&source, tree)?;
            }
            Ok(())
        };
    let mut later: HashMap<String, Codes> = HashMap::new();
    rows(
        dir,
        "compiled_contracts",
        &["id", "version", "language", "name", "compilation_artifacts"],
        |row| {
            let id = text(&row[0]);
            let Some(codes) = compilations.remove(id) else {
                return Ok(());
            };
            let mut artifacts: Value = serde_json::from_str(text(&row[4])).unwrap_or_default();
            let source = Source {
                code_hash: B256::ZERO,
                matched: SourceMatch::Partial,
                name: text(&row[3]).into(),
                language: match text(&row[2]) {
                    "solidity" => "Solidity".into(),
                    other => other.into(),
                },
                compiler: text(&row[1]).into(),
                abi: Value::Null,
                storage_layout: Some(artifacts["storageLayout"].take())
                    .filter(|layout| layout.is_object()),
                files: BTreeMap::new(),
            };
            if source.storage_layout.as_ref().is_some_and(defines_types) {
                waiting.insert(id.into(), source);
                later.insert(id.into(), codes);
                return Ok(());
            }
            found(source, codes, &mut done)
        },
    )?;
    for _ in compilations.keys() {
        done.skip("its compilation is not in the files");
    }

    let mut paths: HashMap<Vec<u8>, Vec<(String, String)>> = HashMap::new();
    let mut whole: HashSet<String> = HashSet::new();
    if !waiting.is_empty() {
        rows(
            dir,
            "compiled_contracts_sources",
            &["compilation_id", "source_hash", "path"],
            |row| {
                let id = text(&row[0]);
                if waiting.contains_key(id) {
                    whole.insert(id.into());
                    let of = paths.entry(bytes(&row[1]).into()).or_default();
                    of.push((id.into(), text(&row[2]).into()));
                }
                Ok(())
            },
        )?;
        rows(dir, "sources", &["source_hash", "content"], |row| {
            for (id, path) in paths.remove(bytes(&row[0])).unwrap_or_default() {
                if let Some(source) = waiting.get_mut(&id) {
                    source.files.insert(path, text(&row[1]).into());
                }
            }
            Ok(())
        })?;
    }
    for (id, _) in paths.into_values().flatten() {
        whole.remove(&id);
    }
    for (id, codes) in later {
        match waiting.remove(&id) {
            Some(source) if whole.contains(&id) => found(source, codes, &mut done)?,
            _ => done.skip("it defines a type, and its source is not in the files"),
        }
    }
    Ok(done)
}

/// Whether a layout has a type only its source tells the size of.
fn defines_types(layout: &Value) -> bool {
    layout["types"]
        .as_object()
        .is_some_and(|types| types.keys().any(|id| id.contains("t_userDefinedValueType")))
}

fn unread(at: &Path, problem: impl ToString) -> IngestError {
    IngestError::Read {
        at: at.into(),
        problem: problem.to_string(),
    }
}

/// The files of a folder with this ending, in order.
fn files(dir: &Path, ending: &str) -> Result<Vec<PathBuf>, IngestError> {
    let mut files = fs::read_dir(dir)
        .and_then(|entries| {
            entries
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|error| unread(dir, error))?;
    files.retain(|file| file.extension().is_some_and(|found| found == ending));
    files.sort();
    if files.is_empty() {
        return Err(unread(dir, format!("there is no .{ending} file in it")));
    }
    Ok(files)
}

/// Gives every row of a table to `each`, with the columns asked for in that
/// order.
fn rows(
    dir: &Path,
    table: &str,
    columns: &[&str],
    mut each: impl FnMut(&[Field]) -> Result<(), IngestError>,
) -> Result<(), IngestError> {
    for file in files(&dir.join(table), "parquet")? {
        let failed = |error: parquet::errors::ParquetError| unread(&file, error);
        let open = fs::File::open(&file).map_err(|error| unread(&file, error))?;
        let reader = SerializedFileReader::new(open).map_err(failed)?;
        let all = reader.metadata().file_metadata().schema();
        let mut wanted = Vec::new();
        for column in columns {
            let found = all
                .get_fields()
                .iter()
                .find(|field| field.name() == *column);
            wanted.push(
                found
                    .ok_or_else(|| unread(&file, format!("it has no column {column}")))?
                    .clone(),
            );
        }
        let wanted = Type::group_type_builder(all.name())
            .with_fields(wanted)
            .build()
            .map_err(failed)?;
        for row in reader.get_row_iter(Some(wanted)).map_err(failed)? {
            let mut row: HashMap<String, Field> =
                row.map_err(failed)?.into_columns().into_iter().collect();
            let row: Vec<Field> = columns
                .iter()
                .map(|column| row.remove(*column).unwrap_or(Field::Null))
                .collect();
            each(&row)?;
        }
    }
    Ok(())
}

fn text(field: &Field) -> &str {
    match field {
        Field::Str(text) => text,
        Field::Bytes(bytes) => bytes.as_utf8().unwrap_or_default(),
        _ => "",
    }
}

fn bytes(field: &Field) -> &[u8] {
    match field {
        Field::Bytes(bytes) => bytes.data(),
        _ => &[],
    }
}
