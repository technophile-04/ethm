//! The keys a block shows, by where it shows them.
//!
//! A mapping slot is a hash of its key, and the block publishes the slot and
//! never says which key. Nearly always the key is in plain sight: an address
//! or an integer in a log, in calldata or in the Change List itself. This
//! module reads those out of one transaction at a time, in an order that is
//! part of the profile, and [`Class`] names each group.

use alloc::{collections::BTreeSet, vec, vec::Vec};
use core::cell::OnceCell;

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};

use crate::{
    input::{BlockInput, TxView},
    profile::{
        CALLDATA_WORDS, Class, LOG_WORDS, NEAR_MAGNITUDE, NEAR_SEEDS, PACKED_SCAN, TEXT_BYTES,
        TEXTS, WRITTEN_WORDS,
    },
    verify::Log,
};

/// Distinct words in the order they were first added.
#[derive(Default)]
struct Ordered {
    words: Vec<U256>,
    seen: BTreeSet<U256>,
}

impl Ordered {
    fn add(&mut self, word: U256) {
        if self.seen.insert(word) {
            self.words.push(word);
        }
    }

    fn extend(&mut self, words: impl IntoIterator<Item = U256>) {
        for word in words {
            self.add(word);
        }
    }
}

/// What one transaction shows. Every list holds each word once.
#[derive(Default)]
struct TxKeys {
    /// [`Class::Named`], then [`Class::Shown`].
    whole: Vec<U256>,
    named: usize,
    parts: Vec<U256>,
    hashes: Vec<U256>,
    /// [`Class::Own`], which starts with [`Class::OwnTopics`].
    own: Vec<U256>,
    own_topics: usize,
    seeds: Vec<U256>,
    /// The accounts whose logs the seeds are from.
    seeded_by: Vec<Address>,
    texts: Vec<Bytes>,
}

/// The keys of every transaction of a block. Those of one transaction are
/// read when a stage first asks for them: a search that ends early never
/// looks at most of a block.
pub(crate) struct Keys<'a> {
    input: &'a BlockInput,
    txs: Vec<OnceCell<TxKeys>>,
    /// By block access index: 0 is before the transactions.
    touched: Vec<Touched>,
    known: Known,
    accounts: Vec<U256>,
    untied: Vec<U256>,
    clock: [U256; 2],
}

fn address(address: Address) -> U256 {
    U256::from_be_slice(address.as_slice())
}

fn hash(bytes: &[u8]) -> U256 {
    U256::from_be_bytes(keccak256(bytes).0)
}

fn words(bytes: &[u8], limit: usize) -> impl Iterator<Item = U256> + '_ {
    bytes.chunks_exact(32).take(limit).map(U256::from_be_slice)
}

/// A log's indexed topics, without its signature.
fn topics(log: &Log) -> impl Iterator<Item = U256> + '_ {
    log.topics
        .iter()
        .skip(1)
        .map(|topic: &B256| U256::from_be_bytes(topic.0))
}

/// Byte strings as the ABI lays them out: a length word and then that many
/// bytes.
fn texts_in(data: &[u8], out: &mut Vec<Bytes>) {
    for (position, length) in words(data, CALLDATA_WORDS).enumerate() {
        let Ok(length) = usize::try_from(length) else {
            continue;
        };
        let start = (position + 1) * 32;
        if out.len() < TEXTS
            && (1..=TEXT_BYTES).contains(&length)
            && let Some(text) = data.get(start..start + length)
            && !out.iter().any(|known| known == text)
        {
            out.push(Bytes::copy_from_slice(text));
        }
    }
}

/// Whether a word is a small signed integer that [`Class::Near`] looks
/// around.
fn is_near_seed(word: U256) -> bool {
    let magnitude = if word.bit(255) {
        word.wrapping_neg()
    } else {
        word
    };
    u64::try_from(magnitude).is_ok_and(|magnitude| NEAR_MAGNITUDE.contains(&magnitude))
}

/// The accounts of a Change List, for finding one packed in calldata. Almost
/// no 20 bytes of calldata are an account, so two bytes dismiss most.
struct Known {
    accounts: BTreeSet<Address>,
    starts: Vec<u64>,
}

impl Known {
    fn new(accounts: impl Iterator<Item = Address>) -> Self {
        let mut known = Self {
            accounts: BTreeSet::new(),
            starts: vec![0; 1024],
        };
        for account in accounts {
            let start = Self::start(account.as_slice());
            known.starts[start / 64] |= 1 << (start % 64);
            known.accounts.insert(account);
        }
        known
    }

    fn start(bytes: &[u8]) -> usize {
        usize::from(bytes[0]) << 8 | usize::from(bytes[1])
    }

    fn packed_in<'a>(&'a self, bytes: &'a [u8]) -> impl Iterator<Item = Address> + 'a {
        bytes.windows(20).filter_map(|window| {
            let start = Self::start(window);
            if self.starts[start / 64] >> (start % 64) & 1 == 0 {
                return None;
            }
            let account = Address::from_slice(window);
            self.accounts.contains(&account).then_some(account)
        })
    }
}

/// What the Change List ties to one transaction.
#[derive(Clone, Default)]
struct Touched {
    senders: Vec<Address>,
    changed: Vec<Address>,
    written: Vec<U256>,
    /// The accounts with a write that is a search target.
    own: Vec<Address>,
}

impl<'a> Keys<'a> {
    /// Reads what the Change List ties to each transaction. `targets` holds for a slot the
    /// search may place.
    pub(crate) fn collect(input: &'a BlockInput, targets: impl Fn(U256) -> bool) -> Self {
        let accounts = input.change_list().accounts();
        let mut touched = vec![Touched::default(); input.txs().len() + 1];
        for account in accounts {
            let mut changed = BTreeSet::new();
            let mut own = BTreeSet::new();
            for change in &account.nonce_changes {
                if let Some(tx) = touched.get_mut(change.block_access_index.0 as usize) {
                    tx.senders.push(account.address);
                }
            }
            changed.extend(
                account
                    .balance_changes
                    .iter()
                    .map(|change| change.block_access_index.0),
            );
            changed.extend(
                account
                    .code_changes
                    .iter()
                    .map(|change| change.block_access_index.0),
            );
            for slot in &account.storage_changes {
                for change in &slot.changes {
                    let index = change.block_access_index.0;
                    changed.insert(index);
                    if targets(slot.slot) {
                        own.insert(index);
                    }
                    if let Some(tx) = touched.get_mut(index as usize)
                        && tx.written.len() < WRITTEN_WORDS
                    {
                        tx.written.push(change.new_value);
                    }
                }
            }
            for index in changed {
                if let Some(tx) = touched.get_mut(index as usize) {
                    tx.changed.push(account.address);
                }
            }
            for index in own {
                if let Some(tx) = touched.get_mut(index as usize) {
                    tx.own.push(account.address);
                }
            }
        }
        let mut untied: Vec<U256> = accounts
            .iter()
            .filter(|account| {
                account.storage_changes.is_empty()
                    && account.balance_changes.is_empty()
                    && account.nonce_changes.is_empty()
                    && account.code_changes.is_empty()
            })
            .map(|account| address(account.address))
            .collect();
        untied.sort_unstable();
        let known = Known::new(accounts.iter().map(|account| account.address));
        let clock = [U256::from(input.number()), U256::from(input.timestamp())];
        Self {
            input,
            txs: input.txs().iter().map(|_| OnceCell::new()).collect(),
            touched,
            known,
            accounts: accounts
                .iter()
                .map(|account| address(account.address))
                .collect(),
            untied,
            clock,
        }
    }

    fn tx(&self, tx: u32) -> &TxKeys {
        let position = tx as usize;
        self.txs[position].get_or_init(|| {
            TxKeys::collect(
                position,
                &self.input.txs()[position],
                &self.touched[position + 1],
                &self.known,
                self.clock,
            )
        })
    }

    /// The keys of `classes` that belong to transaction `tx` alone, each
    /// once.
    pub(crate) fn of_tx(&self, tx: u32, classes: &[Class]) -> Vec<U256> {
        let keys = self.tx(tx);
        let mut out = Vec::new();
        let mut take = |words: &[U256], most: usize| {
            out.extend_from_slice(&words[..words.len().min(most)]);
        };
        let mut near = 0;
        for class in classes {
            match *class {
                Class::Named(most) => take(&keys.whole[..keys.named], most),
                Class::Shown(most) => take(&keys.whole[keys.named..], most),
                Class::Parts(most) => take(&keys.parts, most),
                Class::Hashes(most) => take(&keys.hashes, most),
                Class::Own(most) => take(&keys.own, most),
                Class::OwnTopics(most) => take(&keys.own[..keys.own_topics], most),
                Class::Near(radius) => near = near.max(radius),
                Class::Clock | Class::Small(_) | Class::Accounts | Class::Untied(_) => {}
            }
        }
        if near > 0 {
            for seed in &keys.seeds {
                let first = seed.wrapping_sub(U256::from(near));
                out.extend((0..=2 * near).map(|step| first.wrapping_add(U256::from(step))));
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The keys of `classes` that every transaction shares, each once.
    pub(crate) fn shared(&self, classes: &[Class]) -> Vec<U256> {
        let mut out = Vec::new();
        for class in classes {
            match *class {
                Class::Clock => out.extend(self.clock),
                Class::Small(count) => out.extend((0..count).map(U256::from)),
                Class::Accounts => out.extend_from_slice(&self.accounts),
                Class::Untied(most) => {
                    out.extend_from_slice(&self.untied[..self.untied.len().min(most)]);
                }
                _ => {}
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// The accounts whose logs gave transaction `tx` its [`Class::Near`]
    /// keys.
    pub(crate) fn near_by(&self, tx: u32) -> &[Address] {
        &self.tx(tx).seeded_by
    }

    /// The byte strings transaction `tx` shows.
    pub(crate) fn texts(&self, tx: u32) -> &[Bytes] {
        &self.tx(tx).texts
    }
}

impl TxKeys {
    fn collect(
        position: usize,
        tx: &TxView,
        touched: &Touched,
        known: &Known,
        clock: [U256; 2],
    ) -> Self {
        let arguments = tx.input.get(4..).unwrap_or_default();
        let mut texts = Vec::new();
        for log in &tx.logs {
            texts_in(&log.data, &mut texts);
        }
        texts_in(arguments, &mut texts);

        let mut whole = Ordered::default();
        whole.extend(touched.senders.iter().copied().map(address));
        whole.extend(tx.to.map(address));
        for log in &tx.logs {
            whole.add(address(log.address));
            whole.extend(topics(log));
        }
        let named = whole.words.len();

        let mut visible = Ordered::default();
        for log in &tx.logs {
            visible.extend(words(&log.data, LOG_WORDS));
        }
        visible.extend(words(arguments, CALLDATA_WORDS));
        let visible = visible.words;
        whole.extend(visible.iter().copied());
        let scan = &tx.input[..tx.input.len().min(PACKED_SCAN)];
        whole.extend(known.packed_in(scan).map(address));
        whole.extend(touched.changed.iter().copied().map(address));
        whole.extend(touched.written.iter().copied());
        whole.extend(clock);
        whole.add(U256::from(position));

        let mut parts = Ordered::default();
        for word in &visible {
            let (word, low) = (*word, |bits: usize| U256::MAX >> (256 - bits));
            if !(word >> 160usize).is_zero() {
                parts.extend([
                    word >> 96usize,
                    word & low(160),
                    word >> 128usize,
                    word & low(128),
                ]);
            }
            for shift in [8usize, 64] {
                if !(word >> shift).is_zero() {
                    parts.add(word >> shift);
                }
            }
        }

        let mut hashes = Ordered::default();
        for log in &tx.logs {
            if log.data.len() > 32 {
                hashes.add(hash(&log.data));
            }
            hashes.extend(log.data.chunks_exact(64).take(LOG_WORDS / 2).map(hash));
        }
        if arguments.len() > 32 {
            hashes.add(hash(arguments));
        }
        hashes.extend(arguments.windows(64).step_by(32).take(LOG_WORDS).map(hash));
        hashes.extend(texts.iter().map(|text| hash(text)));

        let own_logs = || {
            tx.logs
                .iter()
                .filter(|log| touched.own.contains(&log.address))
        };
        let mut own = Ordered::default();
        own.extend(whole.words[..named.min(2)].iter().copied());
        own.extend(own_logs().flat_map(topics));
        let own_topics = own.words.len();
        own.extend(own_logs().flat_map(|log| words(&log.data, LOG_WORDS)));
        own.extend(touched.own.iter().copied().map(address));

        let mut seeds = Vec::new();
        let mut seeded_by = Vec::new();
        for log in own_logs() {
            for word in topics(log).chain(words(&log.data, LOG_WORDS)) {
                let known = seeds.contains(&word);
                if !is_near_seed(word) || (!known && seeds.len() == NEAR_SEEDS) {
                    continue;
                }
                if !known {
                    seeds.push(word);
                }
                if !seeded_by.contains(&log.address) {
                    seeded_by.push(log.address);
                }
            }
        }

        Self {
            whole: whole.words,
            named,
            parts: parts.words,
            hashes: hashes.words,
            own: own.words,
            own_topics,
            seeds,
            seeded_by,
            texts,
        }
    }
}
