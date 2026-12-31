//! Where the files of a registry are, and how they are fetched.
//!
//! ```text
//! layouts/<layout id>.json              an EIP-8317 file, verbatim
//! envelopes/<code hash>.json            the evidence for every layout of that code
//! rules/delegation.json                 proxies no standard slot tells
//! recipes/<name>.json                   how one contract computes its slots
//! hints/<chain id>/<block hash>.rlp     the Key Hints a block gave
//! hints/traced/<chain id>/<block hash>.rlp   those a run of its transactions
//!                                       gave, for what nothing else places
//! hints/by-slot/<xxxx>.rlp              one Key Hint per slot ever seen, by the
//!                                       first two bytes of the slot
//! blocks/<chain id>/<number>-<hash>.json   a block as a node served it
//! scores/<chain id>/<number>.json       a scoreboard row
//! nodes/<hash>.txt                      lists of files with their hashes
//! published/<hash>                      a file that a job writes over, as a
//!                                       snapshot has it, and each snapshot
//! snapshots/<number>.json               the root over all of the above
//! snapshots/latest.json                 which of them is the newest
//! archive/<chain id>.json               how far the archive got, for itself
//! ```
//!
//! Envelopes, rules, recipes, rows and the hints that are traced or by slot
//! change in place, while a reader still has the last snapshot. So it falls back to `published` when
//! the file at the path is a newer one. Every other file is only ever added.
//!
//! No path leads out of the directory: one with `..` in it is refused, and so
//! is a link in its place.

use std::{
    fs, io,
    path::{Path, PathBuf},
};
#[cfg(feature = "ops")]
use std::{
    io::Write,
    sync::atomic::{AtomicU64, Ordering},
};

use alloy_primitives::{B256, U256, keccak256};
use ethm_eip8317::LayoutId;
use ethm_providers::Endpoint;
use ethm_state::write_private;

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
    /// It would be read in the clear, from another machine.
    #[error(
        "the registry at {0} is not on this machine, and anyone in between can change what plain http says: use https"
    )]
    Plaintext(String),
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
    pub(crate) const RECIPES: &str = "recipes";

    pub(crate) fn layout(id: LayoutId) -> String {
        format!("layouts/{}.json", id.0)
    }

    pub(crate) fn envelopes(code_hash: B256) -> String {
        format!("envelopes/{code_hash}.json")
    }

    #[cfg(feature = "ops")]
    pub(crate) fn recipe(name: &str) -> String {
        format!("{RECIPES}/{name}.json")
    }

    pub(crate) fn hints(chain_id: u64, block: B256) -> String {
        format!("hints/{chain_id}/{block}.rlp")
    }

    /// Apart from those the block gave itself, which two archives compare.
    pub(crate) fn traced(chain_id: u64, block: B256) -> String {
        format!("hints/traced/{chain_id}/{block}.rlp")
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

    #[cfg(feature = "ops")]
    pub(crate) fn block(chain_id: u64, number: u64, hash: B256) -> String {
        format!("blocks/{chain_id}/{number}-{hash}.json")
    }

    #[cfg(feature = "ops")]
    pub(crate) fn scores(chain_id: u64) -> String {
        format!("scores/{chain_id}")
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

    /// What the archive of a chain knows of itself. No snapshot has it.
    #[cfg(feature = "ops")]
    pub(crate) fn progress(chain_id: u64) -> String {
        format!("archive/{chain_id}.json")
    }

    /// Whether a path stays below the directory it starts from, on every
    /// system.
    pub(crate) fn is_safe(path: &str) -> bool {
        path.split('/')
            .all(|part| !["", ".", ".."].contains(&part) && !part.contains(['\\', '\0']))
    }

    /// Whether a job may write over the file.
    pub(crate) fn changes(path: &str) -> bool {
        let written = ["envelopes/", "scores/", "hints/traced/", "hints/by-slot/"];
        written.iter().any(|dir| path.starts_with(dir)) || is_by_hand(path)
    }

    /// Whether people edit the file, with editors that may write in place.
    pub(crate) fn is_by_hand(path: &str) -> bool {
        ["rules/", "recipes/"]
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

    /// Whether the reader keeps the files themself. Someone else's can say
    /// what they like with hashes that fit, so they need a root the reader
    /// knows from elsewhere.
    fn is_own(&self) -> bool;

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

    /// Where a file of the tree is on disk. What stands in its path can come
    /// from a tree somebody else made.
    fn place(&self, path: &str) -> Result<PathBuf, RegistryError> {
        if !path::is_safe(path) {
            return Err(RegistryError::invalid(
                path,
                "its path leads out of the registry",
            ));
        }
        let mut at = self.dir.clone();
        for part in path.split('/') {
            at.push(part);
            if fs::symlink_metadata(&at).is_ok_and(|found| found.is_symlink()) {
                return Err(RegistryError::invalid(path, "there is a link in its path"));
            }
        }
        Ok(at)
    }

    /// A file as it is now, whatever a snapshot says of it.
    pub(crate) fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RegistryError> {
        match fs::read(self.place(path)?) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(self.failed(path, &error)),
        }
    }

    #[cfg(feature = "ops")]
    pub(crate) fn has(&self, path: &str) -> Result<bool, RegistryError> {
        Ok(self.place(path)?.is_file())
    }

    /// Writes a whole file. A reader sees the old one or the new one.
    #[cfg(feature = "ops")]
    pub(crate) fn write(&self, path: &str, bytes: &[u8]) -> Result<(), RegistryError> {
        /// Tells apart two writes at once in one process.
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let to = self.place(path)?;
        // The name starts with a dot, so no list of the tree has it.
        let part = to.with_file_name(format!(
            ".part-{}-{}",
            std::process::id(),
            WRITES.fetch_add(1, Ordering::Relaxed)
        ));
        let written = fs::create_dir_all(to.parent().unwrap_or(&self.dir))
            // It neither follows a link nor opens a file that is there.
            .and_then(|()| fs::File::create_new(&part))
            .and_then(|mut file| file.write_all(bytes))
            .and_then(|()| fs::rename(&part, &to));
        written.map_err(|error| {
            let _ = fs::remove_file(&part);
            self.failed(path, &error)
        })
    }

    /// Keeps a file that a job may write over as a snapshot has it. `write`
    /// puts a new file in the place of the old one, so this is another name
    /// for the same bytes, and takes room only once they are written over. What
    /// people edit is copied.
    #[cfg(feature = "ops")]
    pub(crate) fn hold(&self, path: &str, bytes: &[u8], hash: B256) -> Result<(), RegistryError> {
        let held = path::published(hash);
        if self.has(&held)? {
            return Ok(());
        }
        let (from, to) = (self.place(path)?, self.place(&held)?);
        if !path::is_by_hand(path) {
            let linked = fs::create_dir_all(to.parent().unwrap_or(&self.dir))
                .and_then(|()| fs::hard_link(from, &to));
            // A job may have written since the file was read.
            if linked.is_ok() && self.read(&held)?.as_deref() == Some(bytes) {
                return Ok(());
            }
        }
        self.write(&held, bytes)
    }

    /// Whether there is a directory at `path`, with or without files.
    #[cfg(feature = "ops")]
    pub(crate) fn has_dir(&self, path: &str) -> Result<bool, RegistryError> {
        Ok(self.place(path)?.is_dir())
    }

    /// The path of every file under `dir`, sorted.
    #[cfg(feature = "ops")]
    pub(crate) fn list(&self, dir: &str) -> Result<Vec<String>, RegistryError> {
        let mut found = Vec::new();
        let mut open = vec![dir.to_owned()];
        while let Some(dir) = open.pop() {
            let entries = match fs::read_dir(self.place(&dir)?) {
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
                if self.place(&path)?.is_dir() {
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

    fn is_own(&self) -> bool {
        true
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
    /// The tree whose files are below `url`. `http://` is only for a server
    /// on this machine.
    pub fn new(url: &str, cache: &Path) -> Result<Self, RegistryError> {
        let server = Endpoint::new(url);
        if !server.is_private() {
            return Err(RegistryError::Plaintext(server.name().into()));
        }
        Ok(Self {
            server,
            cache: cache.into(),
        })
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

    fn is_own(&self) -> bool {
        false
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

#[cfg(all(test, unix, feature = "ops"))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn a_path_out_of_the_tree_is_refused() {
        let dir = std::env::temp_dir().join(format!("ethm-paths-{}", std::process::id()));
        fs::create_dir_all(dir.join("tree")).unwrap();
        fs::write(dir.join("secret"), "mine").unwrap();
        let tree = LocalTree::new(dir.join("tree"));
        let absolute = dir.join("secret").display().to_string();
        for path in [
            "../secret",
            "layouts/../../secret",
            &absolute,
            "a\\b",
            "a//b",
            "",
        ] {
            assert!(matches!(
                tree.fetch(path, keccak256("mine")),
                Err(RegistryError::Invalid { .. })
            ));
            assert!(tree.write(path, b"theirs").is_err(), "{path}");
        }
        assert_eq!(fs::read(dir.join("secret")).unwrap(), b"mine");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The name of the file a write goes to first can be guessed.
    #[test]
    fn a_link_at_the_name_of_a_part_is_not_written_through() {
        let dir = std::env::temp_dir().join(format!("ethm-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("scores")).unwrap();
        let victim = dir.join("victim");
        fs::write(&victim, "mine").unwrap();
        for write in 0..64 {
            let part = format!("scores/.part-{}-{write}", std::process::id());
            symlink(&victim, dir.join(part)).unwrap();
        }
        let written = LocalTree::new(&dir).write("scores/1.json", b"theirs");
        assert!(written.is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"mine");
        fs::remove_dir_all(&dir).unwrap();
    }
}
