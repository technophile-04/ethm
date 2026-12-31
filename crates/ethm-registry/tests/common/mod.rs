//! What the tests of the registry share.
#![allow(dead_code, unreachable_pub)]

pub mod mirror;

use std::{
    fs,
    path::{Path, PathBuf},
    process,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
    time::Duration,
};

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_primitives::{Address, B256, Bytes, U256, b256};
use ethm_core::{BlockInput, ChangeList, TxView};
use ethm_registry::{Archive, LocalTree, Pinned, Registry, RegistryError};
use ethm_state::{
    BackendError, BlockId, Capabilities, FixtureBackend, Network, RecordedHead, ServedBlock, State,
    StateBackend, Store, Want,
};

/// An empty directory that is gone when the test is.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ethm-registry-{}-{count}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// The registry in it, read from disk with nothing remembered.
    pub fn read(&self) -> Result<Arc<Pinned>, RegistryError> {
        Registry::open(self.0.to_str().unwrap(), None, Path::new("/nowhere"))?.pinned()
    }

    /// The blocks in it, by the name of the file.
    pub fn blocks(&self) -> Vec<String> {
        let files = self.files().into_iter().map(|(name, _)| name);
        files.filter(|name| name.starts_with("blocks/")).collect()
    }

    /// Every file in it with its bytes.
    pub fn files(&self) -> Vec<(String, Vec<u8>)> {
        fn walk(dir: &Path, root: &Path, found: &mut Vec<(String, Vec<u8>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, found);
                } else {
                    let name = path.strip_prefix(root).unwrap().to_str().unwrap().into();
                    found.push((name, fs::read(&path).unwrap()));
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.0, &self.0, &mut found);
        found.sort();
        found
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

pub fn hash(text: &str) -> B256 {
    text.parse().unwrap()
}

/// A block that never ran, whose one transaction wrote these slots of an
/// account and shows nothing.
pub fn wrote(account: Address, slots: &[U256]) -> BlockInput {
    let mut slots = slots.to_vec();
    slots.sort();
    let change = StorageChange {
        block_access_index: BlockAccessIndex(1),
        new_value: U256::from(7),
    };
    let changes = AccountChanges {
        address: account,
        storage_changes: slots
            .into_iter()
            .map(|slot| SlotChanges {
                slot,
                changes: vec![change.clone()],
            })
            .collect(),
        ..Default::default()
    };
    let mut rlp = Vec::new();
    alloy_rlp::encode_list(&[changes], &mut rlp);
    let list = ChangeList::unverified(&rlp).unwrap();
    BlockInput::simulated(1, list, vec![TxView::default()])
}

/// Block 4,219,717 is the first of Hoodi whose header commits to its Change
/// List. The recording has it, the last one before it and the next one.
pub const LAST_BEFORE: B256 =
    b256!("553c36f941bb091b72634d1bdb723ab0ce5e22e8d6c49c0a03268441e45936a8");
pub const FIRST_AFTER: B256 =
    b256!("1ce1785636f6cdaaf0daf4a5e5e8a0103b7dfc91b5d89f3683d809c3fb82aa35");
pub const NEXT: B256 = b256!("52b367e664936854347091aee7660d38a899b0e8ef91cd6436c46ae44e66a854");

pub fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// The recorded fork, whose head a test moves.
pub struct Fork {
    pub dir: Scratch,
    pub chain: Arc<FixtureBackend>,
}

impl Fork {
    pub fn at(head: B256) -> Self {
        let dir = Scratch::new();
        copy(&fixtures().join("chains/hoodi-fork"), &dir.0);
        let chain = Arc::new(FixtureBackend::open(&dir.0, Network::Hoodi).unwrap());
        let fork = Self { dir, chain };
        fork.moves_to(head);
        fork
    }

    pub fn moves_to(&self, head: B256) {
        self.chain.set_heads(head, head);
    }

    /// The network, read from `backend`.
    pub fn state(&self, backend: Arc<dyn StateBackend>) -> State {
        State::new(
            Network::Hoodi,
            backend,
            Arc::new(RecordedHead(self.chain.clone())),
            self.chain.clone(),
            Store::new("/nowhere"),
        )
    }

    /// The archive of it in `tree`, filled from `backends`.
    pub fn archive<'a>(
        &self,
        tree: &'a LocalTree,
        backends: Vec<Arc<dyn StateBackend>>,
    ) -> Archive<'a> {
        Archive::new(
            tree,
            Network::Hoodi,
            backends,
            Arc::new(RecordedHead(self.chain.clone())),
            Store::new("/nowhere"),
        )
    }
}

/// A node that has some blocks of another one, or serves them changed.
pub struct Partly {
    pub node: Arc<FixtureBackend>,
    pub name: &'static str,
    pub serves: fn(B256, ServedBlock) -> Option<ServedBlock>,
    /// The block it says is there, whatever number it is asked for.
    pub says: Option<B256>,
    /// Whether it is a running node, whose answers are kept on disk.
    pub live: bool,
    /// The state it says is too old for it.
    pub refuses: fn(&Want) -> bool,
    /// How often it said so.
    pub refused: AtomicUsize,
}

impl Partly {
    fn has(&self, want: &Want) -> Result<(), BackendError> {
        if (self.refuses)(want) {
            self.refused.fetch_add(1, Ordering::Relaxed);
            return Err(BackendError::TooOld("historical state".into()));
        }
        Ok(())
    }
}

impl StateBackend for Partly {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            name: self.name.into(),
            live: self.live,
        }
    }
    fn head(&self) -> Result<B256, BackendError> {
        self.node.head()
    }
    fn header(&self, id: BlockId) -> Result<Bytes, BackendError> {
        match (id, self.says) {
            (BlockId::Hash(_), _) | (_, None) => self.node.header(id),
            (_, Some(hash)) => self.node.header(BlockId::Hash(hash)),
        }
    }
    fn block(&self, hash: B256) -> Result<ServedBlock, BackendError> {
        (self.serves)(hash, self.node.block(hash)?)
            .ok_or_else(|| BackendError::NotFound("pruned history unavailable".into()))
    }
    fn proof(&self, account: Address, slots: &[U256], at: B256) -> Result<Vec<u8>, BackendError> {
        let wanted = slots.to_vec();
        self.has(&Want::Proof {
            account,
            slots: wanted,
            at,
        })?;
        self.node.proof(account, slots, at)
    }
    fn code(&self, code_hash: B256, holder: Address, at: B256) -> Result<Bytes, BackendError> {
        self.has(&Want::Code { holder, at })?;
        self.node.code(code_hash, holder, at)
    }
    fn call(&self, to: Address, data: &[u8], at: B256) -> Result<Bytes, BackendError> {
        self.node.call(to, data, at)
    }
    fn block_of(&self, transaction: B256) -> Result<Option<B256>, BackendError> {
        self.node.block_of(transaction)
    }
    fn subscribe(&self, after: B256, wait: Duration) -> Result<B256, BackendError> {
        self.node.subscribe(after, wait)
    }
}
