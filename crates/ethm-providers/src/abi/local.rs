//! The build artifacts of a project on this machine.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::SystemTime,
};

use alloy_json_abi::JsonAbi;
use alloy_primitives::{Address, hex};
use serde::Deserialize;
use serde_json::value::RawValue;

use super::{AbiProvider, Code, Described, NameOrigin};
use crate::ProviderError;

/// Where Foundry and Hardhat put what they build.
const DIRECTORIES: [&str; 2] = ["out", "artifacts"];
/// The most files to look at, and the largest. A file with the whole syntax
/// tree of a contract is a few megabytes.
const FILES: usize = 20_000;
const LARGEST: u64 = 32 << 20;
/// The largest file of `build-info`, which has a whole project in it.
const BUILD: u64 = 512 << 20;

/// The contracts that Foundry or Hardhat built in a project. One is found by
/// its deployed bytecode and never by its name or address, so a build that is
/// older than what runs says nothing of it.
pub struct LocalArtifacts {
    project: PathBuf,
    /// The files as they were last read, by path.
    read: Mutex<BTreeMap<PathBuf, Read>>,
}

/// A file as it was, and the artifact in it if there was one.
type Read = (Stamp, Option<Arc<Artifact>>);

/// What changes when a file is written again.
type Stamp = (Option<SystemTime>, u64);

/// How the code of a library starts. It pushes its own address, which the
/// compiler leaves at zero, and compares it with the account that runs.
const LIBRARY: [u8; 23] = {
    let mut start = [0; 23];
    (start[0], start[21], start[22]) = (0x73, 0x30, 0x14);
    start
};
const OWN_ADDRESS: std::ops::Range<usize> = 1..21;

#[derive(Debug)]
pub(super) struct Artifact {
    name: String,
    abi: Box<RawValue>,
    code: Vec<u8>,
    /// The bytes that only a deployment knows: immutable values and the
    /// addresses of libraries.
    open: Vec<Value>,
    /// Where to look for the immutable values, when the artifact does not say.
    elsewhere: Option<Elsewhere>,
}

/// One value that only a deployment knows, by every place that has it.
type Value = Vec<Place>;

/// An artifact with no word of its immutable values.
#[derive(Debug)]
struct Elsewhere {
    artifact: PathBuf,
    source: String,
    /// What was found. Such a file is large, so it is read once, and only when
    /// the code has the right length.
    found: OnceLock<Vec<Value>>,
}

impl LocalArtifacts {
    /// The artifacts of the project in this directory. Nothing is read yet.
    pub fn new(project: impl Into<PathBuf>) -> Self {
        Self {
            project: project.into(),
            read: Mutex::default(),
        }
    }

    /// Every artifact there is now, in the order of their paths. Only what
    /// was built since the last look is read.
    fn all(&self) -> Vec<Arc<Artifact>> {
        let mut files = Vec::new();
        for directory in DIRECTORIES {
            json_files(&self.project.join(directory), &mut files);
        }
        files.sort();
        let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        let mut now = BTreeMap::new();
        for (path, stamp) in files {
            let known = read.remove(&path).filter(|(known, _)| *known == stamp);
            let artifact = known.map_or_else(|| Artifact::read(&path), |(_, artifact)| artifact);
            now.insert(path, (stamp, artifact));
        }
        *read = now;
        let artifacts = read.values().filter_map(|(_, artifact)| artifact.clone());
        artifacts.collect()
    }
}

impl AbiProvider for LocalArtifacts {
    fn name(&self) -> &str {
        "the local artifacts"
    }

    fn contract(
        &self,
        _: u64,
        address: Address,
        code: &Code,
    ) -> Result<Option<Described>, ProviderError> {
        let found = self.all().into_iter().find_map(|artifact| {
            let abi: JsonAbi = artifact
                .is_of(address, code.bytes())
                .then(|| serde_json::from_str(artifact.abi.get()).ok())??;
            Some(Described {
                origin: NameOrigin::LocalAbi,
                name: artifact.name.clone(),
                abi,
                compiler: String::new(),
                files: BTreeMap::new(),
                implementations: Vec::new(),
            })
        });
        Ok(found)
    }
}

/// The deployed code in an artifact. Hardhat has the bytes alone and puts the
/// places beside them.
#[derive(Deserialize)]
#[serde(untagged, rename_all = "camelCase")]
enum Deployed {
    Hardhat(String),
    #[serde(rename_all = "camelCase")]
    Foundry {
        object: String,
        #[serde(default)]
        link_references: Links,
        #[serde(default)]
        immutable_references: Immutables,
    },
}

type Immutables = BTreeMap<String, Value>;
type Links = BTreeMap<String, BTreeMap<String, Value>>;

#[derive(Clone, Copy, Debug, Deserialize)]
struct Place {
    start: usize,
    length: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    abi: Box<RawValue>,
    deployed_bytecode: Deployed,
    #[serde(default)]
    contract_name: Option<String>,
    #[serde(default)]
    source_name: Option<String>,
    #[serde(default)]
    deployed_link_references: Links,
    /// Hardhat has it from version 3 on.
    #[serde(default)]
    immutable_references: Option<Immutables>,
}

impl Artifact {
    /// What is in a file. None is for a file that is no artifact, and for a
    /// contract that has no code of its own.
    fn read(path: &Path) -> Option<Arc<Self>> {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let mut artifact = Self::parse(&fs::read(path).ok()?, &stem)?;
        if let Some(elsewhere) = &mut artifact.elsewhere {
            elsewhere.artifact = path.into();
        }
        Some(Arc::new(artifact))
    }

    /// The same from the bytes of a file. `stem` is its name when it has none.
    pub(super) fn parse(bytes: &[u8], stem: &str) -> Option<Self> {
        let file: File = serde_json::from_slice(bytes).ok()?;
        let (object, links, immutables) = match file.deployed_bytecode {
            Deployed::Hardhat(object) => (
                object,
                file.deployed_link_references,
                file.immutable_references,
            ),
            Deployed::Foundry {
                object,
                link_references,
                immutable_references,
            } => (object, link_references, Some(immutable_references)),
        };
        let elsewhere = file.source_name.filter(|_| immutables.is_none());
        let links = links.into_values().flat_map(BTreeMap::into_values);
        let immutables = immutables.into_iter().flat_map(BTreeMap::into_values);
        let open: Vec<Value> = links.chain(immutables).collect();
        let mut digits = object.trim_start_matches("0x").as_bytes().to_vec();
        // A library that is not linked is a word that is not hex.
        for place in open.iter().flatten() {
            let to = place.end()?.checked_mul(2)?;
            digits.get_mut(place.start * 2..to)?.fill(b'0');
        }
        let code = hex::decode(digits).ok().filter(|code| !code.is_empty())?;
        Some(Self {
            name: file.contract_name.unwrap_or_else(|| stem.into()),
            abi: file.abi,
            code,
            open,
            elsewhere: elsewhere.map(|source| Elsewhere {
                artifact: PathBuf::new(),
                source,
                found: OnceLock::new(),
            }),
        })
    }

    /// Whether it is what runs at `address`, apart from the bytes only a
    /// deployment knows.
    pub(super) fn is_of(&self, address: Address, running: &[u8]) -> bool {
        let mut running = running.to_vec();
        // The one value that can be held to something.
        if self.code.starts_with(&LIBRARY)
            && let Some(own) = running.get_mut(OWN_ADDRESS)
            && *own == address[..]
        {
            own.fill(0);
        }
        let running = running.as_slice();
        running.len() == self.code.len()
            && (self.fits(running, &[])
                || self
                    .elsewhere()
                    .is_some_and(|values| self.fits(running, values)))
    }

    /// The same with these values left open as well. A deployment writes one
    /// value to all of its places.
    fn fits(&self, running: &[u8], more: &[Value]) -> bool {
        let (mut running, mut built) = (running.to_vec(), self.code.clone());
        for value in self.open.iter().chain(more) {
            let mut written: Option<Vec<u8>> = None;
            for place in value {
                let at = |code: &mut Vec<u8>| -> Option<Vec<u8>> {
                    let bytes = code.get_mut(place.start..place.end()?)?;
                    let was = bytes.to_vec();
                    bytes.fill(0);
                    Some(was)
                };
                let (Some(here), Some(_)) = (at(&mut running), at(&mut built)) else {
                    return false;
                };
                if written.get_or_insert_with(|| here.clone()) != &here {
                    return false;
                }
            }
        }
        running == built
    }

    /// The immutable values that the artifact does not have. A file that is
    /// not there yet is looked for again.
    fn elsewhere(&self) -> Option<&[Value]> {
        let elsewhere = self.elsewhere.as_ref()?;
        if elsewhere.found.get().is_none() {
            let found = places_in_build_info(&elsewhere.artifact, &elsewhere.source, &self.name)?;
            let _ = elsewhere.found.set(found.into_values().collect());
        }
        elsewhere.found.get().map(Vec::as_slice)
    }
}

impl Place {
    fn end(self) -> Option<usize> {
        self.start.checked_add(self.length)
    }
}

/// The immutable values that Hardhat 2 leaves out of an artifact. The file
/// `<name>.dbg.json` beside it says in which file of `build-info` everything
/// is that the compiler gave.
fn places_in_build_info(artifact: &Path, source: &str, name: &str) -> Option<Immutables> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Beside {
        build_info: String,
    }
    #[derive(Deserialize)]
    struct BuildInfo {
        output: Output,
    }
    #[derive(Deserialize)]
    struct Output {
        contracts: BTreeMap<String, BTreeMap<String, Contract>>,
    }
    #[derive(Deserialize)]
    struct Contract {
        evm: Evm,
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
    let beside = fs::read(artifact.with_extension("dbg.json")).ok()?;
    let beside: Beside = serde_json::from_slice(&beside).ok()?;
    // The name alone: a project can be somebody else's, and is not followed
    // out of its directory.
    let file = Path::new(&beside.build_info).file_name()?;
    let artifacts = artifact.ancestors().find(|it| it.ends_with("artifacts"))?;
    let file = artifacts.join("build-info").join(file);
    let is_small = fs::symlink_metadata(&file).is_ok_and(|it| it.is_file() && it.len() <= BUILD);
    let build = is_small.then(|| fs::read(&file).ok())??;
    let mut build: BuildInfo = serde_json::from_slice(&build).ok()?;
    let contract = build.output.contracts.get_mut(source)?.remove(name)?;
    Some(contract.evm.deployed_bytecode.immutable_references)
}

/// The files that can be artifacts under a directory. A link is not followed.
fn json_files(directory: &Path, files: &mut Vec<(PathBuf, Stamp)>) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if files.len() >= FILES {
            return;
        }
        if metadata.is_dir() {
            // What the compiler was given and gave, for all contracts at once.
            if name != "build-info" {
                json_files(&path, files);
            }
        } else if metadata.is_file()
            && name.ends_with(".json")
            && !name.ends_with(".dbg.json")
            && metadata.len() <= LARGEST
        {
            files.push((path, (metadata.modified().ok(), metadata.len())));
        }
    }
}
