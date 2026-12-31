//! Served bytes on disk.
//!
//! One layout serves two uses. A live [`State`](crate::State) keeps what it
//! fetched here, and [`FixtureBackend`](crate::FixtureBackend) reads the same
//! directory back. So a fixture is recorded by running `ethm` against a live
//! node, and it holds what the node said.
//!
//! ```text
//! HEAD                        {"latest": "0x…", "finalized": "0x…"}
//! blocks/<block hash>.json    header_rlp, and each other part when it was fetched
//! proofs/<block hash>-<account>.json   the `eth_getProof` answer
//! code/<code hash>.hex
//! sources/<code hash>.json    the source repository's answer
//! ran/<account>               the code hash whose source was last asked for
//! calls/<digest>.json         an `eth_call`, its result, and who said so
//! ```
//!
//! What is read back is checked again by the reader, so a changed file is a
//! failed check and never a wrong answer.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::SystemTime,
};

use alloy_primitives::{Address, B256, Bytes, U256, hex, keccak256};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};

use crate::{
    backend::ServedBlock,
    private::{is_own_dir, write_private},
};

/// A block file. The parts are the JSON a node served, which can be several
/// megabytes, so they are passed on and not read here.
#[derive(Default, Serialize, Deserialize)]
struct BlockFile<'a> {
    header_rlp: Bytes,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    change_list: Option<&'a RawValue>,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    transactions: Option<&'a RawValue>,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    receipts: Option<&'a RawValue>,
}

fn part(json: &[u8]) -> Option<&RawValue> {
    serde_json::from_slice(json).ok()
}

fn bytes(part: &RawValue) -> Vec<u8> {
    part.get().into()
}

/// A directory of served bytes.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
    /// The most bytes to keep, when there is a limit.
    limit: Option<u64>,
    /// The bytes written since the last look at the limit.
    written: Arc<AtomicU64>,
    /// Whether whole blocks are kept here.
    blocks: bool,
    /// Held by whoever adds to a file. It is read and written again, and two
    /// at once would keep what one of them has.
    adding: Arc<Mutex<()>>,
}

impl Store {
    /// The store in `dir`. Nothing is created until something is kept.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            limit: None,
            written: Arc::default(),
            blocks: true,
            adding: Arc::default(),
        }
    }

    fn adding(&self) -> MutexGuard<'_, ()> {
        self.adding.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The same store, kept at `limit` bytes or a little more: it is trimmed
    /// now, and again whenever a sixteenth of the limit was written.
    pub(crate) fn bounded(self, limit: u64) -> Self {
        self.trim(limit);
        Self {
            limit: Some(limit),
            ..self
        }
    }

    /// The same store without the parts of blocks. It neither keeps nor gives
    /// any, so every block comes from the backend. For a reader who has to
    /// say where a block is from: before the fork two nodes can serve two
    /// Change Lists for one hash.
    pub fn without_blocks(self) -> Self {
        Self {
            blocks: false,
            ..self
        }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn read(&self, file: &str) -> Option<Vec<u8>> {
        fs::read(self.dir.join(file)).ok()
    }

    fn read_json(&self, file: &str) -> Option<Value> {
        serde_json::from_slice(&self.read(file)?).ok()
    }

    /// Keeps `bytes`. A full or read-only disk costs a later fetch and no
    /// answer, so it is not an error.
    fn write(&self, file: &str, bytes: &[u8]) {
        if write_private(&self.dir.join(file), bytes).is_err() {
            return;
        }
        let size = bytes.len() as u64;
        let written = self.written.fetch_add(size, Ordering::Relaxed) + size;
        if let Some(limit) = self.limit
            && written > limit / 16
        {
            self.written.store(0, Ordering::Relaxed);
            self.trim(limit);
        }
    }

    /// The network a recording says it is of.
    pub(crate) fn recorded_network(&self) -> Option<String> {
        Some(
            self.read_json("recording.json")?["network"]
                .as_str()?
                .into(),
        )
    }

    pub(crate) fn heads(&self) -> Option<(B256, B256)> {
        let head = self.read_json("HEAD")?;
        let hash = |name: &str| head[name].as_str()?.parse().ok();
        Some((hash("latest")?, hash("finalized")?))
    }

    pub(crate) fn keep_heads(&self, latest: B256, finalized: B256) {
        let head = json!({ "latest": latest, "finalized": finalized });
        self.write("HEAD", head.to_string().as_bytes());
    }

    /// Reads something of a block file.
    fn of_block<T>(&self, hash: B256, read: impl FnOnce(BlockFile<'_>) -> Option<T>) -> Option<T> {
        let file = self.read(&format!("blocks/{hash}.json"))?;
        read(serde_json::from_slice(&file).ok()?)
    }

    fn write_block(&self, hash: B256, block: &BlockFile<'_>) {
        if let Ok(file) = serde_json::to_vec(block) {
            self.write(&format!("blocks/{hash}.json"), &file);
        }
    }

    pub(crate) fn header(&self, hash: B256) -> Option<Bytes> {
        self.of_block(hash, |block| Some(block.header_rlp))
    }

    pub(crate) fn keep_header(&self, hash: B256, header_rlp: &Bytes) {
        let _adding = self.adding();
        if !self.dir.join(format!("blocks/{hash}.json")).exists() {
            let header_rlp = header_rlp.clone();
            self.write_block(
                hash,
                &BlockFile {
                    header_rlp,
                    ..BlockFile::default()
                },
            );
        }
    }

    pub(crate) fn change_list(&self, hash: B256) -> Option<Vec<u8>> {
        if !self.blocks {
            return None;
        }
        self.of_block(hash, |block| block.change_list.map(bytes))
    }

    /// Keeps a Change List beside the header. A file that has one has it
    /// from a whole block.
    pub(crate) fn keep_change_list(&self, hash: B256, header_rlp: &Bytes, change_list: &[u8]) {
        let _adding = self.adding();
        if self.blocks && self.change_list(hash).is_none() {
            self.write_block(
                hash,
                &BlockFile {
                    header_rlp: header_rlp.clone(),
                    change_list: part(change_list),
                    ..BlockFile::default()
                },
            );
        }
    }

    pub(crate) fn block(&self, hash: B256) -> Option<ServedBlock> {
        if !self.blocks {
            return None;
        }
        self.of_block(hash, |block| {
            Some(ServedBlock {
                change_list: block.change_list.map(bytes)?,
                transactions: block.transactions.map(bytes)?,
                receipts: block.receipts.map(bytes)?,
                header_rlp: block.header_rlp,
            })
        })
    }

    pub(crate) fn keep_block(&self, hash: B256, block: &ServedBlock) {
        if !self.blocks {
            return;
        }
        let _adding = self.adding();
        self.write_block(
            hash,
            &BlockFile {
                header_rlp: block.header_rlp.clone(),
                change_list: part(&block.change_list),
                transactions: part(&block.transactions),
                receipts: part(&block.receipts),
            },
        );
    }

    /// The hash of every block kept here.
    pub(crate) fn blocks(&self) -> Vec<B256> {
        fs::read_dir(self.dir.join("blocks"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()?
                    .strip_suffix(".json")?
                    .parse()
                    .ok()
            })
            .collect()
    }

    /// The proof of an account with all of `slots` and no other, or nothing.
    pub(crate) fn proof(&self, account: Address, slots: &[U256], at: B256) -> Option<Vec<u8>> {
        let mut proof = self.read_json(&proof_file(at, account))?;
        let Value::Array(mut kept) = proof["storageProof"].take() else {
            return None;
        };
        kept.retain(|slot| proof_key(slot).is_some_and(|key| slots.contains(&key)));
        let has = |slot: &U256| kept.iter().any(|kept| proof_key(kept) == Some(*slot));
        slots.iter().all(has).then_some(())?;
        proof["storageProof"] = Value::Array(kept);
        serde_json::to_vec(&proof).ok()
    }

    /// Keeps a proof beside the slots that were proven for the same account
    /// and block before.
    pub(crate) fn keep_proof(&self, account: Address, at: B256, proof: &[u8]) {
        let Ok(mut proof) = serde_json::from_slice::<Value>(proof) else {
            return;
        };
        let file = proof_file(at, account);
        let _adding = self.adding();
        let kept = self
            .read_json(&file)
            .and_then(|mut kept| match kept["storageProof"].take() {
                Value::Array(slots) => Some(slots),
                _ => None,
            })
            .unwrap_or_default();
        if let Value::Array(slots) = &mut proof["storageProof"] {
            for slot in kept {
                if !slots.iter().any(|new| proof_key(new) == proof_key(&slot)) {
                    slots.push(slot);
                }
            }
            slots.sort_by_key(proof_key);
        }
        self.write(&file, proof.to_string().as_bytes());
    }

    pub(crate) fn code(&self, code_hash: B256) -> Option<Bytes> {
        let text = self.read(&format!("code/{code_hash}.hex"))?;
        hex::decode(text.trim_ascii()).ok().map(Bytes::from)
    }

    pub(crate) fn keep_code(&self, code_hash: B256, code: &Bytes) {
        self.write(
            &format!("code/{code_hash}.hex"),
            hex::encode_prefixed(code).as_bytes(),
        );
    }

    pub(crate) fn source(&self, code_hash: B256) -> Option<Vec<u8>> {
        self.read(&format!("sources/{code_hash}.json"))
    }

    pub(crate) fn keep_source(&self, code_hash: B256, body: &[u8]) {
        self.write(&format!("sources/{code_hash}.json"), body);
    }

    /// The hash of the code an account had when its source was last asked
    /// for. It only says whether to ask again before the hash is proven.
    pub(crate) fn ran(&self, account: Address) -> Option<B256> {
        let text = self.read(&format!("ran/{account:#x}"))?;
        std::str::from_utf8(&text).ok()?.parse().ok()
    }

    pub(crate) fn keep_ran(&self, account: Address, code_hash: B256) {
        if self.ran(account) != Some(code_hash) {
            self.write(
                &format!("ran/{account:#x}"),
                code_hash.to_string().as_bytes(),
            );
        }
    }

    /// The result of a call. Nothing can check one, so what one node said is
    /// no answer of another: with `from`, only a result of that node is
    /// given.
    pub(crate) fn call(
        &self,
        from: Option<&str>,
        to: Address,
        data: &[u8],
        at: B256,
    ) -> Option<Bytes> {
        let call = self.read_json(&call_file(to, data, at))?;
        if from.is_some_and(|from| call["from"] != from) {
            return None;
        }
        hex::decode(call["result"].as_str()?).ok().map(Bytes::from)
    }

    pub(crate) fn keep_call(&self, from: &str, to: Address, data: &[u8], at: B256, result: &Bytes) {
        let call = json!({
            "from": from,
            "to": to,
            "data": hex::encode_prefixed(data),
            "block": at,
            "result": result,
        });
        self.write(&call_file(to, data, at), call.to_string().as_bytes());
    }

    pub(crate) fn checkpoint(&self) -> Option<Value> {
        self.read_json("checkpoint.json")
    }

    pub(crate) fn keep_checkpoint(&self, checkpoint: &Value) {
        self.write("checkpoint.json", checkpoint.to_string().as_bytes());
    }

    fn files(&self) -> Vec<(PathBuf, fs::Metadata)> {
        ["blocks", "proofs", "code", "sources", "calls", "ran"]
            .iter()
            .map(|kind| self.dir.join(kind))
            // What a link points at is not ours to count or to remove.
            .filter(|dir| is_own_dir(&self.dir) && is_own_dir(dir))
            .filter_map(|dir| fs::read_dir(dir).ok())
            .flatten()
            .flatten()
            .filter_map(|entry| Some((entry.path(), entry.metadata().ok()?)))
            .collect()
    }

    /// The bytes on disk.
    pub fn size(&self) -> u64 {
        self.files().iter().map(|(_, file)| file.len()).sum()
    }

    /// Removes the files written longest ago until at most `limit` bytes are
    /// left.
    fn trim(&self, limit: u64) {
        let mut files = self.files();
        let mut size: u64 = files.iter().map(|(_, file)| file.len()).sum();
        files.sort_by_key(|(_, file)| file.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        for (path, file) in files {
            if size <= limit {
                break;
            }
            if fs::remove_file(path).is_ok() {
                size -= file.len();
            }
        }
    }
}

fn proof_file(at: B256, account: Address) -> String {
    format!("proofs/{at}-{account:#x}.json")
}

fn proof_key(slot: &Value) -> Option<U256> {
    slot["key"].as_str()?.parse().ok()
}

fn call_file(to: Address, data: &[u8], at: B256) -> String {
    let digest = keccak256([to.as_slice(), at.as_slice(), data].concat());
    format!("calls/{digest}.json")
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ethm-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// The getters of a contract are run at the same time, and each proves
    /// its own slot of one account.
    #[test]
    fn proofs_kept_at_the_same_time_are_all_kept() {
        let dir = scratch("parallel");
        let store = Store::new(&dir);
        let proof = |slot: u8| json!({ "storageProof": [{ "key": format!("{slot:#x}") }] });
        std::thread::scope(|scope| {
            for slot in 1..=32 {
                let (store, proof) = (store.clone(), proof(slot).to_string());
                scope.spawn(move || {
                    store.keep_proof(Address::ZERO, B256::ZERO, proof.as_bytes());
                });
            }
        });
        let slots: Vec<U256> = (1..=32).map(U256::from).collect();
        assert!(store.proof(Address::ZERO, &slots, B256::ZERO).is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_is_kept_is_for_this_user_alone() {
        let dir = scratch("private");
        // A directory an older build made is closed too.
        fs::create_dir_all(dir.join("code")).unwrap();
        fs::set_permissions(dir.join("code"), fs::Permissions::from_mode(0o755)).unwrap();
        let store = Store::new(&dir);
        store.keep_code(B256::ZERO, &Bytes::from_static(&[1]));
        assert_eq!(mode(&dir.join("code")), 0o700);
        assert_eq!(mode(&dir.join(format!("code/{}.hex", B256::ZERO))), 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    /// The files of somebody else, reached through a link in the place of a
    /// directory of the store.
    #[test]
    fn a_link_is_neither_written_through_nor_cleaned_up() {
        let dir = scratch("link");
        let other = scratch("other");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("theirs"), [0; 100]).unwrap();
        symlink(&other, dir.join("code")).unwrap();
        let store = Store::new(&dir).bounded(1);
        store.keep_code(B256::ZERO, &Bytes::from_static(&[1]));
        assert_eq!(store.size(), 0);
        assert_eq!(fs::read_dir(&other).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(other).unwrap();
    }

    /// A daemon that runs for weeks opens its store once.
    #[test]
    fn the_limit_holds_while_the_store_is_open() {
        let dir = scratch("limit");
        let store = Store::new(&dir).bounded(10_000);
        for number in 0..100u8 {
            store.keep_code(B256::with_last_byte(number), &vec![number; 500].into());
        }
        let size = store.size();
        assert!((5_000..12_000).contains(&size), "{size} bytes are kept");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_call_is_an_answer_of_the_node_that_gave_it() {
        let dir = scratch("call");
        let store = Store::new(&dir);
        let (to, at, said) = (Address::ZERO, B256::ZERO, Bytes::from_static(&[7]));
        store.keep_call("https://one.example", to, &[1], at, &said);
        let read = |from| store.call(from, to, &[1], at);
        assert_eq!(read(Some("https://one.example")), Some(said.clone()));
        assert_eq!(read(Some("https://two.example")), None);
        // A recording is one node's answers already.
        assert_eq!(read(None), Some(said));
        fs::remove_dir_all(dir).unwrap();
    }
}
