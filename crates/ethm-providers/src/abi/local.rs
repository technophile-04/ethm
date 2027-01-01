//! The build artifacts of a project on this machine.

mod source;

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

use self::source::{BuildInfo, Compiled};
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
    /// Its file. Empty for one that the user gave.
    file: PathBuf,
    name: String,
    abi: Box<RawValue>,
    /// What Foundry writes beside them. Empty for Hardhat.
    compiler: String,
    storage_layout: Option<Box<RawValue>>,
    code: Vec<u8>,
    /// The bytes that only a deployment knows: immutable values and the
    /// addresses of libraries.
    open: Vec<Value>,
    /// The immutable values that the file says nothing of, once they were looked
    /// for. What has them is large, so it is read once, and only when the code
    /// has the right length. None when the file has them.
    elsewhere: Option<OnceLock<Vec<Value>>>,
}

/// One value that only a deployment knows, by every place that has it.
type Value = Vec<Place>;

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

    /// The first one with the code that runs at `address`, and its ABI.
    pub(super) fn built(
        &self,
        address: Address,
        code: &Code,
    ) -> Option<(Described, Arc<Artifact>)> {
        self.all().into_iter().find_map(|artifact| {
            let abi: JsonAbi = artifact
                .is_of(address, code.bytes())
                .then(|| serde_json::from_str(artifact.abi.get()).ok())??;
            let layout = artifact.storage_layout.as_ref();
            let described = Described {
                origin: NameOrigin::LocalAbi,
                name: artifact.name.clone(),
                abi,
                compiler: artifact.compiler.clone(),
                files: BTreeMap::new(),
                changed: Vec::new(),
                storage_layout: layout.and_then(|it| serde_json::from_str(it.get()).ok()),
                implementations: Vec::new(),
            };
            Some((described, artifact))
        })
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
        Ok(self.built(address, code).map(|(described, _)| described))
    }

    /// Who asks for the names alone does not wait for the source: that of
    /// Hardhat is in one file with the whole project.
    fn source(
        &self,
        _: u64,
        address: Address,
        code: &Code,
    ) -> Result<Option<Described>, ProviderError> {
        let Some((mut described, artifact)) = self.built(address, code) else {
            return Ok(None);
        };
        if let Some(built) = source::source(&self.project, &artifact.file, &artifact.name) {
            described.compiler = built.compiler;
            described.files = built.files;
            described.changed = built.changed;
            described.storage_layout = built.storage_layout;
        }
        Ok(Some(described))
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
    #[serde(default)]
    metadata: Option<Compiled>,
    #[serde(default)]
    storage_layout: Option<Box<RawValue>>,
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
        artifact.file = path.into();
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
        let is_silent = file.source_name.is_some() && immutables.is_none();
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
            file: PathBuf::new(),
            name: file.contract_name.unwrap_or_else(|| stem.into()),
            abi: file.abi,
            compiler: file.metadata.map(|it| it.words()).unwrap_or_default(),
            storage_layout: file.storage_layout,
            code,
            open,
            elsewhere: is_silent.then(OnceLock::new),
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
        if elsewhere.get().is_none() {
            let bytes = fs::read(&self.file).ok()?;
            let build = BuildInfo::beside(&self.file, &bytes, &self.name)?;
            let _ = elsewhere.set(build.immutables.into_values().collect());
        }
        elsewhere.get().map(Vec::as_slice)
    }
}

impl Place {
    fn end(self) -> Option<usize> {
        self.start.checked_add(self.length)
    }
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
