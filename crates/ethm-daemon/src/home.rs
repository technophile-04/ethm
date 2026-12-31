//! Where the daemon keeps its files.

use std::{
    env, io,
    path::{Path, PathBuf},
};

use ethm_providers::ChainId;
use ethm_state::{Chain, private_dir};

/// The most bytes a Unix socket path may have on every system this runs on:
/// macOS allows 104 with the end mark.
const MAX_SOCKET: usize = 103;

/// The user's directories for `ethm`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    /// The socket and the locks.
    runtime: PathBuf,
    /// Served bytes, which can be fetched again.
    cache: PathBuf,
    /// Sessions, which cannot.
    state: PathBuf,
    /// What the user wrote. Nothing here is made or changed.
    config: PathBuf,
}

impl Home {
    /// The directories of this user, after the XDG rules. `ETHM_HOME` puts
    /// all of them in one directory.
    pub fn from_env() -> io::Result<Self> {
        let dir = |name: &str| {
            env::var_os(name)
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
        };
        if let Some(home) = dir("ETHM_HOME") {
            return Ok(Self::at(&home));
        }
        let user = dir("HOME").ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "neither ETHM_HOME nor HOME is set")
        })?;
        let cache = dir("XDG_CACHE_HOME")
            .unwrap_or_else(|| user.join(".cache"))
            .join("ethm");
        Ok(Self {
            runtime: dir("XDG_RUNTIME_DIR").map_or_else(|| cache.join("run"), |d| d.join("ethm")),
            state: dir("XDG_STATE_HOME")
                .unwrap_or_else(|| user.join(".local/state"))
                .join("ethm"),
            config: dir("XDG_CONFIG_HOME")
                .unwrap_or_else(|| user.join(".config"))
                .join("ethm"),
            cache,
        })
    }

    /// Everything under one directory.
    pub fn at(home: &Path) -> Self {
        Self {
            runtime: home.join("run"),
            cache: home.join("cache"),
            state: home.join("state"),
            config: home.to_path_buf(),
        }
    }

    /// Creates the directories, for this user alone: whoever can write to the
    /// socket can read as this user, and sessions say what was looked at.
    pub(crate) fn prepare(&self) -> io::Result<()> {
        for dir in [&self.runtime, &self.cache, &self.state] {
            private_dir(dir)?;
        }
        let socket = self.socket();
        if socket.as_os_str().len() > MAX_SOCKET {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the socket path {} is longer than {MAX_SOCKET} bytes, set ETHM_HOME to a shorter directory",
                    socket.display()
                ),
            ));
        }
        Ok(())
    }

    pub(crate) fn socket(&self) -> PathBuf {
        self.runtime.join("ethm.sock")
    }

    /// Where the files of registries on the web are kept, by hash.
    pub fn registry(&self) -> PathBuf {
        self.cache.join("registry")
    }

    /// Where what was told is kept, apart from everything that is checked
    /// before it is used.
    pub(crate) fn told(&self) -> PathBuf {
        self.cache.join("told")
    }

    /// The user's own Labels for a chain.
    pub(crate) fn labels(&self, chain: ChainId) -> PathBuf {
        self.config.join("labels").join(format!("{chain}.json"))
    }

    /// Held by a client while it starts a daemon.
    pub(crate) fn start_lock(&self) -> PathBuf {
        self.runtime.join("start.lock")
    }

    /// Held by the daemon while it runs.
    pub(crate) fn run_lock(&self) -> PathBuf {
        self.runtime.join("run.lock")
    }

    /// What the daemon says when it cannot start or fails.
    pub(crate) fn log(&self) -> PathBuf {
        self.runtime.join("daemon.log")
    }

    /// The file of a session. Some file systems take `A` and `a` for one
    /// name, so a capital is written as `^a`, which no session name has.
    pub(crate) fn session(&self, name: &str) -> PathBuf {
        let mut file = String::new();
        for letter in name.chars() {
            if letter.is_ascii_uppercase() {
                file.push('^');
            }
            file.push(letter.to_ascii_lowercase());
        }
        self.state.join("sessions").join(file + ".json")
    }

    /// Where the bytes served for a chain are kept. The directory is a
    /// recording that `fixture:` can read.
    pub fn chain(&self, chain: Chain) -> PathBuf {
        self.cache.join(chain.name())
    }
}
