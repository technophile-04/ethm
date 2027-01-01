//! The source behind a build artifact.
//!
//! The compiler writes into the metadata of a contract which files it was made
//! of and what each one hashes to. A file is given only when it still has that
//! hash: one that was changed since the build says nothing of what runs.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
};

use alloy_primitives::{B256, keccak256};
use serde::Deserialize;
use serde_json::Value;

use super::{BUILD, Immutables, LARGEST};

/// What an artifact says of its own source.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Artifact {
    #[serde(default)]
    metadata: Value,
    #[serde(default)]
    raw_metadata: Option<String>,
    #[serde(default)]
    storage_layout: Option<Value>,
}

#[derive(Deserialize)]
struct Metadata {
    #[serde(flatten)]
    compiled: Compiled,
    sources: BTreeMap<String, Listed>,
}

/// What a contract was compiled with.
#[derive(Deserialize)]
pub(super) struct Compiled {
    compiler: Compiler,
    #[serde(default)]
    language: String,
}

impl Compiled {
    /// The language and the version.
    pub(super) fn words(&self) -> String {
        let Self { compiler, language } = self;
        format!("{language} {}", compiler.version).trim().into()
    }
}

#[derive(Deserialize)]
struct Compiler {
    version: String,
}

#[derive(Deserialize)]
struct Listed {
    keccak256: B256,
    /// It is there when the project asks the compiler for it.
    #[serde(default)]
    content: Option<String>,
}

/// The source of one contract as it was compiled.
#[derive(Default)]
pub(super) struct Built {
    pub(super) compiler: String,
    pub(super) files: BTreeMap<String, String>,
    /// The files that are not here as they were compiled.
    pub(super) changed: Vec<String>,
    pub(super) storage_layout: Option<Value>,
}

/// What the compiler was given and gave, for all contracts of a build.
pub(super) struct BuildInfo {
    metadata: Option<String>,
    storage_layout: Option<Value>,
    pub(super) immutables: Immutables,
    /// Every file it was given.
    texts: BTreeMap<String, String>,
    /// Those that the contract needs.
    needed: BTreeSet<String>,
    compiler: String,
}

/// The source of the contract that Foundry or Hardhat wrote this artifact of.
/// None when nothing says which files it was made of.
pub(super) fn source(project: &Path, artifact: &Path, name: &str) -> Option<Built> {
    let bytes = small(artifact, LARGEST)?;
    let own: Artifact = serde_json::from_slice(&bytes).ok()?;
    let in_artifact = own
        .raw_metadata
        .and_then(|it| serde_json::from_str(&it).ok())
        .or_else(|| serde_json::from_value(own.metadata).ok());
    let (metadata, texts, storage_layout): (Metadata, _, _) = match in_artifact {
        Some(metadata) => (metadata, BTreeMap::new(), own.storage_layout),
        None => {
            let mut build = BuildInfo::beside(artifact, &bytes, name)?;
            // Hardhat 3 asks for no metadata. Its own texts are what it gave
            // to the compiler, so there is nothing to hold them to.
            let Some(metadata) = build.metadata else {
                build.texts.retain(|path, _| build.needed.contains(path));
                return Some(Built {
                    compiler: build.compiler,
                    files: build.texts,
                    changed: Vec::new(),
                    storage_layout: build.storage_layout,
                });
            };
            let metadata = serde_json::from_str(&metadata).ok()?;
            (metadata, build.texts, build.storage_layout)
        }
    };
    let mut built = Built {
        compiler: metadata.compiled.words(),
        storage_layout,
        ..Built::default()
    };
    for (path, listed) in metadata.sources {
        let is_it = |text: &String| keccak256(text) == listed.keccak256;
        let given = [listed.content.as_ref(), texts.get(&path)];
        let given = given.into_iter().flatten().find(|it| is_it(it)).cloned();
        match given.or_else(|| in_project(project, &path).filter(is_it)) {
            Some(text) => _ = built.files.insert(path, text),
            None => built.changed.push(path),
        }
    }
    Some(built)
}

/// The text of a file of the project. A project can be somebody else's, so
/// nothing is followed out of its directory.
fn in_project(project: &Path, path: &str) -> Option<String> {
    let mut file = project.to_path_buf();
    for part in Path::new(path).components() {
        let Component::Normal(part) = part else {
            return None;
        };
        file.push(part);
        if fs::symlink_metadata(&file).ok()?.is_symlink() {
            return None;
        }
    }
    String::from_utf8(small(&file, LARGEST)?).ok()
}

/// The bytes of a file, unless it is a link or has more than `most`.
fn small(file: &Path, most: u64) -> Option<Vec<u8>> {
    let is_small = fs::symlink_metadata(file).is_ok_and(|it| it.is_file() && it.len() <= most);
    is_small.then(|| fs::read(file).ok())?
}

impl BuildInfo {
    /// The file of `build-info` behind an artifact of Hardhat. Version 2 names
    /// it in `<name>.dbg.json`, and version 3 in the artifact, with what the
    /// compiler gave in a file of its own.
    pub(super) fn beside(artifact: &Path, bytes: &[u8], name: &str) -> Option<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Own {
            source_name: String,
            #[serde(default)]
            input_source_name: Option<String>,
            #[serde(default)]
            build_info_id: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Beside {
            build_info: String,
        }
        let own: Own = serde_json::from_slice(bytes).ok()?;
        let (given, gave) = match own.build_info_id {
            Some(id) => (format!("{id}.json"), Some(format!("{id}.output.json"))),
            None => {
                let beside = small(&artifact.with_extension("dbg.json"), LARGEST)?;
                let beside: Beside = serde_json::from_slice(&beside).ok()?;
                (beside.build_info, None)
            }
        };
        let artifacts = artifact.ancestors().find(|it| it.ends_with("artifacts"))?;
        // The name alone, so that none is read outside of that directory.
        let read = |file: &str| {
            let file: PathBuf = artifacts
                .join("build-info")
                .join(Path::new(file).file_name()?);
            serde_json::from_slice::<Build>(&small(&file, BUILD)?).ok()
        };
        let mut build = read(&given)?;
        if let Some(gave) = gave {
            build.output = read(&gave)?.output;
        }
        let source = own.input_source_name.unwrap_or(own.source_name);
        let contract = build.output.contracts.get_mut(&source)?.remove(name)?;
        let compiler = format!("{} {}", build.input.language, build.solc_long_version);
        let needed = build.output.needed(&source);
        let texts = build.input.sources.into_iter();
        Some(Self {
            metadata: contract.metadata,
            storage_layout: contract.storage_layout,
            immutables: contract.evm.deployed_bytecode.immutable_references,
            texts: texts
                .filter_map(|(path, it)| Some((path, it.content?)))
                .collect(),
            needed,
            compiler: compiler.trim().into(),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Build {
    #[serde(default)]
    solc_long_version: String,
    #[serde(default)]
    input: Input,
    #[serde(default)]
    output: Output,
}

#[derive(Default, Deserialize)]
struct Input {
    #[serde(default)]
    language: String,
    sources: BTreeMap<String, Text>,
}

#[derive(Deserialize)]
struct Text {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Default, Deserialize)]
struct Output {
    #[serde(default)]
    contracts: BTreeMap<String, BTreeMap<String, Contract>>,
    #[serde(default)]
    sources: BTreeMap<String, Parsed>,
}

/// What the compiler read in a file.
#[derive(Deserialize)]
struct Parsed {
    #[serde(default)]
    ast: Ast,
}

#[derive(Default, Deserialize)]
struct Ast {
    #[serde(default)]
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    /// An import has it: the file that it names.
    #[serde(default)]
    absolute_path: Option<String>,
}

impl Output {
    /// A file and all that it imports, and what those import.
    fn needed(&self, source: &str) -> BTreeSet<String> {
        let (mut needed, mut next) = (BTreeSet::new(), vec![source]);
        while let Some(path) = next.pop() {
            if needed.insert(path.to_owned())
                && let Some(parsed) = self.sources.get(path)
            {
                let imports = parsed.ast.nodes.iter();
                next.extend(imports.filter_map(|it| it.absolute_path.as_deref()));
            }
        }
        needed
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contract {
    evm: Evm,
    #[serde(default)]
    metadata: Option<String>,
    #[serde(default)]
    storage_layout: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Evm {
    deployed_bytecode: Bytecode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bytecode {
    #[serde(default)]
    immutable_references: Immutables,
}
