//! The build artifacts of a project on this machine.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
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

struct Artifact {
    name: String,
    abi: Box<RawValue>,
    code: Vec<u8>,
    /// The bytes that only a deployment knows: immutable values and the
    /// addresses of libraries, as a start and a length.
    open: Vec<(usize, usize)>,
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
        _: Address,
        code: &Code,
    ) -> Result<Option<Described>, ProviderError> {
        let found = self.all().into_iter().find_map(|artifact| {
            let abi: JsonAbi = artifact
                .is_of(code.bytes())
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
        immutable_references: BTreeMap<String, Vec<Place>>,
    },
}

type Links = BTreeMap<String, BTreeMap<String, Vec<Place>>>;

#[derive(Deserialize)]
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
    deployed_link_references: Links,
    /// Hardhat has it from version 3 on.
    #[serde(default)]
    immutable_references: Option<BTreeMap<String, Vec<Place>>>,
}

impl Artifact {
    /// What is in a file. None is for a file that is no artifact, and for a
    /// contract that has no code of its own.
    fn read(path: &Path) -> Option<Arc<Self>> {
        let file: File = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let (object, links, immutables) = match file.deployed_bytecode {
            Deployed::Hardhat(object) => {
                let immutables = file
                    .immutable_references
                    .unwrap_or_else(|| BTreeMap::from([(String::new(), unset(&object))]));
                (object, file.deployed_link_references, immutables)
            }
            Deployed::Foundry {
                object,
                link_references,
                immutable_references,
            } => (object, link_references, immutable_references),
        };
        let links = links.into_values().flat_map(BTreeMap::into_values);
        let open: Vec<(usize, usize)> = links
            .chain(immutables.into_values())
            .flatten()
            .map(|place| (place.start, place.length))
            .collect();
        let mut digits = object.trim_start_matches("0x").as_bytes().to_vec();
        // A library that is not linked is a word that is not hex.
        for (start, length) in &open {
            let to = start.checked_add(*length)?.checked_mul(2)?;
            digits.get_mut(start * 2..to)?.fill(b'0');
        }
        let code = hex::decode(digits).ok().filter(|code| !code.is_empty())?;
        let stem = || {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        };
        Some(Arc::new(Self {
            name: file.contract_name.or_else(stem)?,
            abi: file.abi,
            code,
            open,
        }))
    }

    /// Whether it is what runs, apart from the bytes only a deployment knows.
    fn is_of(&self, running: &[u8]) -> bool {
        if running.len() != self.code.len() {
            return false;
        }
        let mut running = running.to_vec();
        for (start, length) in &self.open {
            running[*start..start + length].fill(0);
        }
        running == self.code
    }
}

/// The places of immutable values in code that does not say where they are.
/// The compiler leaves a `PUSH32` of zero for each, and writes no other zero
/// that long.
fn unset(object: &str) -> Vec<Place> {
    const UNSET: &str = "7f0000000000000000000000000000000000000000000000000000000000000000";
    let digits = object.trim_start_matches("0x");
    let places = digits.match_indices(UNSET).filter(|(at, _)| at % 2 == 0);
    places
        .map(|(at, _)| Place {
            start: at / 2 + 1,
            length: 32,
        })
        .collect()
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
