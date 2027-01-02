//! What was told once and is worth keeping.
//!
//! It is apart from what `ethm-state` keeps for the proven path: nothing in
//! here is ever read as something that was checked. What is about a block is
//! kept by the block's hash and by who said it, so one node never speaks for
//! another. What is about code is kept by the hash of the code, and is true of
//! that code wherever it runs.
//!
//! ```text
//! blocks/<node>/<block hash>-<part>.json   what that node said of the block
//! code/<code hash>.json                    what a repository said of the code
//! transactions/<node>/<chain>-<hash>-<part>.json
//!                                          what that node said of one in a final block
//! accounts/<node>/<chain>-<account>.json   where that node has the account's own ones
//! signatures/<selector>.json               what a database said of the selector
//! ```

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use alloy_primitives::{Address, B256};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{
    abi::{Described, Selector},
    private::{is_own_dir, write_private},
};

/// The most to keep: some hundred full blocks of mainnet.
const LIMIT: u64 = 256 << 20;

/// How long it is believed that a database has no signature for a selector.
/// Somebody can add one.
const NOBODY_KNOWS: Duration = Duration::from_secs(24 * 60 * 60);

/// What one node said of an account's own transactions, all of it of blocks
/// that are final.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Past {
    /// What its nonce was at the end of a block.
    #[serde(default)]
    pub(crate) nonces: BTreeMap<u64, u64>,
    /// The nonces that were used up with no transaction of its own, each with
    /// its block: what it signed can be sent by another one.
    #[serde(default)]
    pub(crate) used: BTreeMap<u64, u64>,
    /// Those that were found, by their nonce.
    #[serde(default)]
    pub(crate) sent: BTreeMap<u64, FoundAt>,
}

/// Where a transaction is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FoundAt {
    pub(crate) hash: B256,
    pub(crate) block: u64,
    pub(crate) block_hash: B256,
}

/// A directory of told data.
#[derive(Clone, Debug)]
pub struct ToldCache {
    dir: PathBuf,
    limit: u64,
    /// The bytes written since the last look at the limit.
    written: Arc<AtomicU64>,
}

impl ToldCache {
    /// The cache in `dir`, which nothing else may use. Nothing is made there
    /// until something is kept.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            limit: LIMIT,
            written: Arc::default(),
        }
    }

    pub(crate) fn of_block(&self, node: &str, hash: B256, part: &str) -> Option<Box<RawValue>> {
        self.read(&block_file(node, hash, part))
    }

    pub(crate) fn keep_of_block(&self, node: &str, hash: B256, part: &str, said: &RawValue) {
        self.write(&block_file(node, hash, part), said.get().as_bytes());
    }

    pub(crate) fn of_code(&self, code_hash: B256) -> Option<Described> {
        self.read(&code_file(code_hash))
    }

    pub(crate) fn keep_of_code(&self, code_hash: B256, described: &Described) {
        if let Ok(file) = serde_json::to_vec(described) {
            self.write(&code_file(code_hash), &file);
        }
    }

    pub(crate) fn of_transaction(
        &self,
        node: &str,
        chain_id: u64,
        hash: B256,
        part: &str,
    ) -> Option<Box<RawValue>> {
        self.read(&transaction_file(node, chain_id, hash, part))
    }

    pub(crate) fn keep_of_transaction(
        &self,
        node: &str,
        chain_id: u64,
        hash: B256,
        part: &str,
        said: &RawValue,
    ) {
        let file = transaction_file(node, chain_id, hash, part);
        self.write(&file, said.get().as_bytes());
    }

    pub(crate) fn of_account(&self, node: &str, chain_id: u64, account: Address) -> Option<Past> {
        self.read(&account_file(node, chain_id, account))
    }

    /// Keeps it, and says whether it did.
    pub(crate) fn keep_of_account(
        &self,
        node: &str,
        chain_id: u64,
        account: Address,
        past: &Past,
    ) -> bool {
        let file = serde_json::to_vec(past);
        file.is_ok_and(|it| self.write(&account_file(node, chain_id, account), &it))
    }

    /// The signatures that a database had for a selector. There is an empty list
    /// for one that it had none for lately.
    pub(crate) fn of_selector(&self, selector: Selector) -> Option<Vec<String>> {
        let file = signature_file(selector);
        let signatures: Vec<String> = self.read(&file)?;
        if signatures.is_empty() {
            let written = fs::metadata(self.dir.join(&file)).ok()?.modified().ok()?;
            written.elapsed().ok().filter(|it| *it < NOBODY_KNOWS)?;
        }
        Some(signatures)
    }

    pub(crate) fn keep_of_selector(&self, selector: Selector, signatures: &[String]) {
        if let Ok(file) = serde_json::to_vec(signatures) {
            self.write(&signature_file(selector), &file);
        }
    }

    /// A file that is not whole counts as none, and is written again.
    fn read<T: serde::de::DeserializeOwned>(&self, file: &str) -> Option<T> {
        serde_json::from_slice(&fs::read(self.dir.join(file)).ok()?).ok()
    }

    /// Keeps a file, and says whether it did. What cannot be written is asked for
    /// again next time.
    fn write(&self, file: &str, bytes: &[u8]) -> bool {
        if write_private(&self.dir.join(file), bytes).is_err() {
            return false;
        }
        let size = bytes.len() as u64;
        let written = self.written.fetch_add(size, Ordering::Relaxed) + size;
        // The first write looks too: the last process left what it left.
        if written == size || written > self.limit / 16 {
            self.written.store(1, Ordering::Relaxed);
            self.trim();
        }
        true
    }

    /// Removes what was written longest ago, until the rest fits.
    fn trim(&self) {
        let mut files = Vec::new();
        files_in(&self.dir, &mut files);
        files.sort();
        let mut size: u64 = files.iter().map(|(_, size, _)| size).sum();
        for (_, bytes, path) in files {
            if size <= self.limit {
                break;
            }
            if fs::remove_file(path).is_ok() {
                size -= bytes;
            }
        }
    }
}

/// The files under a directory. What a link points at is not ours.
fn files_in(dir: &Path, files: &mut Vec<(SystemTime, u64, PathBuf)>) {
    if !is_own_dir(dir) {
        return;
    }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            files_in(&entry.path(), files);
        } else {
            let written = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            files.push((written, metadata.len(), entry.path()));
        }
    }
}

/// The name of a node as the name of a directory. A host can have a port, and
/// an address of IPv6 has more colons.
fn dir_of(node: &str) -> String {
    let one = |it| match it {
        'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '.' => it,
        _ => '_',
    };
    node.chars().map(one).collect()
}

fn block_file(node: &str, hash: B256, part: &str) -> String {
    format!("blocks/{}/{hash}-{part}.json", dir_of(node))
}

/// A transaction that two chains took has one hash on both of them, and one host
/// can serve both.
fn transaction_file(node: &str, chain_id: u64, hash: B256, part: &str) -> String {
    format!(
        "transactions/{}/{chain_id}-{hash}-{part}.json",
        dir_of(node)
    )
}

fn account_file(node: &str, chain_id: u64, account: Address) -> String {
    format!("accounts/{}/{chain_id}-{account:#x}.json", dir_of(node))
}

fn signature_file(selector: Selector) -> String {
    match selector {
        Selector::Function(it) => format!("signatures/{it}.json"),
        Selector::Event(it) => format!("signatures/{it}.json"),
    }
}

fn code_file(code_hash: B256) -> String {
    format!("code/{code_hash}.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_goes_when_there_is_no_room() {
        let dir = std::env::temp_dir().join(format!("ethm-told-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache = ToldCache {
            limit: 64,
            ..ToldCache::new(&dir)
        };
        let said = RawValue::from_string(format!("\"{}\"", "a".repeat(28))).unwrap();
        let hash = B256::repeat_byte;
        for of in 1..=4 {
            cache.keep_of_block("https://node.example", hash(of), "block", &said);
            // The clock of a file system can be coarse.
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let kept = (1..=4).map(|of| {
            cache
                .of_block("https://node.example", hash(of), "block")
                .is_some()
        });
        assert_eq!(kept.collect::<Vec<_>>(), [false, false, true, true]);
        // Another node said nothing of it.
        assert!(
            cache
                .of_block("https://other.example", hash(4), "block")
                .is_none()
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
