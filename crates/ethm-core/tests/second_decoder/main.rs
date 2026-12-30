//! A second decoder, written from `docs/format-v1.md` and as plainly as that
//! page reads: it tries every key of every stage one transaction at a time,
//! and it shares no search, path or RLP code with the crate. Two decoders
//! that give one hash hold the page and the search to each other.
//!
//! It covers the stream with no layouts and no hints, with and without
//! supplied code.

#[path = "../common/mod.rs"]
mod common;
mod crafted;

use std::collections::{BTreeMap, BTreeSet};

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_primitives::{Address, B256, Bytes, U256, address, keccak256};
use common::{BLOCKS, block};
use ethm_core::{
    BlockInput, ChangeList, FactStream, HintSet, LayoutSet, Prestate, TxView, ValueGrade,
    canon::encode_path, decode,
};
use ethm_eip8317::{Erc1967Role, HashOrder, Root, SlotPath};

const FIXED_BELOW: u64 = 1 << 32;
const SPAN: u64 = 1 << 24;

// --- Canonical bytes -------------------------------------------------------

/// An RLP item.
#[derive(Clone)]
enum Item {
    Bytes(Vec<u8>),
    List(Vec<Item>),
}
use Item::List;

fn int(value: impl TryInto<U256, Error: core::fmt::Debug>) -> Item {
    let bytes = value.try_into().unwrap().to_be_bytes::<32>();
    let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
    Item::Bytes(bytes[zeros..].to_vec())
}

fn small(value: usize) -> Item {
    int(U256::from(value))
}

fn bytes(value: &[u8]) -> Item {
    Item::Bytes(value.to_vec())
}

fn tag(value: usize) -> Item {
    List(vec![small(value)])
}

fn rlp(item: &Item) -> Vec<u8> {
    let (offset, body) = match item {
        Item::Bytes(bytes) if bytes.len() == 1 && bytes[0] < 0x80 => return bytes.clone(),
        Item::Bytes(bytes) => (0x80, bytes.clone()),
        List(items) => (0xc0, items.iter().flat_map(rlp).collect()),
    };
    let mut out = if body.len() < 56 {
        vec![offset + body.len() as u8]
    } else {
        let Item::Bytes(length) = small(body.len()) else {
            unreachable!()
        };
        [vec![offset + 55 + length.len() as u8], length].concat()
    };
    out.extend(body);
    out
}

// --- Paths -----------------------------------------------------------------

#[derive(Clone)]
struct Path {
    slot: U256,
    root: Vec<Item>,
    /// `None` for a root that is no fixed slot.
    fixed: Option<U256>,
    steps: Vec<(Vec<Item>, Option<U256>)>,
    /// The keys of its mapping levels, when all are words and it has no
    /// deref, with whether each is hashed key first.
    words: Option<Vec<(U256, bool)>>,
    /// Whether the first key is hashed key first.
    order: Option<bool>,
}

fn hash(parts: &[&[u8]]) -> U256 {
    U256::from_be_bytes(keccak256(parts.concat()).0)
}

fn be(value: U256) -> [u8; 32] {
    value.to_be_bytes()
}

impl Path {
    fn root(slot: U256, root: Vec<Item>, fixed: bool) -> Self {
        Self {
            slot,
            root,
            fixed: fixed.then_some(slot),
            steps: Vec::new(),
            words: Some(Vec::new()),
            order: None,
        }
    }

    fn fixed(slot: U256) -> Self {
        Self::root(slot, Vec::new(), true)
    }

    fn plus(&self, by: U256) -> Self {
        let mut path = self.clone();
        path.slot = path.slot.wrapping_add(by);
        match (path.steps.last_mut(), &mut path.fixed) {
            _ if by.is_zero() => {}
            (Some((_, Some(offset))), _) => *offset = offset.wrapping_add(by),
            (None, Some(slot)) => *slot = slot.wrapping_add(by),
            _ => path.steps.push((Vec::new(), Some(by))),
        }
        path
    }

    fn deref(&self) -> Self {
        let mut path = self.clone();
        path.slot = hash(&[&be(self.slot)]);
        path.steps.push((vec![small(1)], None));
        path.words = None;
        path
    }

    fn key(&self, key: U256, key_first: bool) -> Self {
        let mut path = self.clone();
        path.slot = level(self.slot, key, key_first);
        let step = vec![small(0), bytes(&be(key)), tag(0), tag((!key_first).into())];
        path.steps.push((step, None));
        if let Some(words) = &mut path.words {
            words.push((key, key_first));
        }
        path.order.get_or_insert(key_first);
        path
    }

    fn text(&self, text: &[u8], key_first: bool) -> Self {
        let mut path = self.clone();
        path.slot = if key_first {
            hash(&[text, &be(self.slot)])
        } else {
            hash(&[&be(self.slot), &keccak256(text).0])
        };
        let encoding = if key_first { 1 } else { 2 };
        let step = vec![
            small(0),
            bytes(text),
            tag(encoding),
            tag((!key_first).into()),
        ];
        path.steps.push((step, None));
        path.words = None;
        path.order.get_or_insert(key_first);
        path
    }

    /// The same path with other keys in it.
    fn rekeyed(&self, keys: &[U256]) -> Option<U256> {
        let words = self.words.as_ref()?;
        if words.len() != keys.len() {
            return None;
        }
        let mut path = match self.fixed {
            Some(slot) => Self::fixed(slot),
            None => Self::root(self.root_slot(), self.root.clone(), false),
        };
        let mut next = words.iter().zip(keys);
        for (_, offset) in &self.steps {
            path = match offset {
                Some(by) => path.plus(*by),
                None => {
                    let ((_, key_first), key) = next.next()?;
                    path.key(*key, *key_first)
                }
            };
        }
        Some(path.slot)
    }

    fn root_slot(&self) -> U256 {
        roots()
            .into_iter()
            .find(|root| rlp(&List(root.root.clone())) == rlp(&List(self.root.clone())))
            .unwrap()
            .slot
    }

    fn item(&self) -> Item {
        let root = match self.fixed {
            Some(slot) => vec![small(0), int(slot)],
            None => self.root.clone(),
        };
        let steps = self.steps.iter().map(|(step, offset)| {
            List(match offset {
                Some(by) => vec![small(2), int(*by)],
                None => step.clone(),
            })
        });
        List(vec![List(root), List(steps.collect())])
    }
}

fn level(slot: U256, key: U256, key_first: bool) -> U256 {
    if key_first {
        hash(&[&be(key), &be(slot)])
    } else {
        hash(&[&be(slot), &be(key)])
    }
}

const NAMES: [(&str, &[u64]); 8] = [
    ("openzeppelin.storage.ERC20", &[0, 1]),
    ("openzeppelin.storage.ERC721", &[2, 3, 4, 5]),
    ("openzeppelin.storage.ERC1155", &[0, 1]),
    ("openzeppelin.storage.AccessControl", &[0]),
    ("openzeppelin.storage.Nonces", &[0]),
    ("openzeppelin.storage.ERC721Enumerable", &[0, 1, 3]),
    ("openzeppelin.storage.ERC4626", &[0]),
    ("openzeppelin.storage.Votes", &[0, 1]),
];

fn namespace(id: &str) -> Path {
    let inner = hash(&[id.as_bytes()]) - U256::from(1);
    let slot = hash(&[&be(inner)]) & !U256::from(0xff);
    Path::root(slot, vec![small(2), bytes(id.as_bytes())], false)
}

fn roots() -> Vec<Path> {
    let roles = ["implementation", "admin", "beacon"];
    let mut roots: Vec<Path> = (0..)
        .zip(roles)
        .map(|(role, name)| {
            let slot = hash(&[format!("eip1967.proxy.{name}").as_bytes()]) - U256::from(1);
            Path::root(slot, vec![small(1), small(role)], false)
        })
        .collect();
    let plain = [
        "Ownable",
        "Ownable2Step",
        "Pausable",
        "ReentrancyGuard",
        "Initializable",
        "EIP712",
    ];
    roots.extend(NAMES.iter().map(|(id, _)| namespace(id)));
    roots.extend(plain.map(|name| namespace(&format!("openzeppelin.storage.{name}"))));
    for id in [
        "org.zeppelinos.proxy.implementation",
        "org.zeppelinos.proxy.admin",
        "org.zeppelinos.proxy.owner",
        "diamond.standard.diamond.storage",
    ] {
        let slot = hash(&[id.as_bytes()]);
        roots.push(Path::root(
            slot,
            vec![small(3), bytes(id.as_bytes())],
            false,
        ));
    }
    roots
}

// --- Keys ------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Class {
    Named(usize),
    Shown(usize),
    Parts(usize),
    Hashes(usize),
    Own(usize),
    OwnTopics(usize),
    Near(u64),
    Clock,
    Small(u64),
    Untied(usize),
}
use Class::*;

/// What one transaction shows.
#[derive(Default)]
struct Shows {
    named: Vec<U256>,
    shown: Vec<U256>,
    parts: Vec<U256>,
    hashes: Vec<U256>,
    own_topics: Vec<U256>,
    own: Vec<U256>,
    seeds: Vec<U256>,
    seeded_by: BTreeSet<Address>,
    texts: Vec<Vec<u8>>,
    clock: Vec<U256>,
    untied: Vec<U256>,
}

fn add(list: &mut Vec<U256>, words: impl IntoIterator<Item = U256>) {
    for word in words {
        if !list.contains(&word) {
            list.push(word);
        }
    }
}

fn of(address: Address) -> U256 {
    U256::from_be_slice(address.as_slice())
}

fn words(data: &[u8], most: usize) -> Vec<U256> {
    data.chunks_exact(32)
        .take(most)
        .map(U256::from_be_slice)
        .collect()
}

fn first(list: &[U256], most: usize) -> Vec<U256> {
    list.iter().take(most).copied().collect()
}

impl Shows {
    fn read(input: &BlockInput, n: usize) -> Self {
        let index = n as u64 + 1;
        let tx = &input.txs()[n];
        let accounts = input.change_list().accounts();
        let arguments = tx.input.get(4..).unwrap_or_default();
        let mut out = Self::default();

        for account in accounts {
            let mut nonces = account.nonce_changes.iter();
            if nonces.any(|change| change.block_access_index.0 == index) {
                add(&mut out.named, [of(account.address)]);
            }
        }
        add(&mut out.named, tx.to.map(of));
        let topics = |log: &ethm_core::verify::Log| -> Vec<U256> {
            let topics = log.topics.iter().skip(1);
            topics.map(|topic| U256::from_be_bytes(topic.0)).collect()
        };
        for log in &tx.logs {
            add(&mut out.named, [of(log.address)]);
            add(&mut out.named, topics(log));
        }

        let mut visible = Vec::new();
        for log in &tx.logs {
            add(&mut visible, words(&log.data, 16));
        }
        add(&mut visible, words(arguments, 64));
        let mut shown = visible.clone();
        for window in tx.input[..tx.input.len().min(4096)].windows(20) {
            let found = Address::from_slice(window);
            if accounts.iter().any(|account| account.address == found) {
                add(&mut shown, [of(found)]);
            }
        }
        let mut written = Vec::new();
        let mut own_accounts = Vec::new();
        for account in accounts {
            let mut changed = false;
            for slot in &account.storage_changes {
                for change in &slot.changes {
                    if change.block_access_index.0 == index {
                        changed = true;
                        written.push(change.new_value);
                        if slot.slot >= U256::from(FIXED_BELOW)
                            && !own_accounts.contains(&account.address)
                        {
                            own_accounts.push(account.address);
                        }
                    }
                }
            }
            let mut balances = account.balance_changes.iter();
            let mut codes = account.code_changes.iter();
            changed |= balances.any(|change| change.block_access_index.0 == index);
            changed |= codes.any(|change| change.block_access_index.0 == index);
            if changed {
                add(&mut shown, [of(account.address)]);
            }
        }
        add(&mut shown, written.into_iter().take(32));
        out.clock = vec![U256::from(input.number()), U256::from(input.timestamp())];
        add(&mut shown, out.clock.clone());
        add(&mut shown, [U256::from(n)]);
        shown.retain(|word| !out.named.contains(word));
        out.shown = shown;

        for word in &visible {
            let low = |bits: usize| (U256::from(1) << bits) - U256::from(1);
            if *word >= U256::from(1) << 160 {
                let halves = [
                    *word >> 96,
                    *word & low(160),
                    *word >> 128,
                    *word & low(128),
                ];
                add(&mut out.parts, halves);
            }
            let shifted: [U256; 2] = [*word >> 8, *word >> 64];
            add(
                &mut out.parts,
                shifted.into_iter().filter(|part| !part.is_zero()),
            );
        }

        for data in tx.logs.iter().map(|log| &log.data[..]).chain([arguments]) {
            for (position, length) in words(data, 64).into_iter().enumerate() {
                let start = (position + 1) * 32;
                let Some(end) = usize::try_from(length)
                    .ok()
                    .filter(|length| (1..=256).contains(length))
                    .map(|length| start + length)
                else {
                    continue;
                };
                if let Some(text) = data.get(start..end)
                    && out.texts.len() < 4
                    && !out.texts.contains(&text.to_vec())
                {
                    out.texts.push(text.to_vec());
                }
            }
        }

        for log in &tx.logs {
            if log.data.len() > 32 {
                add(&mut out.hashes, [hash(&[&log.data])]);
            }
            let pieces = log.data.chunks_exact(64).take(8);
            add(&mut out.hashes, pieces.map(|piece| hash(&[piece])));
        }
        if arguments.len() > 32 {
            add(&mut out.hashes, [hash(&[arguments])]);
        }
        let windows = arguments.windows(64).step_by(32).take(16);
        add(&mut out.hashes, windows.map(|window| hash(&[window])));
        add(
            &mut out.hashes,
            out.texts.clone().iter().map(|text| hash(&[text])),
        );

        let logs = tx
            .logs
            .iter()
            .filter(|log| own_accounts.contains(&log.address));
        out.own_topics = first(&out.named, 2);
        for log in logs.clone() {
            add(&mut out.own_topics, topics(log));
        }
        out.own = out.own_topics.clone();
        for log in logs.clone() {
            add(&mut out.own, words(&log.data, 16));
        }
        add(&mut out.own, own_accounts.iter().copied().map(of));

        for log in logs {
            for word in topics(log).into_iter().chain(words(&log.data, 16)) {
                let negative = word >> 255 == U256::from(1);
                let magnitude = if negative {
                    U256::ZERO.wrapping_sub(word)
                } else {
                    word
                };
                if magnitude < U256::from(256) || magnitude > U256::from(8_388_607) {
                    continue;
                }
                if !out.seeds.contains(&word) && out.seeds.len() < 4 {
                    out.seeds.push(word);
                }
                if out.seeds.contains(&word) {
                    out.seeded_by.insert(log.address);
                }
            }
        }

        out.untied = accounts
            .iter()
            .filter(|account| {
                account.storage_changes.is_empty()
                    && account.balance_changes.is_empty()
                    && account.nonce_changes.is_empty()
                    && account.code_changes.is_empty()
            })
            .map(|account| of(account.address))
            .collect();
        out.untied.sort_unstable();
        out
    }

    fn keys(&self, classes: &[Class]) -> BTreeSet<U256> {
        let near = |radius: u64| {
            self.seeds.iter().flat_map(move |seed| {
                let lowest = seed.wrapping_sub(U256::from(radius));
                (0..=2 * radius).map(move |by| lowest.wrapping_add(U256::from(by)))
            })
        };
        classes
            .iter()
            .flat_map(|class| match *class {
                Named(most) => first(&self.named, most),
                Shown(most) => first(&self.shown, most),
                Parts(most) => first(&self.parts, most),
                Hashes(most) => first(&self.hashes, most),
                Own(most) => first(&self.own, most),
                OwnTopics(most) => first(&self.own_topics, most),
                Near(radius) => near(radius).collect(),
                Clock => self.clock.clone(),
                Small(count) => (0..count).map(U256::from).collect(),
                Untied(most) => first(&self.untied, most),
            })
            .collect()
    }
}

// --- Stages ----------------------------------------------------------------

#[derive(Clone, Copy)]
enum At {
    Low(u64, u64),
    Names,
    Roots,
    Inside(u64),
    Code(u64),
}
use At::*;

#[derive(Clone, Copy)]
enum Form {
    Itself,
    Array,
    KeySlot(&'static [&'static [Class]]),
    SlotKey(&'static [&'static [Class]]),
    Text { key_first: bool },
}
use Form::*;

/// The table of the page: whether a stage is `open`, where it starts, and
/// what it hashes.
const STAGES: &[(bool, &[At], Form)] = &[
    (false, &[Roots], Itself),
    (false, &[Low(0, 64)], Array),
    (
        false,
        &[Low(0, 16), Names],
        KeySlot(&[&[Named(512), Small(256)]]),
    ),
    (true, &[Low(16, 320)], KeySlot(&[&[Named(512), Small(16)]])),
    (true, &[Low(0, 32), Names], KeySlot(&[&[Shown(512)]])),
    (true, &[Low(0, 16)], KeySlot(&[&[Parts(512), Hashes(256)]])),
    (true, &[Low(0, 64)], Text { key_first: true }),
    (true, &[Inside(24)], Array),
    (true, &[Inside(8)], KeySlot(&[&[Own(32), Clock, Small(16)]])),
    (
        true,
        &[Low(0, 16), Names],
        KeySlot(&[&[Own(12)], &[Own(12), Clock]]),
    ),
    (true, &[Low(0, 16)], KeySlot(&[&[Near(64)]])),
    (true, &[Inside(6)], KeySlot(&[&[Near(128)]])),
    (
        true,
        &[Low(0, 4)],
        KeySlot(&[&[Named(6)], &[Named(6)], &[Named(6)]]),
    ),
    (
        true,
        &[Low(0, 16)],
        KeySlot(&[&[Own(32)], &[Own(32), Clock]]),
    ),
    (true, &[Low(0, 8)], KeySlot(&[&[Near(256)]])),
    (
        true,
        &[Low(0, 6)],
        KeySlot(&[&[OwnTopics(8)], &[Parts(512), Shown(512)]]),
    ),
    (true, &[Low(0, 12)], KeySlot(&[&[Named(24)], &[Named(24)]])),
    (
        true,
        &[Low(0, 12)],
        KeySlot(&[&[OwnTopics(5)], &[Untied(512)]]),
    ),
    (
        true,
        &[Low(0, 32)],
        SlotKey(&[&[Named(512), Shown(512), Small(16)]]),
    ),
    (true, &[Low(0, 64)], Text { key_first: false }),
    (true, &[Inside(8)], SlotKey(&[&[Own(16), Small(16)]])),
    (
        true,
        &[Low(0, 32)],
        SlotKey(&[&[OwnTopics(8)], &[OwnTopics(8)]]),
    ),
];

/// The table of the code stages.
const CODE_STAGES: &[(bool, &[At], Form)] = &[
    (
        true,
        &[Code(4)],
        KeySlot(&[&[Named(512), Shown(512), Small(16)]]),
    ),
    (true, &[Code(4)], KeySlot(&[&[Own(12)], &[Own(12), Clock]])),
    (true, &[Code(4)], Array),
    (true, &[Inside(24)], Array),
    (true, &[Inside(8)], KeySlot(&[&[Own(32), Clock, Small(16)]])),
];

/// The operands of `PUSH32` that may be where a contract keeps storage.
fn constants(code: &[u8]) -> Vec<U256> {
    let mut found = Vec::new();
    let mut rest = code;
    while let Some((op, after)) = rest.split_first() {
        // PUSH1 is 0x60 and PUSH32 is 0x7f.
        let operand = match op {
            0x60..=0x7f => usize::from(*op) - 0x5f,
            _ => 0,
        };
        if operand == 32 && after.len() >= 32 {
            let value = U256::from_be_slice(&after[..32]);
            let zeros = (0..256).filter(|bit| !value.bit(*bit)).count();
            if value >= U256::from(1) << 128 && zeros > 64 {
                add(&mut found, [value]);
            }
        }
        rest = after.get(operand..).unwrap_or_default();
    }
    found.truncate(16);
    found
}

type Codes = BTreeMap<Address, Bytes>;
type Accounts = BTreeSet<Address>;

struct Hit {
    path: Path,
    tx: usize,
    accounts: Option<Accounts>,
}

struct Remembered {
    path: Path,
    txs: BTreeSet<usize>,
    accounts: Accounts,
}

struct Second<'a> {
    input: &'a BlockInput,
    codes: &'a Codes,
    shows: Vec<Shows>,
    /// Every touched slot with the accounts that touched it.
    touched: BTreeMap<U256, Accounts>,
    /// Every target with the transactions that wrote it.
    targets: BTreeMap<(Address, U256), BTreeSet<usize>>,
    placed: BTreeMap<(Address, U256), Path>,
    remembered: BTreeMap<U256, Remembered>,
}

impl<'a> Second<'a> {
    fn new(input: &'a BlockInput, codes: &'a Codes) -> Self {
        let count = input.txs().len();
        let mut touched: BTreeMap<U256, Accounts> = BTreeMap::new();
        let mut targets = BTreeMap::new();
        for account in input.change_list().accounts() {
            let reads = account.storage_reads.iter().copied();
            let writes = account.storage_changes.iter().map(|change| change.slot);
            for slot in reads.chain(writes) {
                if slot >= U256::from(FIXED_BELOW) {
                    touched.entry(slot).or_default().insert(account.address);
                }
            }
            for change in &account.storage_changes {
                if change.slot >= U256::from(FIXED_BELOW) {
                    let by = change
                        .changes
                        .iter()
                        .map(|change| change.block_access_index.0 as usize)
                        .filter(|index| (1..=count).contains(index))
                        .map(|index| index - 1);
                    targets.insert((account.address, change.slot), by.collect());
                }
            }
        }
        // With no transaction the `all` stages still run, with the keys that
        // need none. One that shows nothing and wrote nothing does that.
        let nobody = Shows {
            clock: vec![U256::from(input.number()), U256::from(input.timestamp())],
            ..Shows::default()
        };
        let mut shows: Vec<Shows> = (0..count).map(|n| Shows::read(input, n)).collect();
        if shows.is_empty() {
            shows.push(nobody);
        }
        Self {
            input,
            codes,
            shows,
            touched,
            targets,
            placed: BTreeMap::new(),
            remembered: BTreeMap::new(),
        }
    }

    fn reached(&self, hash: U256) -> impl Iterator<Item = (&U256, &Accounts)> {
        self.touched
            .range(hash..)
            .take_while(move |(slot, _)| **slot - hash < U256::from(SPAN))
    }

    /// The accounts with an unplaced target, by the transaction that wrote
    /// it, and `None` for all of them.
    fn open(&self, tx: Option<usize>) -> Accounts {
        self.targets
            .iter()
            .filter(|(target, txs)| {
                !self.placed.contains_key(target) && tx.is_none_or(|tx| txs.contains(&tx))
            })
            .map(|((account, _), _)| *account)
            .collect()
    }

    fn run(&mut self) {
        let with_code = match self.codes.is_empty() {
            true => &[],
            false => CODE_STAGES,
        };
        for (open, places, form) in STAGES.iter().chain(with_code) {
            let running: Vec<(usize, Accounts)> = (0..self.shows.len())
                .map(|tx| (tx, self.open(Some(tx))))
                .filter(|(_, accounts)| !open || !accounts.is_empty())
                .collect();
            let mut hits = Vec::new();
            for at in *places {
                if let (Inside(count), Array) = (at, form) {
                    // An array has no key, so its place brings all of its
                    // transactions.
                    let open = self.open(None);
                    for place in self.remembered.values() {
                        if place.accounts.is_disjoint(&open) {
                            continue;
                        }
                        for by in 0..*count {
                            let path = place.path.plus(U256::from(by)).deref();
                            for tx in &place.txs {
                                self.hit(&path, *tx, Some(&place.accounts), &mut hits);
                            }
                        }
                    }
                    continue;
                }
                for (tx, open) in &running {
                    for (start, accounts) in self.starts(*at, *form, *tx, open) {
                        self.hash(&start, *form, *tx, accounts.as_ref(), &mut hits);
                    }
                }
            }
            self.settle(*open, hits);
        }
    }

    /// Where a stage starts for one transaction.
    fn starts(
        &self,
        at: At,
        form: Form,
        tx: usize,
        open: &Accounts,
    ) -> Vec<(Path, Option<Accounts>)> {
        let count = match at {
            Low(from, to) => {
                let slots = (from..to).map(U256::from);
                return slots.map(|slot| (Path::fixed(slot), None)).collect();
            }
            Roots => return roots().into_iter().map(|root| (root, None)).collect(),
            Names => {
                let mappings = NAMES.iter().flat_map(|(id, slots)| {
                    let root = namespace(id);
                    slots.iter().map(move |slot| root.plus(U256::from(*slot)))
                });
                return mappings.map(|path| (path, None)).collect();
            }
            Code(count) => {
                // `open` is what this transaction wrote and nothing placed.
                let mut starts = Vec::new();
                for account in open {
                    let code = self.codes.get(account);
                    for constant in code.map(|code| constants(code)).unwrap_or_default() {
                        for by in 0..count {
                            let path = Path::fixed(constant).plus(U256::from(by));
                            starts.push((path, Some(Accounts::from([*account]))));
                        }
                    }
                }
                return starts;
            }
            Inside(count) => count,
        };
        let (key_first, near) = match form {
            KeySlot(levels) => (true, matches!(levels, [[Near(_)]])),
            SlotKey(levels) => (false, matches!(levels, [[Near(_)]])),
            _ => unreachable!(),
        };
        self.remembered
            .values()
            .filter(|place| {
                place.txs.contains(&tx)
                    && !place.accounts.is_disjoint(open)
                    && place.path.order.is_none_or(|order| order == key_first)
                    && (!near || !place.accounts.is_disjoint(&self.shows[tx].seeded_by))
            })
            .take(64)
            .flat_map(|place| {
                (0..count).map(|by| {
                    (
                        place.path.plus(U256::from(by)),
                        Some(place.accounts.clone()),
                    )
                })
            })
            .collect()
    }

    fn hash(
        &self,
        start: &Path,
        form: Form,
        tx: usize,
        accounts: Option<&Accounts>,
        hits: &mut Vec<Hit>,
    ) {
        match form {
            Itself => self.hit(start, tx, accounts, hits),
            Array => self.hit(&start.deref(), tx, accounts, hits),
            Text { key_first } => {
                for text in &self.shows[tx].texts {
                    self.hit(&start.text(text, key_first), tx, accounts, hits);
                }
            }
            KeySlot(levels) => self.levels(start, levels, true, tx, accounts, hits),
            SlotKey(levels) => self.levels(start, levels, false, tx, accounts, hits),
        }
    }

    fn levels(
        &self,
        start: &Path,
        levels: &[&[Class]],
        key_first: bool,
        tx: usize,
        accounts: Option<&Accounts>,
        hits: &mut Vec<Hit>,
    ) {
        let keys = self.shows[tx].keys(levels[0]);
        for key in keys {
            if levels.len() > 1 {
                let next = start.key(key, key_first);
                self.levels(&next, &levels[1..], key_first, tx, accounts, hits);
            } else if self
                .reached(level(start.slot, key, key_first))
                .next()
                .is_some()
            {
                self.hit(&start.key(key, key_first), tx, accounts, hits);
            }
        }
    }

    fn hit(&self, path: &Path, tx: usize, accounts: Option<&Accounts>, hits: &mut Vec<Hit>) {
        if self.reached(path.slot).next().is_some() {
            hits.push(Hit {
                path: path.clone(),
                tx,
                accounts: accounts.cloned(),
            });
        }
    }

    fn settle(&mut self, open: bool, mut hits: Vec<Hit>) {
        hits.sort_by_cached_key(|hit| {
            let nearest = U256::MAX - hit.path.slot;
            (nearest, hit.path.steps.len(), rlp(&hit.path.item()))
        });
        for (target, txs) in &self.targets {
            let (account, slot) = target;
            if self.placed.contains_key(target) {
                continue;
            }
            let found = hits.iter().find(|hit| {
                hit.path.slot <= *slot
                    && *slot - hit.path.slot < U256::from(SPAN)
                    && (!open || txs.contains(&hit.tx))
                    && hit.accounts.as_ref().is_none_or(|by| by.contains(account))
            });
            if let Some(hit) = found {
                let path = hit.path.plus(*slot - hit.path.slot);
                self.placed.insert(*target, path);
            }
        }
        for hit in hits {
            let accounts = self
                .reached(hit.path.slot)
                .flat_map(|(_, accounts)| accounts.iter().copied())
                .collect();
            self.remembered
                .entry(hit.path.slot)
                .or_insert_with(|| Remembered {
                    path: hit.path,
                    txs: BTreeSet::new(),
                    accounts,
                })
                .txs
                .insert(hit.tx);
        }
    }

    // --- The stream --------------------------------------------------------

    fn stream(&self) -> Item {
        let input = self.input;
        let grade = match input.value() {
            ValueGrade::Chain => 0,
            ValueGrade::Unverified => 1,
        };
        let coordinate = |index: u64| {
            List(vec![
                int(U256::from(input.chain_id())),
                int(U256::from(input.number())),
                bytes(input.hash().as_slice()),
                int(U256::from(index)),
            ])
        };
        let mut facts: BTreeMap<(u64, Address, usize, U256), Item> = BTreeMap::new();
        let mut fact = |index: u64,
                        account: Address,
                        kind: usize,
                        slot: U256,
                        new: U256,
                        old: Option<U256>,
                        rest: Vec<Item>| {
            let item = List(vec![
                coordinate(index),
                bytes(account.as_slice()),
                int(new),
                List(old.map(int).into_iter().collect()),
                tag(grade),
                List([vec![small(kind)], rest].concat()),
            ]);
            facts.insert((index, account, kind, slot), item);
        };
        let (mut writes, mut located) = (0, 0);
        for account in input.change_list().accounts() {
            let address = account.address;
            for change in &account.storage_changes {
                let path = self.placed.get(&(address, change.slot));
                let origin = path.is_some_and(|path| path.order.is_some());
                let mut old = None;
                let values: BTreeMap<u64, U256> = change
                    .changes
                    .iter()
                    .map(|change| (change.block_access_index.0, change.new_value))
                    .collect();
                for (index, new) in values {
                    let changed = old.map_or(new, |old| old ^ new);
                    let rest = vec![
                        int(change.slot),
                        List(path.map(Path::item).into_iter().collect()),
                        tag(origin.into()),
                        List(Vec::new()),
                        int(changed),
                    ];
                    fact(index, address, 0, change.slot, new, old, rest);
                    writes += 1;
                    located += usize::from(path.is_some());
                    old = Some(new);
                }
            }
            let balances: BTreeMap<u64, U256> = account
                .balance_changes
                .iter()
                .map(|change| (change.block_access_index.0, change.post_balance))
                .collect();
            let nonces: BTreeMap<u64, U256> = account
                .nonce_changes
                .iter()
                .map(|change| (change.block_access_index.0, U256::from(change.new_nonce)))
                .collect();
            for (kind, changes) in [(1, balances), (2, nonces)] {
                let mut old = None;
                for (index, new) in changes {
                    fact(index, address, kind, U256::ZERO, new, old, Vec::new());
                    old = Some(new);
                }
            }
            for change in &account.code_changes {
                let new = hash(&[change.new_code()]);
                let index = change.block_access_index.0;
                fact(index, address, 3, U256::ZERO, new, None, Vec::new());
            }
        }
        let codes = self
            .codes
            .iter()
            .map(|(account, code)| {
                List(vec![
                    bytes(account.as_slice()),
                    bytes(keccak256(code).as_slice()),
                ])
            })
            .collect();
        // No layout names anything here, so a write is located or dark.
        let header = List(vec![
            small(1),
            int(U256::from(input.chain_id())),
            int(U256::from(input.number())),
            bytes(input.hash().as_slice()),
            tag(grade),
            bytes(input.change_list().hash().as_slice()),
            bytes(keccak256(rlp(&List(Vec::new()))).as_slice()),
            bytes(keccak256(rlp(&List(Vec::new()))).as_slice()),
            bytes(keccak256(rlp(&List(vec![List(Vec::new()), List(codes)]))).as_slice()),
            List([writes, 0, located, writes - located].map(small).to_vec()),
            List(self.checks()),
        ]);
        List(vec![header, List(facts.into_values().collect())])
    }

    // --- The log cross-check -----------------------------------------------

    /// The slots an account wrote at one index, each with its path.
    fn written(&self, index: u64, account: Address) -> Vec<(U256, Option<&Path>)> {
        self.input
            .change_list()
            .accounts()
            .iter()
            .filter(|changes| changes.address == account)
            .flat_map(|changes| &changes.storage_changes)
            .filter(|change| {
                let mut changes = change.changes.iter();
                changes.any(|change| change.block_access_index.0 == index)
            })
            .map(|change| (change.slot, self.placed.get(&(account, change.slot))))
            .collect()
    }

    /// The lowest slot the account touched that one of `keys` leads to.
    fn quiet(&self, account: Address, keys: &[Vec<U256>]) -> Option<U256> {
        let accounts = self.input.change_list().accounts();
        let changes = accounts.iter().find(|changes| changes.address == account)?;
        let writes = changes.storage_changes.iter().map(|change| change.slot);
        let touched: BTreeSet<U256> = changes
            .storage_reads
            .iter()
            .copied()
            .chain(writes)
            .collect();
        let mut leads = BTreeSet::new();
        for keys in keys {
            for key_first in [true, false] {
                for base in 0..64 {
                    let base = U256::from(base);
                    leads.insert(
                        keys.iter()
                            .fold(base, |slot, key| level(slot, *key, key_first)),
                    );
                }
            }
            for ((by, _), path) in &self.placed {
                if *by == account {
                    leads.extend(path.rekeyed(keys));
                }
            }
        }
        leads.intersection(&touched).next().copied()
    }

    fn checks(&self) -> Vec<Item> {
        const SYSTEM: Address = address!("fffffffffffffffffffffffffffffffffffffffe");
        let accounts = self.input.change_list().accounts();
        let signature = |text: &str| keccak256(text.as_bytes());
        let transfer = signature("Transfer(address,address,uint256)");
        let approval = signature("Approval(address,address,uint256)");
        // Tag, signature and the slots of each upgrade event.
        let upgrades: [(usize, B256, Vec<U256>); 3] = [
            (
                4,
                signature("Upgraded(address)"),
                vec![
                    roots()[0].slot,
                    hash(&[b"org.zeppelinos.proxy.implementation"]),
                ],
            ),
            (
                5,
                signature("AdminChanged(address,address)"),
                vec![roots()[1].slot, hash(&[b"org.zeppelinos.proxy.admin"])],
            ),
            (
                6,
                signature("BeaconUpgraded(address)"),
                vec![roots()[2].slot],
            ),
        ];
        type Order = (u64, usize, Address, usize);
        let mut checks: BTreeMap<Order, (usize, BTreeSet<U256>)> = BTreeMap::new();
        let mut logged: BTreeSet<(u64, Address, usize)> = BTreeSet::new();
        for (index, tx) in (1u64..).zip(self.input.txs()) {
            for (position, log) in tx.logs.iter().enumerate() {
                let Some(topic) = log.topics.first() else {
                    continue;
                };
                let told = (*topic, log.topics.len(), log.data.len());
                let event = match told {
                    (topic, 3, 32) if topic == transfer => 0,
                    (topic, 4, _) if topic == transfer => 1,
                    (topic, 3, 32) if topic == approval => 2,
                    (topic, 4, _) if topic == approval => 3,
                    (topic, 2, _) if topic == upgrades[0].1 => 4,
                    (topic, 1, 64) if topic == upgrades[1].1 => 5,
                    (topic, 2, _) if topic == upgrades[2].1 => 6,
                    _ => continue,
                };
                let key = |n: usize| U256::from_be_bytes(log.topics[n].0);
                if log.address == SYSTEM {
                    if event == 0 {
                        let listed = [1, 2].iter().all(|n| {
                            let party = Address::from_word(log.topics[*n]);
                            accounts.iter().any(|account| account.address == party)
                        });
                        let verdict = usize::from(!listed);
                        checks.insert((index, position, SYSTEM, 7), (verdict, BTreeSet::new()));
                    }
                    continue;
                }
                let written = self.written(index, log.address);
                let mut slots = BTreeSet::new();
                let answered = if event >= 4 {
                    logged.insert((index, log.address, event));
                    let named = &upgrades[event - 4].2;
                    slots.extend(
                        written
                            .iter()
                            .map(|(slot, _)| *slot)
                            .filter(|slot| named.contains(slot)),
                    );
                    !slots.is_empty()
                } else {
                    let places: Vec<Vec<Vec<U256>>> = match event {
                        0 => [key(1), key(2)]
                            .into_iter()
                            .filter(|holder| !holder.is_zero())
                            .map(|holder| vec![vec![holder]])
                            .collect(),
                        2 => vec![vec![vec![key(1), key(2)], vec![key(2), key(1)]]],
                        3 if key(2).is_zero() => Vec::new(),
                        _ => vec![vec![vec![key(3)]]],
                    };
                    let mut all = event != 0 || !places.is_empty();
                    for keys in places {
                        let mut answers: BTreeSet<U256> = written
                            .iter()
                            .filter(|(_, path)| {
                                path.and_then(|path| path.words.as_ref())
                                    .is_some_and(|words| {
                                        let words: Vec<U256> =
                                            words.iter().map(|(key, _)| *key).collect();
                                        keys.contains(&words)
                                    })
                            })
                            .map(|(slot, _)| *slot)
                            .collect();
                        if answers.is_empty() {
                            answers.extend(self.quiet(log.address, &keys));
                        }
                        all &= !answers.is_empty();
                        slots.extend(answers);
                    }
                    if !all && written.iter().any(|(_, path)| path.is_none()) {
                        continue;
                    }
                    all
                };
                checks.insert(
                    (index, position, log.address, event),
                    ((!answered).into(), slots),
                );
            }
        }
        let last = self.input.txs().len() as u64 + 1;
        for index in 0..=last {
            for account in accounts {
                for (event, _, named) in &upgrades {
                    let slots: BTreeSet<U256> = self
                        .written(index, account.address)
                        .into_iter()
                        .map(|(slot, _)| slot)
                        .filter(|slot| named.contains(slot))
                        .collect();
                    if !slots.is_empty() && !logged.contains(&(index, account.address, *event)) {
                        checks.insert((index, usize::MAX, account.address, *event), (2, slots));
                    }
                }
            }
        }
        checks
            .into_iter()
            .map(|((index, position, account, event), (verdict, slots))| {
                List(vec![
                    int(U256::from(index)),
                    bytes(account.as_slice()),
                    tag(event),
                    List(
                        (position != usize::MAX)
                            .then(|| small(position))
                            .into_iter()
                            .collect(),
                    ),
                    tag(verdict),
                    List(slots.into_iter().map(int).collect()),
                ])
            })
            .collect()
    }
}

/// The crate's stream of a block, given the code of some accounts.
fn with_codes(input: &BlockInput, codes: &Codes) -> FactStream {
    let mut prestate = Prestate::empty();
    for (account, code) in codes {
        prestate = prestate.with_code(*account, code.clone());
    }
    decode(input, &LayoutSet::empty(), &HintSet::default(), &prestate)
}

/// Holds the crate's stream of a block against the second decoder's.
fn compare(name: &str, input: &BlockInput, codes: &Codes) {
    let first = with_codes(input, codes);
    let mut second = Second::new(input, codes);
    second.run();
    for fact in &first.facts {
        let Some(storage) = fact.storage() else {
            continue;
        };
        let place = second.placed.get(&(fact.account, storage.slot));
        assert_eq!(
            place.map(|path| rlp(&path.item())),
            storage.path.as_ref().map(encode_path),
            "{name}: slot {:#x} of {}",
            storage.slot,
            fact.account
        );
    }
    let checks = &first.header.checks;
    assert_eq!(rlp(&second.stream()), first.encode(), "{name}: {checks:#?}");
}

#[test]
fn a_decoder_written_from_the_format_document_gives_the_same_bytes() {
    for name in BLOCKS {
        compare(name, &block(name).input(), &Codes::new());
    }
}

/// Every stage and key class of the profile finds the write that needs it,
/// and the second decoder agrees on each.
#[test]
fn every_stage_places_the_write_made_for_it() {
    let crafted = crafted::block();
    let stream = with_codes(&crafted.input, &crafted.codes);
    for (position, (account, path, placed)) in crafted.places.iter().enumerate() {
        let slot = path.eval();
        let found = stream
            .facts
            .iter()
            .filter(|fact| fact.account == *account)
            .find_map(|fact| fact.storage().filter(|storage| storage.slot == slot))
            .unwrap();
        let expected = placed.then_some(path);
        assert_eq!(
            found.path.as_ref(),
            expected,
            "write {position} of {account}"
        );
    }
    compare("crafted", &crafted.input, &crafted.codes);
    compare("crafted without code", &crafted.input, &Codes::new());
}

/// What runs before the transactions writes at index 0. The `all` stages
/// place such a write in a block with no transaction too, and no `open`
/// stage does, with or without the account's code.
#[test]
fn a_block_with_no_transaction_places_what_needs_none() {
    let account = address!("00000000000000000000000000000000000000aa");
    let slot = |slot: u64| SlotPath::slot(U256::from(slot));
    let base = U256::from_be_bytes(keccak256("a constant").0);
    let placed = [
        SlotPath::at(Root::Erc1967(Erc1967Role::Implementation)),
        slot(5).deref().plus(U256::from(2)),
        slot(3).word_key(U256::from(255), HashOrder::KeySlot),
    ];
    let dark = [
        slot(200).word_key(U256::from(1), HashOrder::KeySlot),
        SlotPath::slot(base).deref(),
    ];
    let mut changes = AccountChanges::new(account);
    changes.storage_changes = placed
        .iter()
        .chain(&dark)
        .map(|path| {
            let change = StorageChange::new(BlockAccessIndex(0), U256::from(1));
            SlotChanges::new(path.eval(), vec![change])
        })
        .collect();
    changes.storage_changes.sort_by_key(|change| change.slot);
    let rlp = alloy_rlp::encode(vec![changes]);
    let code: Bytes = [&[0x7f][..], &be(base)].concat().into();
    let codes = [Codes::new(), Codes::from([(account, code)])];
    for txs in [vec![], vec![TxView::default()]] {
        let list = ChangeList::unverified(&rlp).unwrap();
        let input = BlockInput::simulated(1, list, txs);
        for codes in &codes {
            let stream = with_codes(&input, codes);
            for (path, expected) in placed
                .iter()
                .map(|path| (path, Some(path)))
                .chain(dark.iter().map(|path| (path, None)))
            {
                let mut writes = stream.facts.iter().filter_map(|fact| fact.storage());
                let write = writes.find(|write| write.slot == path.eval()).unwrap();
                assert_eq!(write.path.as_ref(), expected);
            }
            compare("index 0", &input, codes);
        }
    }
}
