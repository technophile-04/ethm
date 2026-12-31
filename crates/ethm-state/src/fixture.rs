//! A recorded chain on disk, as a backend.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use alloy_consensus::Header;
use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_rlp::Decodable;
use ethm_core::wire;

use crate::{
    backend::{BackendError, BlockId, Capabilities, ServedBlock, StateBackend},
    network::Network,
    source::SourceRepo,
    store::Store,
};

/// How often a waiting reader looks at `HEAD` again.
const POLL: Duration = Duration::from_millis(20);

/// A backend over a [`Store`] with a `HEAD` file.
///
/// The chain is the parents of the latest block in `HEAD`, so moving the
/// head is a new block and pointing it at a sibling is a reorg. `HEAD` is
/// read again on every request, so a test can do both under a running
/// daemon.
pub struct FixtureBackend {
    store: Store,
    /// Headers by hash. A header never changes, so none is read twice.
    headers: Mutex<HashMap<B256, (Bytes, Header)>>,
}

impl FixtureBackend {
    /// Opens the recording in `dir`, which must say in `recording.json` that
    /// it is of `network`. Its blocks would pass their checks under another
    /// name too, and then the answer would be about the wrong chain.
    pub fn open(dir: impl Into<PathBuf>, network: Network) -> Result<Self, BackendError> {
        let fixture = Self {
            store: Store::new(dir),
            headers: Mutex::default(),
        };
        let of = fixture
            .store
            .recorded_network()
            .ok_or_else(|| missing("a recording.json that names its `network`"))?;
        if of != network.name() {
            return Err(missing(&format!("{network}, it is of {of}")));
        }
        fixture.heads()?;
        Ok(fixture)
    }

    /// The latest and the finalized block of the recording.
    pub fn heads(&self) -> Result<(B256, B256), BackendError> {
        self.store
            .heads()
            .ok_or_else(|| missing("a HEAD file with `latest` and `finalized`"))
    }

    /// Makes `latest` the head and `finalized` the final block.
    pub fn set_heads(&self, latest: B256, finalized: B256) {
        self.store.keep_heads(latest, finalized);
    }

    /// Adds a block that no chain has: a child of `parent` with no
    /// transactions and the given `eth_getBlockAccessList` answer. Its header
    /// commits to that list, so it passes every check a real block passes.
    /// `tag` goes into the header, so two blocks can differ in nothing else.
    ///
    /// The state root is the parent's, so state proofs hold only for a block
    /// with an empty list.
    pub fn add_child(
        &self,
        parent: B256,
        change_list: &[u8],
        tag: &str,
    ) -> Result<B256, BackendError> {
        let (_, parent_header) = self.read(parent)?;
        let list = wire::change_list_rlp(change_list)
            .map_err(|error| missing(&format!("a change list: {error}")))?;
        let empty = alloy_consensus::constants::EMPTY_ROOT_HASH;
        let header = Header {
            parent_hash: parent,
            number: parent_header.number + 1,
            timestamp: parent_header.timestamp + 12,
            transactions_root: empty,
            receipts_root: empty,
            extra_data: Bytes::copy_from_slice(tag.as_bytes()),
            block_access_list_hash: Some(keccak256(&list)),
            ..parent_header
        };
        let header_rlp = Bytes::from(alloy_rlp::encode(&header));
        let hash = keccak256(&header_rlp);
        self.store.keep_block(
            hash,
            &ServedBlock {
                header_rlp,
                change_list: change_list.into(),
                transactions: b"[]".into(),
                receipts: b"[]".into(),
            },
        );
        Ok(hash)
    }

    fn read(&self, hash: B256) -> Result<(Bytes, Header), BackendError> {
        let mut headers = self.headers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = headers.get(&hash) {
            return Ok(known.clone());
        }
        let rlp = self
            .store
            .header(hash)
            .ok_or_else(|| missing(&format!("block {hash}")))?;
        let header = Header::decode(&mut rlp.as_ref())
            .map_err(|error| missing(&format!("a readable header for block {hash}: {error}")))?;
        headers.insert(hash, (rlp.clone(), header.clone()));
        Ok((rlp, header))
    }

    /// The block of this number on the chain that ends at the head.
    fn canonical(&self, number: u64) -> Result<B256, BackendError> {
        let mut at = self.head()?;
        loop {
            let (_, header) = self
                .read(at)
                .map_err(|_| missing(&format!("block {number}")))?;
            match header.number.cmp(&number) {
                std::cmp::Ordering::Equal => return Ok(at),
                std::cmp::Ordering::Greater => at = header.parent_hash,
                std::cmp::Ordering::Less => return Err(missing(&format!("block {number}"))),
            }
        }
    }
}

fn missing(what: &str) -> BackendError {
    BackendError::NotFound(format!("the recording does not hold {what}"))
}

impl StateBackend for FixtureBackend {
    fn capabilities(&self) -> Capabilities {
        let dir = self.store.dir();
        let name = dir.file_name().unwrap_or(dir.as_os_str());
        Capabilities {
            name: format!("recording {}", name.to_string_lossy()),
            live: false,
        }
    }

    fn head(&self) -> Result<B256, BackendError> {
        Ok(self.heads()?.0)
    }

    fn header(&self, id: BlockId) -> Result<Bytes, BackendError> {
        let hash = match id {
            BlockId::Latest => self.heads()?.0,
            BlockId::Finalized => self.heads()?.1,
            BlockId::Number(number) => self.canonical(number)?,
            BlockId::Hash(hash) => hash,
        };
        Ok(self.read(hash)?.0)
    }

    fn block(&self, hash: B256) -> Result<ServedBlock, BackendError> {
        self.store
            .block(hash)
            .ok_or_else(|| missing(&format!("the change list of block {hash}")))
    }

    fn change_list(&self, hash: B256) -> Result<Vec<u8>, BackendError> {
        self.store
            .change_list(hash)
            .ok_or_else(|| missing(&format!("the change list of block {hash}")))
    }

    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Result<Vec<u8>, BackendError> {
        // An empty block has its parent's state, and so its parent's proofs.
        let mut at = at;
        loop {
            if let Some(proof) = self.store.proof(account, slots, at) {
                return Ok(proof);
            }
            let (_, header) = self.read(at)?;
            match self.read(header.parent_hash) {
                Ok((_, parent)) if parent.state_root == header.state_root => {
                    at = header.parent_hash;
                }
                _ => {
                    return Err(missing(&format!(
                        "a state proof of {account} with {} slots at block {}",
                        slots.len(),
                        header.number
                    )));
                }
            }
        }
    }

    fn code(&self, code_hash: B256, _: Address, _: B256) -> Result<Bytes, BackendError> {
        self.store
            .code(code_hash)
            .ok_or_else(|| missing(&format!("the code {code_hash}")))
    }

    fn call(&self, to: Address, data: &[u8], at: B256) -> Result<Bytes, BackendError> {
        self.store
            .call(None, to, data, at)
            .ok_or_else(|| missing(&format!("that call to {to}")))
    }

    fn block_of(&self, transaction: B256) -> Result<Option<B256>, BackendError> {
        self.store
            .blocks()
            .into_iter()
            .find(|hash| {
                self.store
                    .block(*hash)
                    .and_then(|block| wire::transactions_2718(&block.transactions).ok())
                    .is_some_and(|txs| txs.iter().any(|tx| keccak256(tx) == transaction))
            })
            .map(Some)
            .ok_or_else(|| missing(&format!("transaction {transaction}")))
    }

    fn subscribe(&self, after: B256, wait: Duration) -> Result<B256, BackendError> {
        let until = Instant::now() + wait;
        loop {
            let head = self.head()?;
            let left = until.saturating_duration_since(Instant::now());
            if head != after || left.is_zero() {
                return Ok(head);
            }
            thread::sleep(left.min(POLL));
        }
    }
}

/// The sources a recording holds. One it does not hold was not verified when
/// it was recorded.
impl SourceRepo for FixtureBackend {
    fn fetch(&self, _: u64, _: Address, code_hash: B256) -> Result<Option<Vec<u8>>, BackendError> {
        Ok(self.store.source(code_hash))
    }
}
