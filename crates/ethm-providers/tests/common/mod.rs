//! Recordings and directories for these tests.

#![allow(dead_code, reason = "each test file needs a part of it")]

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use ethm_providers::{Pinned, ReplayRpc, Rpc};

pub(crate) fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// A recording, and the block its questions are about.
pub(crate) fn replay(name: &str) -> (Arc<ReplayRpc>, Pinned) {
    let file = fixtures().join(format!("rpc/{name}.json.gz"));
    let replay = ReplayRpc::open(&file).unwrap();
    let recording = replay.recording();
    let at = Pinned {
        number: recording.block,
        hash: recording.block_hash.parse().unwrap(),
    };
    (Arc::new(replay), at)
}

/// The same behind [`Rpc`], with nothing kept.
pub(crate) fn rpc(name: &str) -> (Rpc, Arc<ReplayRpc>, Pinned) {
    let (replay, at) = replay(name);
    (Rpc::new(replay.clone(), None), replay, at)
}

/// An empty directory that goes away with this value.
pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    pub(crate) fn new(name: &str) -> Self {
        let name = format!("ethm-providers-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// The files in it, by their paths from here.
    pub(crate) fn files(&self) -> Vec<String> {
        fn walk(dir: &Path, from: &Path, files: &mut Vec<String>) {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, from, files);
                } else {
                    let path = path.strip_prefix(from).unwrap();
                    files.push(path.to_str().unwrap().into());
                }
            }
        }
        let mut files = Vec::new();
        walk(&self.0, &self.0, &mut files);
        files.sort();
        files
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
