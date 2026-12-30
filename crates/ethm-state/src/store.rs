//! Served bytes on disk.
//!
//! One layout serves two uses. A live [`State`](crate::State) keeps what it
//! fetched here, and [`FixtureBackend`](crate::FixtureBackend) reads the same
//! directory back. So a fixture is recorded by running `ethm` against a live
//! node, and it holds what the node said.
//!
//! ```text
//! HEAD                        {"latest": "0x…", "finalized": "0x…"}
//! blocks/<block hash>.json    header_rlp, and the parts when they were fetched
//! proofs/<block hash>-<account>.json   the `eth_getProof` answer
//! code/<code hash>.hex
//! sources/<code hash>.json    the source repository's answer
//! calls/<digest>.json         an `eth_call` and its result
//! ```
//!
//! What is read back is checked again by the reader, so a changed file is a
//! failed check and never a wrong answer.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use alloy_primitives::{Address, B256, Bytes, U256, hex, keccak256};
use serde_json::{Value, json};

use crate::backend::ServedBlock;

/// A directory of served bytes.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

/// A name for a file that is being written, so a reader never sees half.
static WRITES: AtomicU64 = AtomicU64::new(0);

impl Store {
    /// The store in `dir`. Nothing is created until something is kept.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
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
        let path = self.dir.join(file);
        let part = path.with_extension(format!(
            "part-{}-{}",
            std::process::id(),
            WRITES.fetch_add(1, Ordering::Relaxed)
        ));
        let written = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&part, bytes))
            .and_then(|()| fs::rename(&part, &path));
        if written.is_err() {
            let _ = fs::remove_file(&part);
        }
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

    pub(crate) fn header(&self, hash: B256) -> Option<Bytes> {
        let block = self.read_json(&format!("blocks/{hash}.json"))?;
        hex::decode(block["header_rlp"].as_str()?)
            .ok()
            .map(Bytes::from)
    }

    pub(crate) fn keep_header(&self, hash: B256, header_rlp: &Bytes) {
        let file = format!("blocks/{hash}.json");
        if !self.dir.join(&file).exists() {
            self.write(
                &file,
                json!({ "header_rlp": header_rlp }).to_string().as_bytes(),
            );
        }
    }

    pub(crate) fn block(&self, hash: B256) -> Option<ServedBlock> {
        let block = self.read_json(&format!("blocks/{hash}.json"))?;
        let part = |name: &str| {
            block
                .get(name)
                .filter(|part| !part.is_null())
                .and_then(|part| serde_json::to_vec(part).ok())
        };
        Some(ServedBlock {
            header_rlp: hex::decode(block["header_rlp"].as_str()?).ok()?.into(),
            change_list: part("change_list")?,
            transactions: part("transactions")?,
            receipts: part("receipts")?,
        })
    }

    pub(crate) fn keep_block(&self, hash: B256, block: &ServedBlock) {
        let part = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).unwrap_or(Value::Null);
        let whole = json!({
            "header_rlp": block.header_rlp,
            "change_list": part(&block.change_list),
            "transactions": part(&block.transactions),
            "receipts": part(&block.receipts),
        });
        self.write(&format!("blocks/{hash}.json"), whole.to_string().as_bytes());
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

    /// The proof of an account with the slots among `slots` it holds. The
    /// caller sees which are missing when it looks for them.
    pub(crate) fn proof(&self, account: Address, slots: &[U256], at: B256) -> Option<Vec<u8>> {
        let mut proof = self.read_json(&proof_file(at, account))?;
        let kept = proof["storageProof"].take();
        let wanted: Vec<&Value> = kept
            .as_array()?
            .iter()
            .filter(|slot| proof_key(slot).is_some_and(|key| slots.contains(&key)))
            .collect();
        proof["storageProof"] = json!(wanted);
        serde_json::to_vec(&proof).ok()
    }

    /// The proof of an account with all of `slots`, or nothing.
    pub(crate) fn whole_proof(
        &self,
        account: Address,
        slots: &[U256],
        at: B256,
    ) -> Option<Vec<u8>> {
        let proof = self.proof(account, slots, at)?;
        let read: Value = serde_json::from_slice(&proof).ok()?;
        let kept = read["storageProof"].as_array()?;
        slots
            .iter()
            .all(|slot| kept.iter().any(|kept| proof_key(kept) == Some(*slot)))
            .then_some(proof)
    }

    /// Keeps a proof beside the slots that were proven for the same account
    /// and block before.
    pub(crate) fn keep_proof(&self, account: Address, at: B256, proof: &[u8]) {
        let Ok(mut proof) = serde_json::from_slice::<Value>(proof) else {
            return;
        };
        let file = proof_file(at, account);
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

    pub(crate) fn call(&self, to: Address, data: &[u8], at: B256) -> Option<Bytes> {
        let call = self.read_json(&call_file(to, data, at))?;
        hex::decode(call["result"].as_str()?).ok().map(Bytes::from)
    }

    pub(crate) fn keep_call(&self, to: Address, data: &[u8], at: B256, result: &Bytes) {
        let call = json!({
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
        ["blocks", "proofs", "code", "sources", "calls"]
            .iter()
            .filter_map(|kind| fs::read_dir(self.dir.join(kind)).ok())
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
    pub fn trim(&self, limit: u64) {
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
