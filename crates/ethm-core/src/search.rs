//! The key search: for each written slot, a path that hashes to it.
//!
//! A mapping slot is `keccak256(key ‖ position)`, and the chain publishes the
//! slot and never the key. The search takes keys the block itself shows
//! (addresses, log topics, calldata words) and positions a compiler would
//! choose, hashes them, and keeps every path whose hash is a written slot.
//! A path is only ever kept because its hash was recomputed, so a wrong
//! candidate costs time and never produces a wrong place. A slot with no
//! hash on the way to it, such as a constant an account's code names, gets
//! no path here: the constant says where to look and is no place by itself.
//!
//! One hash has two readings: `keccak256(a ‖ b)` is key `a` at position `b`
//! in Solidity and key `b` at position `a` in Vyper. With no layout the
//! search reads every hash as Solidity does, and tries Vyper's order only
//! for what that left open. A layout knows its own order, so its account is
//! searched in that order.
//!
//! The bounds below are **profile 1**. They are counts, never time, so two
//! machines stop at the same place and give the same bytes. They are part of
//! the stream format: changing one bumps [`FORMAT`](crate::FORMAT).
//!
//! Measured with `cargo xtask bench` on twelve mainnet blocks (26,741,812 to
//! 26,741,889, every seventh; 12,913 storage writes to 10,068 distinct
//! slots), with no layout and no hint:
//!
//! | | behind a checked hash | at a fixed slot | no place |
//! |---|---|---|---|
//! | block data only | 70.56% | 21.37% | 8.07% |
//! | with contract code | 71.01% | 21.37% | 7.63% |
//!
//! A fixed slot is a slot number below 2^32. It has no hash to check, so
//! without a layout it is still a Dark Write: the first column is the
//! `located` share. What stays without a
//! place is mostly keys a block does not show: hashes of packed fields that
//! only the protocol's own code can rebuild, and namespace positions absent
//! from the code given.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::String,
    vec::Vec,
};

use alloy_primitives::{Address, Bytes, U256, keccak256};
use ethm_eip8317::{
    BytesKeyEnc, Erc1967Role, HashOrder, Layout, Root, SlotPath, ValueKind, hash_key, hash_slot,
    hash_word_key,
};

use crate::{
    input::BlockInput,
    sets::{LayoutSet, Prestate},
};

// Profile 1. Every bound is a count.

/// A slot below this is a fixed position and never a search target.
const FIXED_BELOW: u64 = 1 << 32;
/// Mapping positions tried for every key: 0 to 63.
const BASES: u64 = 64;
/// How far past a hash a value may sit: the slots of one struct.
const STRUCT_SPAN: u64 = 24;
/// Positions tried as dynamic arrays: 0 to 31.
const ARRAY_BASES: u64 = 32;
/// How far into an array's data an element may sit.
const ARRAY_SPAN: u64 = 1 << 24;
/// Integers tried as keys at every position: 0 to 255.
const SMALL_KEYS: u64 = 256;
/// Keys taken from one transaction.
const TX_KEYS: usize = 512;
/// 32-byte words taken from one log's data.
const LOG_WORDS: usize = 16;
/// 32-byte words taken from calldata, after the selector.
const CALLDATA_WORDS: usize = 64;
/// Calldata bytes scanned for packed 20-byte addresses.
const PACKED_SCAN: usize = 4096;
/// Values written in the transaction that are tried as keys.
const WRITTEN_KEYS: usize = 32;
/// Byte strings taken from one transaction as `string` or `bytes` keys.
const BLOBS: usize = 4;
/// The longest such byte string.
const BLOB_BYTES: usize = 256;
/// Keys and positions tried as the two levels of a nested mapping.
const PAIR_KEYS: usize = 24;
const PAIR_BASES: u64 = 32;
/// Keys and positions paired with the accounts a transaction may have
/// read: the ones it changed, and the ones the Change List ties to no
/// transaction.
const ACCOUNT_PAIR_KEYS: usize = 6;
const ACCOUNT_PAIR_BASES: u64 = 12;
/// Keys and positions tried as three nested levels.
const TRIPLE_KEYS: usize = 10;
const TRIPLE_BASES: u64 = 8;
/// A confirmed struct is explored this deep, with this many of its
/// transactions' keys and these small integers at each of its slots.
const DEEP_LEVELS: u8 = 3;
const DEEP_KEYS: usize = 32;
const DEEP_TXS: usize = 2;
const DEEP_SMALL: u64 = 16;
/// Structs explored in one block.
const DEEP_PARENTS: usize = 1024;
/// Small signed integers a transaction shows are swept this far each way,
/// which finds the ticks a swap crossed.
const SWEEP_RADIUS: u64 = 512;
const SWEEP_SEEDS: usize = 4;
/// Positions swept for a transaction, and struct slots swept for a struct.
const SWEEP_BASES: u64 = 8;
const SWEEP_OFFSETS: u64 = 8;
/// The largest magnitude that counts as a small signed integer: an `int24`.
const SWEEP_LIMIT: u64 = 1 << 23;
/// 32-byte constants read from an account's code as possible positions, and
/// the struct slots tried after each.
const CODE_CONSTS: usize = 16;
const CODE_OFFSETS: u64 = 4;
const CODE_KEYS: usize = 32;
const CODE_PAIR_KEYS: usize = 12;
/// With a layout: its mapping roots, the keys tried at each, and the largest
/// key type whose whole range is tried.
const LAYOUT_ROOTS: usize = 32;
const LAYOUT_KEYS: usize = 24;
const LAYOUT_RANGE_BYTES: u8 = 2;

/// Namespaces whose position is a hash of a fixed string, with the struct
/// slots that hold mappings. The list is part of the format.
const NAMESPACES: [(&str, &[u64]); 8] = [
    ("openzeppelin.storage.ERC20", &[0, 1]),
    ("openzeppelin.storage.ERC721", &[2, 3, 4, 5]),
    ("openzeppelin.storage.ERC1155", &[0, 1]),
    ("openzeppelin.storage.AccessControl", &[0]),
    ("openzeppelin.storage.Nonces", &[0]),
    ("openzeppelin.storage.ERC721Enumerable", &[0, 1, 3]),
    ("openzeppelin.storage.ERC4626", &[0]),
    ("openzeppelin.storage.Votes", &[0, 1]),
];

/// Namespaces and fixed-string slots that hold plain values.
const NAMESPACE_ROOTS: [&str; 6] = [
    "openzeppelin.storage.Ownable",
    "openzeppelin.storage.Ownable2Step",
    "openzeppelin.storage.Pausable",
    "openzeppelin.storage.ReentrancyGuard",
    "openzeppelin.storage.Initializable",
    "openzeppelin.storage.EIP712",
];
const KECCAK_ROOTS: [&str; 4] = [
    "org.zeppelinos.proxy.implementation",
    "org.zeppelinos.proxy.admin",
    "org.zeppelinos.proxy.owner",
    "diamond.standard.diamond.storage",
];

/// What the search found. Every path in it has a hashing step and evaluates
/// to its slot, so a Fact that takes one has a place a reader can check.
#[derive(Default)]
pub(crate) struct Found {
    /// By slot alone: the same key at the same position gives the same slot
    /// in every account.
    paths: BTreeMap<U256, SlotPath>,
    /// Paths that hold for one account, found through its own layout. They
    /// win.
    guided: BTreeMap<(Address, U256), SlotPath>,
}

impl Found {
    pub(crate) fn path(&self, account: Address, slot: U256) -> Option<&SlotPath> {
        self.guided
            .get(&(account, slot))
            .or_else(|| self.paths.get(&slot))
    }

    /// Keeps `path` as the place of `slot`, for one account or for all, and
    /// says whether it did. This is the one rule of the search: a path is
    /// kept because it hashes to the slot, and for no other reason. A bare
    /// slot number has no hash, so it proves nothing and is never kept.
    fn place(&mut self, account: Option<Address>, slot: U256, path: SlotPath) -> bool {
        if !path.has_hash_step() || path.eval() != slot {
            return false;
        }
        match account {
            Some(account) => self.guided.insert((account, slot), path),
            None => self.paths.insert(slot, path),
        };
        true
    }
}

fn word(address: Address) -> U256 {
    U256::from_be_slice(address.as_slice())
}

fn words(bytes: &[u8], limit: usize) -> impl Iterator<Item = U256> + '_ {
    bytes.chunks_exact(32).take(limit).map(U256::from_be_slice)
}

/// Every slot the block read or wrote, sorted, with a coarse filter in front
/// so that almost every hash is dismissed without a search.
struct Touched {
    slots: Vec<U256>,
    /// Whether the slot was written, and by which accounts it was touched.
    written: Vec<bool>,
    accounts: Vec<Vec<u32>>,
    /// One bit per value of a slot's top 16 bits.
    filter: Vec<u64>,
}

impl Touched {
    fn new(input: &BlockInput) -> Self {
        let mut all: BTreeMap<U256, (bool, Vec<u32>)> = BTreeMap::new();
        for (position, account) in input.change_list().accounts().iter().enumerate() {
            let position = position as u32;
            for change in &account.storage_changes {
                let entry = all.entry(change.slot).or_default();
                entry.0 = true;
                entry.1.push(position);
            }
            for slot in &account.storage_reads {
                all.entry(*slot).or_default().1.push(position);
            }
        }
        let mut touched = Self {
            slots: Vec::with_capacity(all.len()),
            written: Vec::with_capacity(all.len()),
            accounts: Vec::with_capacity(all.len()),
            filter: alloc::vec![0; 1024],
        };
        for (slot, (written, accounts)) in all {
            // A fixed position is where a hash is added to, never its result.
            if slot < U256::from(FIXED_BELOW) {
                continue;
            }
            let top = Self::top(slot);
            touched.filter[top / 64] |= 1 << (top % 64);
            touched.slots.push(slot);
            touched.written.push(written);
            touched.accounts.push(accounts);
        }
        touched
    }

    fn top(slot: U256) -> usize {
        (slot.as_limbs()[3] >> 48) as usize
    }

    /// The touched slots in `hash..hash + span`, as positions.
    fn near(&self, hash: U256, span: u64) -> core::ops::Range<usize> {
        let end = hash.wrapping_add(U256::from(span));
        let (low, high) = (Self::top(hash), Self::top(end));
        let maybe = |top: usize| self.filter[top / 64] & (1 << (top % 64)) != 0;
        if !maybe(low) && !maybe(high) {
            return 0..0;
        }
        let from = self.slots.partition_point(|slot| *slot < hash);
        let mut to = from;
        while to < self.slots.len() && self.slots[to] - hash < U256::from(span) {
            to += 1;
        }
        from..to
    }
}

/// A slot that some mapping value starts at, shown by a touched slot right
/// after it. Its own slots may hold further mappings.
struct Parent {
    slot: U256,
    path: SlotPath,
    order: HashOrder,
    /// Keys in the path so far.
    level: u8,
    /// The transactions whose keys led here.
    txs: Vec<u32>,
    /// The accounts that touched it.
    accounts: Vec<u32>,
}

struct Search<'a> {
    input: &'a BlockInput,
    touched: Touched,
    found: Found,
    /// Written slots with no path yet, per account position.
    open: Vec<BTreeSet<U256>>,
    parents: Vec<Parent>,
    seen_parents: BTreeSet<U256>,
}

impl Search<'_> {
    /// Keeps `path` for every open written slot in `hash..hash + span`, and
    /// says which accounts touched anything there.
    fn probe(
        &mut self,
        hash: U256,
        span: u64,
        path: impl Fn(U256) -> SlotPath,
    ) -> Option<Vec<u32>> {
        let range = self.touched.near(hash, span);
        if range.is_empty() {
            return None;
        }
        let mut accounts = Vec::new();
        for position in range {
            let slot = self.touched.slots[position];
            for account in &self.touched.accounts[position] {
                if !accounts.contains(account) {
                    accounts.push(*account);
                }
            }
            if !self.touched.written[position] || self.found.paths.contains_key(&slot) {
                continue;
            }
            if self.found.place(None, slot, path(slot - hash)) {
                for account in &self.touched.accounts[position] {
                    self.open[*account as usize].remove(&slot);
                }
            }
        }
        Some(accounts)
    }

    /// One mapping level: `key` at `base`, where `base` is the slot of
    /// `path`. A touched slot right after the hash makes it a parent.
    fn level(
        &mut self,
        key: U256,
        base: U256,
        path: &SlotPath,
        order: HashOrder,
        level: u8,
        txs: &[u32],
    ) {
        let hash = hash_word_key(base, key, order);
        let Some(accounts) = self.probe(hash, STRUCT_SPAN, |offset| {
            path.clone().word_key(key, order).plus(offset)
        }) else {
            return;
        };
        if level < DEEP_LEVELS
            && self.parents.len() < DEEP_PARENTS
            && self.seen_parents.insert(hash)
        {
            self.parents.push(Parent {
                slot: hash,
                path: path.clone().word_key(key, order),
                order,
                level,
                txs: txs.to_vec(),
                accounts,
            });
        }
    }

    fn any_open(&self, accounts: &[u32]) -> bool {
        accounts
            .iter()
            .any(|account| !self.open[*account as usize].is_empty())
    }
}

/// The keys a block shows, each once, with the transactions that show it.
struct Keys {
    all: Vec<U256>,
    index: BTreeMap<U256, u32>,
    /// Per transaction, positions in `all`, in the order they were found.
    by_tx: Vec<Vec<u32>>,
    /// The first transactions that show each key.
    txs_of: Vec<Vec<u32>>,
    /// Keys of the whole block: its accounts, small integers, its number and
    /// its time.
    block: Vec<u32>,
    /// Byte strings per transaction.
    blobs: Vec<Vec<Bytes>>,
    /// Small signed integers per transaction.
    seeds: Vec<Vec<U256>>,
    /// The accounts the Change List says each transaction changed.
    changed: Vec<Vec<U256>>,
}

impl Keys {
    fn add(&mut self, key: U256) -> u32 {
        if let Some(position) = self.index.get(&key) {
            return *position;
        }
        let position = self.all.len() as u32;
        self.all.push(key);
        self.txs_of.push(Vec::new());
        self.index.insert(key, position);
        position
    }

    fn collect(input: &BlockInput) -> Self {
        let mut keys = Self {
            all: Vec::new(),
            index: BTreeMap::new(),
            by_tx: Vec::new(),
            txs_of: Vec::new(),
            block: Vec::new(),
            blobs: Vec::new(),
            seeds: Vec::new(),
            changed: Vec::new(),
        };
        let accounts = input.change_list().accounts();
        let known: BTreeSet<Address> = accounts.iter().map(|account| account.address).collect();

        // What the Change List ties to one transaction.
        let mut senders: BTreeMap<u64, Vec<Address>> = BTreeMap::new();
        let mut changed: BTreeMap<u64, Vec<Address>> = BTreeMap::new();
        let mut written: BTreeMap<u64, Vec<U256>> = BTreeMap::new();
        for account in accounts {
            for change in &account.nonce_changes {
                senders
                    .entry(change.block_access_index.0)
                    .or_default()
                    .push(account.address);
            }
            let mut touched_at: BTreeSet<u64> = BTreeSet::new();
            touched_at.extend(
                account
                    .balance_changes
                    .iter()
                    .map(|c| c.block_access_index.0),
            );
            touched_at.extend(account.code_changes.iter().map(|c| c.block_access_index.0));
            for slot in &account.storage_changes {
                for change in &slot.changes {
                    touched_at.insert(change.block_access_index.0);
                    written
                        .entry(change.block_access_index.0)
                        .or_default()
                        .push(change.new_value);
                }
            }
            for idx in touched_at {
                changed.entry(idx).or_default().push(account.address);
            }
        }

        for (position, tx) in input.txs().iter().enumerate() {
            let idx = position as u64 + 1;
            let mut list: Vec<U256> = Vec::new();
            let mut blobs: Vec<Bytes> = Vec::new();
            let mut seeds: Vec<U256> = Vec::new();
            let mut visible: Vec<U256> = Vec::new();

            // Who sent it, who it calls.
            list.extend(senders.get(&idx).into_iter().flatten().map(|a| word(*a)));
            list.extend(tx.to.map(word));
            // What it logged.
            for log in &tx.logs {
                list.push(word(log.address));
                list.extend(
                    log.topics
                        .iter()
                        .skip(1)
                        .map(|topic| U256::from_be_bytes(topic.0)),
                );
            }
            for log in &tx.logs {
                visible.extend(words(&log.data, LOG_WORDS));
                seeds.extend(
                    log.topics
                        .iter()
                        .skip(1)
                        .map(|topic| U256::from_be_bytes(topic.0)),
                );
                seeds.extend(words(&log.data, LOG_WORDS));
                blobs_in(&log.data, &mut blobs);
            }
            // What it was called with.
            let arguments = tx.input.get(4..).unwrap_or_default();
            visible.extend(words(arguments, CALLDATA_WORDS));
            blobs_in(arguments, &mut blobs);
            list.extend(visible.iter().copied());
            // Addresses packed into calldata with no padding.
            let scan = &tx.input[..tx.input.len().min(PACKED_SCAN)];
            for window in scan.windows(20) {
                let address = Address::from_slice(window);
                if known.contains(&address) {
                    list.push(word(address));
                }
            }
            // What the Change List says it touched and wrote.
            list.extend(changed.get(&idx).into_iter().flatten().map(|a| word(*a)));
            list.extend(
                written
                    .get(&idx)
                    .into_iter()
                    .flatten()
                    .take(WRITTEN_KEYS)
                    .copied(),
            );
            // Where it sits.
            list.push(U256::from(input.number()));
            list.push(U256::from(input.timestamp()));
            list.push(U256::from(position));
            // Parts of a visible word: an address in its high or low bytes,
            // a half word.
            for value in &visible {
                if *value >> 160 != U256::ZERO {
                    list.push(*value >> 96);
                    list.push(*value & (U256::MAX >> 96));
                    list.push(*value >> 128);
                    list.push(*value & (U256::MAX >> 128));
                }
            }
            // Hashes of what is visible: a log's whole data, the arguments,
            // two words side by side, a byte string.
            for log in &tx.logs {
                if log.data.len() > 32 {
                    list.push(U256::from_be_bytes(keccak256(&log.data).0));
                }
                for pair in log.data.chunks_exact(64).take(LOG_WORDS / 2) {
                    list.push(U256::from_be_bytes(keccak256(pair).0));
                }
            }
            if arguments.len() > 32 {
                list.push(U256::from_be_bytes(keccak256(arguments).0));
            }
            for pair in arguments.windows(64).step_by(32).take(LOG_WORDS) {
                list.push(U256::from_be_bytes(keccak256(pair).0));
            }
            for blob in &blobs {
                list.push(U256::from_be_bytes(keccak256(blob).0));
            }

            let mut ordered = Vec::new();
            for key in list {
                let at = keys.add(key);
                if !ordered.contains(&at) && ordered.len() < TX_KEYS {
                    ordered.push(at);
                    let txs = &mut keys.txs_of[at as usize];
                    if txs.len() < DEEP_TXS {
                        txs.push(position as u32);
                    }
                }
            }
            keys.changed.push(
                changed
                    .get(&idx)
                    .into_iter()
                    .flatten()
                    .map(|a| word(*a))
                    .collect(),
            );
            keys.by_tx.push(ordered);
            keys.blobs.push(blobs);
            let limit = U256::from(SWEEP_LIMIT);
            let mut small: Vec<U256> = Vec::new();
            for seed in seeds {
                let magnitude = if seed.bit(255) {
                    U256::ZERO.wrapping_sub(seed)
                } else {
                    seed
                };
                let fits = magnitude < limit && magnitude >= U256::from(SMALL_KEYS);
                if fits && !small.contains(&seed) && small.len() < SWEEP_SEEDS {
                    small.push(seed);
                }
            }
            keys.seeds.push(small);
        }

        for account in accounts {
            let at = keys.add(word(account.address));
            keys.block.push(at);
        }
        for small in 0..SMALL_KEYS {
            let at = keys.add(U256::from(small));
            keys.block.push(at);
        }
        for field in [input.number(), input.timestamp()] {
            let at = keys.add(U256::from(field));
            keys.block.push(at);
        }
        keys
    }

    fn of_tx(&self, tx: u32, limit: usize) -> impl Iterator<Item = U256> + '_ {
        self.by_tx[tx as usize]
            .iter()
            .take(limit)
            .map(|at| self.all[*at as usize])
    }
}

/// Byte strings as the ABI lays them out: a length word and then that many
/// bytes.
fn blobs_in(data: &[u8], out: &mut Vec<Bytes>) {
    for (position, length) in words(data, CALLDATA_WORDS).enumerate() {
        if out.len() >= BLOBS {
            return;
        }
        let Ok(length) = usize::try_from(length) else {
            continue;
        };
        let start = (position + 1) * 32;
        if (1..=BLOB_BYTES).contains(&length)
            && let Some(blob) = data.get(start..start + length)
        {
            let blob = Bytes::copy_from_slice(blob);
            if !out.contains(&blob) {
                out.push(blob);
            }
        }
    }
}

/// The 32-byte constants a contract pushes, which is where a namespace base
/// shows in code.
fn constants(code: &[u8]) -> Vec<U256> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < code.len() && found.len() < CODE_CONSTS {
        let op = code[at];
        if (0x60..=0x7f).contains(&op) {
            let size = usize::from(op - 0x5f);
            if size == 32
                && let Some(operand) = code.get(at + 1..at + 33)
            {
                let value = U256::from_be_slice(operand);
                // A low value is a number, a high one a mask.
                let plain = value >> 128 != U256::ZERO && value.count_zeros() > 64;
                if plain && !found.contains(&value) {
                    found.push(value);
                }
            }
            at += size;
        }
        at += 1;
    }
    found
}

/// Fixed positions a mapping may sit at: the low positions, then the
/// namespaced ones.
fn bases() -> Vec<(U256, SlotPath)> {
    let mut bases: Vec<(U256, SlotPath)> = (0..BASES)
        .map(|base| (U256::from(base), SlotPath::slot(U256::from(base))))
        .collect();
    for (id, offsets) in NAMESPACES {
        let root = SlotPath::at(Root::Erc7201(String::from(id)));
        for offset in offsets {
            let path = root.clone().plus(U256::from(*offset));
            bases.push((path.eval(), path));
        }
    }
    bases
}

/// The hash orders, in the order they are searched. `keccak256(a ‖ b)` is
/// key `a` at position `b` in Solidity and key `b` at position `a` in Vyper,
/// and the hash cannot tell the two apart. With no layout a mapping is read
/// as Solidity's, so everything is tried in Solidity's order before anything
/// is tried in Vyper's.
const ORDERS: [HashOrder; 2] = [HashOrder::KeySlot, HashOrder::SlotKey];

/// Runs profile 1 over one block.
pub(crate) fn search(input: &BlockInput, layouts: &LayoutSet, prestate: &Prestate) -> Found {
    let accounts = input.change_list().accounts();
    let touched = Touched::new(input);
    let mut open: Vec<BTreeSet<U256>> = alloc::vec![BTreeSet::new(); accounts.len()];
    for (position, slot) in touched.slots.iter().enumerate() {
        if touched.written[position] {
            for account in &touched.accounts[position] {
                open[*account as usize].insert(*slot);
            }
        }
    }
    let mut search = Search {
        input,
        touched,
        found: Found::default(),
        open,
        parents: Vec::new(),
        seen_parents: BTreeSet::new(),
    };
    if search.touched.slots.is_empty() {
        return search.found;
    }
    let keys = Keys::collect(input);
    let bases = bases();

    // 1. Slots at a hash of a fixed string, and values right after them.
    let mut fixed: Vec<SlotPath> = Erc1967Role::ALL
        .into_iter()
        .map(|role| SlotPath::at(Root::Erc1967(role)))
        .collect();
    for id in NAMESPACE_ROOTS
        .iter()
        .chain(NAMESPACES.iter().map(|(id, _)| id))
    {
        fixed.push(SlotPath::at(Root::Erc7201(String::from(*id))));
    }
    for id in KECCAK_ROOTS {
        fixed.push(SlotPath::at(Root::Keccak(String::from(id))));
    }
    for path in fixed {
        search.probe(path.eval(), STRUCT_SPAN, |offset| path.clone().plus(offset));
    }

    // 2. Dynamic arrays at low positions.
    for base in 0..ARRAY_BASES {
        let base = U256::from(base);
        search.probe(hash_slot(base), ARRAY_SPAN, |offset| {
            SlotPath::slot(base).deref().plus(offset)
        });
    }

    // What each transaction wrote.
    let mut writers: Vec<Vec<u32>> = alloc::vec![Vec::new(); input.txs().len()];
    for (position, account) in accounts.iter().enumerate() {
        for slot in &account.storage_changes {
            for change in &slot.changes {
                let idx = change.block_access_index.0;
                if let Some(list) = idx
                    .checked_sub(1)
                    .and_then(|tx| writers.get_mut(tx as usize))
                    && !list.contains(&(position as u32))
                {
                    list.push(position as u32);
                }
            }
        }
    }
    // Accounts the Change List ties to no transaction: they were read, and
    // any transaction may be the one that read them.
    let untied: Vec<U256> = accounts
        .iter()
        .filter(|account| {
            account.storage_changes.is_empty()
                && account.balance_changes.is_empty()
                && account.nonce_changes.is_empty()
                && account.code_changes.is_empty()
        })
        .map(|account| word(account.address))
        .collect();

    // 3 to 7 run once per hash order, and the whole of Solidity's order
    // comes before any of Vyper's. See `ORDERS`.
    let mut explored = 0;
    for order in ORDERS {
        let solidity = order == HashOrder::KeySlot;

        // 3. One mapping level: every key the block shows at every position.
        for (at, key) in keys.all.iter().enumerate() {
            for (base, path) in &bases {
                search.level(*key, *base, path, order, 1, &keys.txs_of[at]);
            }
        }

        // 4. Byte-string keys, hashed as the language of this order does.
        let enc = if solidity {
            BytesKeyEnc::Raw
        } else {
            BytesKeyEnc::Hashed
        };
        for (tx, blobs) in keys.blobs.iter().enumerate() {
            for blob in blobs {
                for base in 0..BASES {
                    let base = U256::from(base);
                    let hash = hash_key(base, blob, enc.into(), order);
                    let path = SlotPath::slot(base).bytes_key(blob, enc, order);
                    if let Some(accounts) =
                        search.probe(hash, STRUCT_SPAN, |offset| path.clone().plus(offset))
                        && search.parents.len() < DEEP_PARENTS
                        && search.seen_parents.insert(hash)
                    {
                        search.parents.push(Parent {
                            slot: hash,
                            path,
                            order,
                            level: 1,
                            txs: alloc::vec![tx as u32],
                            accounts,
                        });
                    }
                }
            }
        }

        // 5. Per transaction, only where one of its writes is still open:
        //    two and three nested levels with no struct in between.
        for tx in 0..input.txs().len() as u32 {
            let wrote = &writers[tx as usize];
            if !search.any_open(wrote) {
                continue;
            }
            let pair: Vec<U256> = keys.of_tx(tx, PAIR_KEYS).collect();
            for (base, path) in bases.iter().filter(|(base, _)| {
                *base < U256::from(PAIR_BASES) || *base >= U256::from(FIXED_BELOW)
            }) {
                for first in &pair {
                    let inner = hash_word_key(*base, *first, order);
                    let inner_path = path.clone().word_key(*first, order);
                    for second in &pair {
                        search.level(*second, inner, &inner_path, order, 2, &[tx]);
                    }
                }
            }
            // The rest of this step knows Solidity's order only.
            if !solidity || !search.any_open(wrote) {
                continue;
            }
            // One key from the transaction and one account from the Change
            // List, in either position.
            let few: Vec<U256> = keys.of_tx(tx, ACCOUNT_PAIR_KEYS).collect();
            let account_words: Vec<U256> = untied
                .iter()
                .copied()
                .chain(keys.changed[tx as usize].iter().copied())
                .collect();
            for base in 0..ACCOUNT_PAIR_BASES {
                let base = U256::from(base);
                let path = SlotPath::slot(base);
                for key in &few {
                    let inner = hash_word_key(base, *key, order);
                    let inner_path = path.clone().word_key(*key, order);
                    for account in &account_words {
                        search.level(*account, inner, &inner_path, order, 2, &[tx]);
                    }
                }
                for account in &account_words {
                    let inner = hash_word_key(base, *account, order);
                    let inner_path = path.clone().word_key(*account, order);
                    for key in &few {
                        search.level(*key, inner, &inner_path, order, 2, &[tx]);
                    }
                }
            }
            if !search.any_open(wrote) {
                continue;
            }
            let triple: Vec<U256> = keys.of_tx(tx, TRIPLE_KEYS).collect();
            for base in 0..TRIPLE_BASES {
                let base = U256::from(base);
                for first in &triple {
                    let one = hash_word_key(base, *first, order);
                    let one_path = SlotPath::slot(base).word_key(*first, order);
                    for second in &triple {
                        let two = hash_word_key(one, *second, order);
                        let two_path = one_path.clone().word_key(*second, order);
                        for third in &triple {
                            search.level(*third, two, &two_path, order, 3, &[tx]);
                        }
                    }
                }
            }
            if !search.any_open(wrote) {
                continue;
            }
            // Small signed integers near the ones the transaction shows.
            for seed in &keys.seeds[tx as usize] {
                for base in 0..SWEEP_BASES {
                    let base = U256::from(base);
                    let path = SlotPath::slot(base);
                    for key in sweep(*seed) {
                        search.level(key, base, &path, order, 1, &[tx]);
                    }
                }
            }
        }

        // 6. Constants in an account's own code, as positions.
        if solidity {
            for (position, account) in accounts.iter().enumerate() {
                if search.open[position].is_empty() {
                    continue;
                }
                let Some(code) = prestate.code(account.address) else {
                    continue;
                };
                let txs: Vec<u32> = (0..writers.len() as u32)
                    .filter(|tx| writers[*tx as usize].contains(&(position as u32)))
                    .collect();
                for constant in constants(code) {
                    // A write at the constant itself, or right after it, sits
                    // at a slot the code names. That is a fixed position: no
                    // hash leads to it, so it gets no path and is no longer a
                    // target.
                    search.open[position].retain(|slot| {
                        *slot < constant || *slot - constant >= U256::from(STRUCT_SPAN)
                    });
                    for offset in 0..CODE_OFFSETS {
                        let base = constant.wrapping_add(U256::from(offset));
                        let path = SlotPath::slot(base);
                        for small in 0..DEEP_SMALL {
                            search.level(U256::from(small), base, &path, order, 1, &[]);
                        }
                        for tx in &txs {
                            if search.open[position].is_empty() {
                                break;
                            }
                            let wide: Vec<U256> = keys.of_tx(*tx, CODE_KEYS).collect();
                            for key in &wide {
                                search.level(*key, base, &path, order, 1, &[*tx]);
                            }
                            for first in wide.iter().take(CODE_PAIR_KEYS) {
                                let inner = hash_word_key(base, *first, order);
                                let inner_path = path.clone().word_key(*first, order);
                                for second in wide.iter().take(CODE_PAIR_KEYS) {
                                    search.level(*second, inner, &inner_path, order, 2, &[*tx]);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 7. Inside every confirmed struct whose account still has an open
        //    write: mappings and arrays at its slots.
        while explored < search.parents.len() {
            let parent = &search.parents[explored];
            explored += 1;
            if !search.any_open(&parent.accounts) {
                continue;
            }
            let (slot, path, order, level) =
                (parent.slot, parent.path.clone(), parent.order, parent.level);
            let txs = parent.txs.clone();
            let accounts = parent.accounts.clone();
            let mut tried: Vec<U256> = (0..DEEP_SMALL).map(U256::from).collect();
            for tx in &txs {
                for key in keys.of_tx(*tx, DEEP_KEYS) {
                    if !tried.contains(&key) {
                        tried.push(key);
                    }
                }
            }
            for offset in 0..STRUCT_SPAN {
                let base = slot.wrapping_add(U256::from(offset));
                let at = path.clone().plus(U256::from(offset));
                for key in &tried {
                    search.level(*key, base, &at, order, level + 1, &txs);
                }
                search.probe(hash_slot(base), ARRAY_SPAN, |index| {
                    at.clone().deref().plus(index)
                });
            }
            if !search.any_open(&accounts) {
                continue;
            }
            for tx in &txs {
                for seed in &keys.seeds[*tx as usize] {
                    for offset in 0..SWEEP_OFFSETS {
                        let base = slot.wrapping_add(U256::from(offset));
                        let at = path.clone().plus(U256::from(offset));
                        for key in sweep(*seed) {
                            search.level(key, base, &at, order, level + 1, &txs);
                        }
                    }
                }
            }
        }
    }

    // 8. Each account's own layouts, which know positions and key types the
    //    search above can only try.
    if !layouts.is_empty() {
        for (position, account) in accounts.iter().enumerate() {
            let own: Vec<&Layout> = layouts.of(account.address).collect();
            if own.is_empty() || account.storage_changes.is_empty() {
                continue;
            }
            let txs: Vec<u32> = (0..writers.len() as u32)
                .filter(|tx| writers[*tx as usize].contains(&(position as u32)))
                .collect();
            for layout in own {
                guided(&mut search, &keys, layout, position, &txs);
            }
        }
    }

    search.found
}

/// A seed and the integers within [`SWEEP_RADIUS`] of it, as 256-bit two's
/// complement.
fn sweep(seed: U256) -> impl Iterator<Item = U256> {
    let start = seed.wrapping_sub(U256::from(SWEEP_RADIUS));
    (0..=2 * SWEEP_RADIUS).map(move |step| start.wrapping_add(U256::from(step)))
}

/// Searches one account's writes with the mappings and arrays its layout
/// declares. A path is kept only if the layout then finds a value at it.
fn guided(search: &mut Search<'_>, keys: &Keys, layout: &Layout, account: usize, txs: &[u32]) {
    let address = search.input.change_list().accounts()[account].address;
    let targets: Vec<U256> = search.input.change_list().accounts()[account]
        .storage_changes
        .iter()
        .map(|change| change.slot)
        .filter(|slot| *slot >= U256::from(FIXED_BELOW))
        .collect();
    if targets.is_empty() {
        return;
    }
    let mut sorted = targets.clone();
    sorted.sort();
    let keep = |found: &mut Found, hash: U256, span: u64, path: &SlotPath| {
        let from = sorted.partition_point(|slot| *slot < hash);
        for slot in sorted[from..]
            .iter()
            .take_while(|slot| **slot - hash < U256::from(span))
        {
            let candidate = path.clone().plus(*slot - hash);
            if !found.guided.contains_key(&(address, *slot))
                && !layout.locate(*slot, Some(&candidate)).hits.is_empty()
            {
                found.place(Some(address), *slot, candidate);
            }
        }
    };

    let roots = layout.roots();
    for path in &roots.arrays {
        keep(
            &mut search.found,
            hash_slot(path.eval()),
            ARRAY_SPAN,
            &path.clone().deref(),
        );
    }
    let mut shown: Vec<U256> = Vec::new();
    let mut blobs: Vec<&Bytes> = Vec::new();
    for tx in txs {
        for key in keys.of_tx(*tx, TX_KEYS) {
            if !shown.contains(&key) {
                shown.push(key);
            }
        }
        blobs.extend(keys.blobs[*tx as usize].iter());
    }
    shown.extend(keys.block.iter().map(|at| keys.all[*at as usize]));

    for root in roots.mappings.iter().take(LAYOUT_ROOTS) {
        let base = root.path.eval();
        if let Some(enc) = root.enc.bytes() {
            for blob in &blobs {
                let path = root.path.clone().bytes_key(blob, enc, root.order);
                keep(&mut search.found, path.eval(), STRUCT_SPAN, &path);
            }
            continue;
        }
        // Which words are keys of the mapping is the layout's rule, so the
        // layout is asked.
        let mut candidates: Vec<U256> = shown
            .iter()
            .copied()
            .filter(|key| root.takes(*key))
            .collect();
        // A key type this narrow is tried whole.
        if root.key_bytes <= LAYOUT_RANGE_BYTES && root.key != ValueKind::Bytes {
            let count = 1u64 << (8 * u32::from(root.key_bytes));
            candidates = (0..count)
                .map(|value| {
                    let value = U256::from(value);
                    let negative = root.key == ValueKind::Int && value >= U256::from(count / 2);
                    if negative {
                        value.wrapping_sub(U256::from(count))
                    } else {
                        value
                    }
                })
                .filter(|key| root.takes(*key))
                .collect();
        }
        let nested: Vec<U256> = shown.iter().copied().take(LAYOUT_KEYS).collect();
        for key in &candidates {
            let one = hash_word_key(base, *key, root.order);
            let one_path = root.path.clone().word_key(*key, root.order);
            keep(&mut search.found, one, STRUCT_SPAN, &one_path);
        }
        // Nested levels, where the layout's own types decide what fits.
        for first in candidates.iter().take(LAYOUT_KEYS) {
            let one = hash_word_key(base, *first, root.order);
            let one_path = root.path.clone().word_key(*first, root.order);
            for offset in 0..SWEEP_OFFSETS {
                let inner = one.wrapping_add(U256::from(offset));
                let inner_path = one_path.clone().plus(U256::from(offset));
                for second in &nested {
                    let two = hash_word_key(inner, *second, root.order);
                    let two_path = inner_path.clone().word_key(*second, root.order);
                    keep(&mut search.found, two, STRUCT_SPAN, &two_path);
                    if offset == 0 {
                        for third in nested.iter().take(TRIPLE_KEYS) {
                            let three = hash_word_key(two, *third, root.order);
                            let three_path = two_path.clone().word_key(*third, root.order);
                            keep(&mut search.found, three, STRUCT_SPAN, &three_path);
                        }
                    }
                }
            }
        }
    }
}
