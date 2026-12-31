//! Where the files of a registry are, and how they are fetched.
//!
//! ```text
//! layouts/<layout id>.json              an EIP-8317 file, verbatim
//! envelopes/<code hash>.json            the evidence for every layout of that code
//! rules/delegation.json                 proxies no standard slot tells
//! hints/<chain id>/<block hash>.rlp     the Key Hints a block gave
//! hints/by-slot/<xxxx>.rlp              one Key Hint per slot ever seen, by the
//!                                       first two bytes of the slot
//! blocks/<chain id>/<number>-<hash>.json   a block as a node served it
//! scores/<chain id>/<number>.json       a scoreboard row
//! nodes/<hash>.txt                      lists of files with their hashes
//! published/<hash>                      a file that a job writes over, as a
//!                                       snapshot has it
//! snapshots/<number>.json               the root over all of the above
//! snapshots/latest.json                 which of them is the newest
//! ```
//!
//! Envelopes, rules, rows and the hints by slot change in place, while a
//! reader still has the last snapshot. So it falls back to `published` when
//! the file at the path is a newer one. Every other file is only ever added.

use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use alloy_primitives::{B256, U256, keccak256};
use ethm_eip8317::LayoutId;
use ethm_state::{Endpoint, write_private};

/// Why a registry gave no answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// It cannot be read now. Nothing follows from that about its content.
    #[error("the registry at {at} cannot be read: {problem}")]
    Unreachable {
        /// The directory, or the scheme and host.
        at: String,
        /// What went wrong.
        problem: String,
    },
    /// Nothing was published in it yet.
    #[error("the registry at {0} has no snapshot: `ethm-registry snapshot` makes one")]
    NoSnapshot(String),
    /// A file is not the one its snapshot was made over.
    #[error(
        "the registry's {path} is not the file its snapshot names: expected {expected}, found {found}"
    )]
    Corrupt {
        /// The file.
        path: String,
        /// Its hash in the snapshot.
        expected: B256,
        /// The hash of what was served.
        found: B256,
    },
    /// A file is the one that was published, and is not what its place says.
    #[error("the registry's {path} is not valid: {problem}")]
    Invalid {
        /// The file.
        path: String,
        /// What is wrong.
        problem: String,
    },
}

impl RegistryError {
    /// Whether the registry only gave no answer. Everything else is a check
    /// that failed.
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Unreachable { .. } | Self::NoSnapshot(_))
    }

    pub(crate) fn invalid(path: &str, problem: impl ToString) -> Self {
        Self::Invalid {
            path: path.into(),
            problem: problem.to_string(),
        }
    }
}

/// The name of each kind of file.
pub(crate) mod path {
    use super::{B256, LayoutId, U256};

    pub(crate) const LATEST: &str = "snapshots/latest.json";
    pub(crate) const RULES: &str = "rules/delegation.json";

    pub(crate) fn layout(id: LayoutId) -> String {
        format!("layouts/{}.json", id.0)
    }

    pub(crate) fn envelopes(code_hash: B256) -> String {
        format!("envelopes/{code_hash}.json")
    }

    pub(crate) fn hints(chain_id: u64, block: B256) -> String {
        format!("hints/{chain_id}/{block}.rlp")
    }

    /// A file for each slot would be millions for a day of mainnet. With one
    /// for each two bytes there are 65,536 at most, and a reader still gets
    /// a slot with one short download.
    pub(crate) fn hint(slot: U256) -> String {
        let slot = B256::from(slot);
        format!("hints/by-slot/{:02x}{:02x}.rlp", slot[0], slot[1])
    }

    #[cfg(feature = "ops")]
    pub(crate) fn blocks(chain_id: u64) -> String {
        format!("blocks/{chain_id}")
    }

    pub(crate) fn block(chain_id: u64, number: u64, hash: B256) -> String {
        format!("blocks/{chain_id}/{number}-{hash}.json")
    }

    #[cfg(feature = "ops")]
    pub(crate) fn score(chain_id: u64, number: u64) -> String {
        format!("scores/{chain_id}/{number}.json")
    }

    pub(crate) fn node(hash: B256) -> String {
        format!("nodes/{hash}.txt")
    }

    pub(crate) fn published(hash: B256) -> String {
        format!("published/{hash}")
    }

    /// Whether a job may write over the file.
    pub(crate) fn changes(path: &str) -> bool {
        ["envelopes/", "rules/", "scores/", "hints/by-slot/"]
            .iter()
            .any(|dir| path.starts_with(dir))
    }

    pub(crate) fn snapshot(number: u64) -> String {
        format!("snapshots/{number}.json")
    }
}

/// Bytes that hash to what was asked for, or the error that says they do not.
pub(crate) fn checked(path: &str, bytes: Vec<u8>, hash: B256) -> Result<Vec<u8>, RegistryError> {
    let found = keccak256(&bytes);
    if found != hash {
        return Err(RegistryError::Corrupt {
            path: path.into(),
            expected: hash,
            found,
        });
    }
    Ok(bytes)
}

/// Where a registry's files come from. Nothing an adapter gives is trusted:
/// [`Registry`](crate::Registry) checks every file against the snapshot.
pub trait RegistrySource: Send + Sync {
    /// The directory, or the scheme and host of a URL.
    fn name(&self) -> String;

    /// The newest `snapshots/latest.json`. `None` when nothing was published.
    fn latest(&self) -> Result<Option<Vec<u8>>, RegistryError>;

    /// The file at `path`, whose bytes should hash to `hash`. `None` when it
    /// is not there.
    fn fetch(&self, path: &str, hash: B256) -> Result<Option<Vec<u8>>, RegistryError>;
}

/// A registry in a directory. The jobs write it, and a reader can use it as
/// it is.
#[derive(Clone, Debug)]
pub struct LocalTree {
    dir: PathBuf,
}

impl LocalTree {
    /// The tree in `dir`. Nothing is made until something is written.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn failed(&self, path: &str, error: &io::Error) -> RegistryError {
        RegistryError::Unreachable {
            at: self.dir.display().to_string(),
            problem: format!("{path}: {error}"),
        }
    }

    /// A file as it is now, whatever a snapshot says of it.
    pub(crate) fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RegistryError> {
        match fs::read(self.dir.join(path)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(self.failed(path, &error)),
        }
    }

    pub(crate) fn has(&self, path: &str) -> bool {
        self.dir.join(path).is_file()
    }

    /// Writes a whole file. A reader sees the old one or the new one.
    pub(crate) fn write(&self, path: &str, bytes: &[u8]) -> Result<(), RegistryError> {
        /// Tells apart two writes at once in one process.
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let to = self.dir.join(path);
        // The name starts with a dot, so no list of the tree has it.
        let part = to.with_file_name(format!(
            ".part-{}-{}",
            std::process::id(),
            WRITES.fetch_add(1, Ordering::Relaxed)
        ));
        let written = fs::create_dir_all(to.parent().unwrap_or(&self.dir))
            .and_then(|()| fs::File::create(&part))
            .and_then(|mut file| file.write_all(bytes))
            .and_then(|()| fs::rename(&part, &to));
        written.map_err(|error| {
            let _ = fs::remove_file(&part);
            self.failed(path, &error)
        })
    }

    /// Keeps a file that a job may write over as a snapshot has it. `write`
    /// puts a new file in the place of the old one, so this is another name
    /// for the same bytes, and takes room only once they are written over.
    pub(crate) fn hold(&self, path: &str, bytes: &[u8], hash: B256) -> Result<(), RegistryError> {
        let held = path::published(hash);
        if self.has(&held) {
            return Ok(());
        }
        let to = self.dir.join(&held);
        let linked = fs::create_dir_all(to.parent().unwrap_or(&self.dir))
            .and_then(|()| fs::hard_link(self.dir.join(path), &to));
        // A job may have written since the file was read.
        if linked.is_ok() && self.read(&held)?.as_deref() == Some(bytes) {
            return Ok(());
        }
        self.write(&held, bytes)
    }

    /// The path of every file under `dir`, sorted.
    pub(crate) fn list(&self, dir: &str) -> Result<Vec<String>, RegistryError> {
        let mut found = Vec::new();
        let mut open = vec![dir.to_owned()];
        while let Some(dir) = open.pop() {
            let entries = match fs::read_dir(self.dir.join(&dir)) {
                Ok(entries) => entries,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(self.failed(&dir, &error)),
            };
            for entry in entries {
                let entry = entry.map_err(|error| self.failed(&dir, &error))?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let path = format!("{dir}/{name}");
                if entry.path().is_dir() {
                    open.push(path);
                } else {
                    found.push(path);
                }
            }
        }
        found.sort();
        Ok(found)
    }
}

impl RegistrySource for LocalTree {
    fn name(&self) -> String {
        self.dir.display().to_string()
    }

    fn latest(&self) -> Result<Option<Vec<u8>>, RegistryError> {
        self.read(path::LATEST)
    }

    fn fetch(&self, path: &str, hash: B256) -> Result<Option<Vec<u8>>, RegistryError> {
        newest_or_held(path, hash, |path| self.read(path))
    }
}

/// The file at `path`, or the one that was there when the snapshot with this
/// hash was made.
fn newest_or_held(
    path: &str,
    hash: B256,
    read: impl Fn(&str) -> Result<Option<Vec<u8>>, RegistryError>,
) -> Result<Option<Vec<u8>>, RegistryError> {
    let newest = read(path)?;
    if newest
        .as_ref()
        .is_some_and(|bytes| keccak256(bytes) == hash)
        || !path::changes(path)
    {
        return Ok(newest);
    }
    Ok(read(&path::published(hash))?.or(newest))
}

/// A registry on any static web server.
///
/// A file is kept in `cache` under its hash, so it is fetched once however
/// many snapshots have it, and one that was changed on disk is fetched again.
pub struct HttpTree {
    server: Endpoint,
    cache: PathBuf,
}

impl HttpTree {
    /// The tree whose files are below `url`.
    pub fn new(url: &str, cache: &Path) -> Self {
        Self {
            server: Endpoint::new(url),
            cache: cache.into(),
        }
    }

    fn get(&self, path: &str) -> Result<Option<Vec<u8>>, RegistryError> {
        self.server
            .get(&format!("/{path}"))
            .map_err(|error| RegistryError::Unreachable {
                at: self.name(),
                problem: error.to_string(),
            })
    }
}

impl RegistrySource for HttpTree {
    fn name(&self) -> String {
        self.server.name().into()
    }

    fn latest(&self) -> Result<Option<Vec<u8>>, RegistryError> {
        self.get(path::LATEST)
    }

    fn fetch(&self, path: &str, hash: B256) -> Result<Option<Vec<u8>>, RegistryError> {
        let kept = self.cache.join(hash.to_string());
        if let Ok(bytes) = fs::read(&kept)
            && let Ok(bytes) = checked(path, bytes, hash)
        {
            return Ok(Some(bytes));
        }
        let Some(bytes) = newest_or_held(path, hash, |path| self.get(path))? else {
            return Ok(None);
        };
        let bytes = checked(path, bytes, hash)?;
        // A full disk costs a later fetch and no answer.
        let _ = write_private(&kept, &bytes);
        Ok(Some(bytes))
    }
}
