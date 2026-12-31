//! The key search: for each written slot, a path that hashes to it.
//!
//! A mapping slot is `keccak256(key ‖ position)`, and the chain publishes the
//! slot and never the key. The search takes keys the block itself shows and
//! positions a compiler would choose, hashes them, and keeps the paths whose
//! hash is a written slot. A path is kept only because its hash was
//! recomputed, so a wrong candidate costs time and never gives a wrong
//! place.
//!
//! What a caller supplies wins, because it is exact: a write takes the place
//! its account's layouts lead to, see [`guide`], then the one a Key Hint
//! gives, then the one the stages of the [`profile`](crate::profile) find.
//! This module is the one interpreter of those stages.
//!
//! Three rules keep the answer free of anything but the inputs.
//!
//! - **The stages see the block alone.** They run the same whatever was
//!   supplied, so no layout and no hint can take the place of another write.
//!   They stop once every write has a place from somewhere.
//!
//! - **Stages, not loops.** A stage reads only what the stages before it
//!   found, and collects every hit before it places any. When several hits
//!   reach one write, the nearest hash wins, then the path with the fewest
//!   steps, then the lowest canonical bytes. So the order candidates are
//!   hashed in never shows.
//! - **A write is placed by its own transactions.** In a stage that skips
//!   transactions with nothing left to place, a key places only writes of
//!   transactions that show it. So a transaction whose writes are finished
//!   takes no key away from another's.
//!
//! A slot with no hash on the way to it, such as a constant an account's
//! code names, gets no path here: the constant says where to look and is no
//! place by itself.

mod guide;

use alloc::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    string::String,
    vec,
    vec::Vec,
};

use alloy_primitives::{Address, U256};
use ethm_eip8317::{BytesKeyEnc, Erc1967Role, HashOrder, Root, SlotPath, Step, hash_key};

use crate::{
    canon::encode_path,
    fact::KeyOrigin,
    grid::{self, Lanes, lanes},
    hints::HintSet,
    input::BlockInput,
    keys::Keys,
    profile::{
        At, CODE_CONSTANTS, CODE_STAGES, Class, Form, INSIDE_PLACES, KECCAK_ROOTS, NAMESPACES,
        PLAIN_NAMESPACES, STAGES, Stage,
    },
    sets::{LayoutSet, Prestate},
    touched::{Target, Touched, is_hashed},
};

/// What the search reads: one block, sorted by what it is asked for.
pub(crate) struct Search<'a> {
    input: &'a BlockInput,
    touched: Touched,
    keys: Keys<'a>,
    scope: Scope,
}

/// Whose writes the caller wants placed.
///
/// It decides when the search may stop, and never what a stage tries. No
/// stage takes back a place, so a write in scope has the place that a search
/// for the whole block gives it.
pub(crate) enum Scope {
    /// Every write of the block.
    Block,
    /// The writes of these accounts. The others get a place or not, and
    /// nothing may be said of them.
    Accounts(BTreeSet<Address>),
}

impl Scope {
    pub(crate) fn holds(&self, account: Address) -> bool {
        match self {
            Self::Block => true,
            Self::Accounts(accounts) => accounts.contains(&account),
        }
    }
}

/// A place that a layout or a hint gives.
#[derive(Clone)]
struct Given {
    path: SlotPath,
    hint: bool,
}

/// A hash with a touched slot after it. Its own slots may hold further
/// mappings and arrays.
#[derive(Clone)]
struct Inside {
    path: SlotPath,
    /// The transactions that show every key of the path.
    txs: Vec<u32>,
    /// The accounts that touched a slot after it.
    accounts: Vec<u32>,
    /// The order its keys are hashed in. A contract has one compiler, so
    /// what is inside is hashed in the same order.
    order: Option<HashOrder>,
}

/// What the search has found so far.
#[derive(Clone)]
pub(crate) struct Found {
    /// By target: the place that wins over what the stages find.
    given: Vec<Option<Given>>,
    /// By target: what the stages found, with nothing taken from `given`.
    places: Vec<Option<SlotPath>>,
    /// By hash, lowest first.
    inside: BTreeMap<U256, Inside>,
}

/// A hash a stage confirmed.
struct Hit {
    hash: U256,
    path: SlotPath,
    txs: Vec<u32>,
    /// When the path starts inside another place or at a constant of an
    /// account's code: the only accounts it can place a write of.
    accounts: Option<Vec<u32>>,
}

/// A place a stage hashes from, with a number of slots after it.
struct Origin {
    slot: U256,
    path: SlotPath,
    txs: Vec<u32>,
    accounts: Option<Vec<u32>>,
}

/// The slots a stage hashes from: `slots` of them after each origin.
struct Bases<'o> {
    origins: Vec<&'o Origin>,
    slots: u64,
}

impl Bases<'_> {
    fn lanes(&self) -> Vec<Lanes> {
        self.origins
            .iter()
            .flat_map(|origin| {
                (0..self.slots).map(|slot| lanes(origin.slot.wrapping_add(U256::from(slot))))
            })
            .collect()
    }

    /// What a path from the base at `position` starts with.
    fn start(&self, position: usize) -> Start<'_> {
        let slots = self.slots as usize;
        let origin = self.origins[position / slots];
        Start {
            path: origin
                .path
                .clone()
                .plus(U256::from(position as u64 % self.slots)),
            accounts: origin.accounts.as_deref(),
        }
    }
}

/// The beginning of a path. It is built only once a hash is confirmed.
struct Start<'o> {
    path: SlotPath,
    accounts: Option<&'o [u32]>,
}

impl Start<'_> {
    fn key(mut self, key: U256, order: HashOrder) -> Self {
        self.path = self.path.word_key(key, order);
        self
    }

    fn hit(self, hash: U256, txs: &[u32]) -> Hit {
        Hit {
            hash,
            path: self.path,
            txs: txs.to_vec(),
            accounts: self.accounts.map(<[u32]>::to_vec),
        }
    }
}

/// Which writes are still to be placed when a stage starts.
struct Open {
    /// By transaction: the accounts it wrote an unplaced slot of, sorted.
    by_tx: Vec<Vec<u32>>,
    /// Every account with an unplaced slot, sorted.
    accounts: Vec<u32>,
}

/// One mapping level of a stage: the keys to try, by who shows them.
struct Level {
    of_tx: BTreeMap<u32, Vec<U256>>,
    shared: Vec<U256>,
}

/// The keys of one level for a group of transactions, each once.
struct Shown {
    keys: Vec<U256>,
    /// For each key but the shared ones at the end, which transactions show
    /// it.
    owners: Vec<core::ops::Range<usize>>,
    txs: Vec<u32>,
    all: Vec<u32>,
}

impl Level {
    fn new(keys: &Keys, txs: &[u32], classes: &[Class]) -> Self {
        Self {
            of_tx: txs
                .iter()
                .map(|tx| (*tx, keys.of_tx(*tx, classes)))
                .collect(),
            shared: keys.shared(classes),
        }
    }

    /// The same keys, sorted, for every transaction.
    fn of_shared(shared: Vec<U256>) -> Self {
        Self {
            of_tx: BTreeMap::new(),
            shared,
        }
    }

    /// The keys `txs` show that `takes` accepts.
    fn shown(&self, txs: &[u32], takes: impl Fn(U256) -> bool) -> Shown {
        let mut pairs: Vec<(U256, u32)> = Vec::new();
        for tx in txs {
            pairs.extend(
                self.of_tx
                    .get(tx)
                    .into_iter()
                    .flatten()
                    .filter(|key| takes(**key) && self.shared.binary_search(key).is_err())
                    .map(|key| (*key, *tx)),
            );
        }
        pairs.sort_unstable();
        let mut shown = Shown {
            keys: Vec::new(),
            owners: Vec::new(),
            txs: Vec::with_capacity(pairs.len()),
            all: txs.to_vec(),
        };
        for same in pairs.chunk_by(|a, b| a.0 == b.0) {
            let from = shown.txs.len();
            shown.txs.extend(same.iter().map(|(_, tx)| *tx));
            shown.keys.push(same[0].0);
            shown.owners.push(from..shown.txs.len());
        }
        shown
            .keys
            .extend(self.shared.iter().copied().filter(|key| takes(*key)));
        shown
    }
}

impl Shown {
    /// The transactions that show the key at `position`, sorted.
    fn owners(&self, position: usize) -> &[u32] {
        match self.owners.get(position) {
            Some(range) => &self.txs[range.clone()],
            None => &self.all,
        }
    }

    /// The positions of the keys, grouped by who shows them.
    fn groups(&self) -> BTreeMap<&[u32], Vec<usize>> {
        let mut groups: BTreeMap<&[u32], Vec<usize>> = BTreeMap::new();
        for position in 0..self.keys.len() {
            groups
                .entry(self.owners(position))
                .or_default()
                .push(position);
        }
        groups
    }

    fn lanes(&self) -> Vec<Lanes> {
        self.keys.iter().map(|key| lanes(*key)).collect()
    }
}

/// Every string whose hash is a slot the search knows, as a path.
fn fixed_roots() -> impl Iterator<Item = SlotPath> {
    let namespaces = NAMESPACES
        .iter()
        .map(|(id, _)| *id)
        .chain(PLAIN_NAMESPACES)
        .map(|id| Root::Erc7201(String::from(id)));
    Erc1967Role::ALL
        .into_iter()
        .map(Root::Erc1967)
        .chain(namespaces)
        .chain(KECCAK_ROOTS.map(|id| Root::Keccak(String::from(id))))
        .map(SlotPath::at)
}

/// The 32-byte constants a contract pushes, which is where a namespace
/// shows in code.
fn constants(code: &[u8]) -> Vec<U256> {
    let mut found = Vec::new();
    let mut at = 0;
    while at < code.len() && found.len() < CODE_CONSTANTS {
        let op = code[at];
        at += 1;
        if !(0x60..=0x7f).contains(&op) {
            continue;
        }
        let size = usize::from(op - 0x5f);
        if size == 32
            && let Some(operand) = code.get(at..at + 32)
        {
            let value = U256::from_be_slice(operand);
            // A low value is a number, and one of mostly ones is a mask.
            let is_base = !(value >> 128usize).is_zero() && value.count_zeros() > 64;
            if is_base && !found.contains(&value) {
                found.push(value);
            }
        }
        at += size;
    }
    found
}

/// Whether two sorted lists share a member.
fn meet(a: &[u32], b: &[u32]) -> bool {
    a.iter().any(|member| b.binary_search(member).is_ok())
}

/// Whether a stage takes its keys from [`Class::Near`].
fn is_near(form: Form) -> bool {
    let Form::Map(_, levels) = form else {
        return false;
    };
    levels
        .iter()
        .any(|classes| matches!(classes, [Class::Near(_)]))
}

/// The order the mapping levels of a path are hashed in.
fn order_of(path: &SlotPath) -> Option<HashOrder> {
    path.steps().iter().find_map(|step| match step {
        Step::Key { order, .. } => Some(*order),
        _ => None,
    })
}

impl Found {
    /// The place of a target, and where its keys came from.
    pub(crate) fn place(&self, target: usize) -> Option<(&SlotPath, KeyOrigin)> {
        let (path, hint) = match &self.given[target] {
            Some(given) => (&given.path, given.hint),
            None => (self.places[target].as_ref()?, false),
        };
        Some((path, KeyOrigin::of(Some(path), hint)))
    }

    /// The targets with no place from anywhere.
    fn wanted(&self) -> impl Iterator<Item = usize> {
        (0..self.places.len())
            .filter(|target| self.given[*target].is_none() && self.places[*target].is_none())
    }
}

impl<'a> Search<'a> {
    /// Reads what the search needs out of a block, and places what the
    /// block, its layouts and its hints can place.
    pub(crate) fn run(
        input: &'a BlockInput,
        layouts: &LayoutSet,
        hints: &HintSet,
        scope: Scope,
    ) -> (Self, Found) {
        let search = Self {
            input,
            touched: Touched::new(input),
            keys: Keys::collect(input, is_hashed),
            scope,
        };
        let given = search.follow_layouts(layouts);
        let mut found = Found {
            places: vec![None; given.len()],
            given,
            inside: BTreeMap::new(),
        };
        search.give(hints, &mut found);
        search.stages(STAGES, &Prestate::empty(), &mut found);
        (search, found)
    }

    /// Gives every target the place its hint has for it, unless a layout or
    /// an earlier hint gave it one.
    pub(crate) fn give(&self, hints: &HintSet, found: &mut Found) {
        for (target, given) in self.touched.targets.iter().zip(&mut found.given) {
            if given.is_none()
                && let Some(path) = hints.path(target.slot)
            {
                *given = Some(Given {
                    path: path.clone(),
                    hint: true,
                });
            }
        }
    }

    /// The keys the block shows.
    pub(crate) fn keys(&self) -> &Keys<'_> {
        &self.keys
    }

    /// Whose writes the search is for.
    pub(crate) fn scope(&self) -> &Scope {
        &self.scope
    }

    /// Runs `stages` in order. The rest of them cannot matter once every
    /// target in scope has a place.
    fn stages(&self, stages: &[Stage], prestate: &Prestate, found: &mut Found) {
        for stage in stages {
            if self.wanted(found).next().is_none() {
                return;
            }
            self.stage(stage, prestate, found);
        }
    }

    /// What the constants in supplied code add to `found`.
    pub(crate) fn with_code<'f>(&self, found: &'f Found, prestate: &Prestate) -> Cow<'f, Found> {
        if !prestate.has_code() {
            return Cow::Borrowed(found);
        }
        let mut found = found.clone();
        self.stages(CODE_STAGES, prestate, &mut found);
        Cow::Owned(found)
    }

    /// The position of a slot an account wrote, when the search may place
    /// it.
    pub(crate) fn target(&self, account: Address, slot: U256) -> Option<usize> {
        self.touched.target(account, slot)
    }

    /// The targets in scope with no place from anywhere.
    fn wanted(&self, found: &Found) -> impl Iterator<Item = &Target> {
        let accounts = self.input.change_list().accounts();
        found
            .wanted()
            .map(|target| &self.touched.targets[target])
            .filter(|target| self.scope.holds(accounts[target.account as usize].address))
    }

    /// The written slots of the block that have no place yet, with who wrote
    /// them. None when every write in scope has one.
    ///
    /// Those out of scope are in it, for what is supplied for a block must
    /// not depend on who asks. All of them are known by then: with a write in
    /// scope left over, no stage was left out.
    pub(crate) fn unplaced(&self, found: &Found) -> Vec<(Address, U256)> {
        if self.wanted(found).next().is_none() {
            return Vec::new();
        }
        let accounts = self.input.change_list().accounts();
        let wanted = found.wanted().map(|target| &self.touched.targets[target]);
        wanted
            .map(|target| (accounts[target.account as usize].address, target.slot))
            .collect()
    }

    /// The accounts in scope with a write that has no place yet, each once.
    pub(crate) fn unplaced_accounts(&self, found: &Found) -> Vec<Address> {
        let accounts = self.input.change_list().accounts();
        let wanted: BTreeSet<u32> = self.wanted(found).map(|target| target.account).collect();
        wanted
            .into_iter()
            .map(|account| accounts[account as usize].address)
            .collect()
    }

    /// What the stages have not placed, whether or not it was given a place.
    fn open(&self, found: &Found) -> Open {
        let mut open = Open {
            by_tx: vec![Vec::new(); self.input.txs().len()],
            accounts: Vec::new(),
        };
        for (target, place) in self.touched.targets.iter().zip(&found.places) {
            if place.is_none() {
                open.accounts.push(target.account);
                for tx in &target.txs {
                    open.by_tx[*tx as usize].push(target.account);
                }
            }
        }
        for accounts in open.by_tx.iter_mut().chain([&mut open.accounts]) {
            accounts.sort_unstable();
            accounts.dedup();
        }
        open
    }

    /// Runs one stage: collects every hit, then places them.
    fn stage(&self, stage: &Stage, prestate: &Prestate, found: &mut Found) {
        let open = self.open(found);
        let txs: Vec<u32> = (0..open.by_tx.len() as u32)
            .filter(|tx| !stage.open || !open.by_tx[*tx as usize].is_empty())
            .collect();
        // What a system call wrote belongs to no transaction, and an open
        // stage places only what a transaction wrote.
        if stage.open && txs.is_empty() {
            return;
        }
        let levels: Vec<Level> = match stage.form {
            Form::Map(_, levels) => levels
                .iter()
                .map(|classes| Level::new(&self.keys, &txs, classes))
                .collect(),
            _ => Vec::new(),
        };
        let mut hits = Vec::new();
        for at in stage.at {
            let origins = self.origins(*at, stage.form, &txs, &open, prestate, found);
            let slots = match at {
                At::Low(from, to) => to - from,
                At::Inside(slots) | At::Code(slots) => *slots,
                At::Names | At::Roots => 1,
            };
            // Places the same transactions may look inside are hashed
            // together, so a key two of them show is hashed once.
            let mut groups: BTreeMap<&[u32], Vec<&Origin>> = BTreeMap::new();
            for origin in &origins {
                groups.entry(&origin.txs).or_default().push(origin);
            }
            for (txs, origins) in groups {
                let bases = Bases { origins, slots };
                match stage.form {
                    Form::Itself => {
                        for (position, base) in bases.lanes().iter().enumerate() {
                            if let Some(hash) = self.touched.index.confirm(base) {
                                hits.push(bases.start(position).hit(hash, txs));
                            }
                        }
                    }
                    Form::Array => {
                        let hashes = grid::derefs(&bases.lanes());
                        for (position, hash) in hashes.iter().enumerate() {
                            if let Some(hash) = self.touched.index.confirm(hash) {
                                let mut start = bases.start(position);
                                start.path = start.path.deref();
                                hits.push(start.hit(hash, txs));
                            }
                        }
                    }
                    Form::Map(order, _) => self.map(
                        order,
                        &levels,
                        &bases.lanes(),
                        &|position| bases.start(position),
                        txs,
                        &mut hits,
                    ),
                    Form::Text(order) => self.texts(order, &bases, txs, &mut hits),
                }
            }
        }
        self.settle(stage.open, hits, found);
    }

    /// The places a stage hashes from, each with the transactions whose keys
    /// it is tried with.
    fn origins(
        &self,
        at: At,
        form: Form,
        txs: &[u32],
        open: &Open,
        prestate: &Prestate,
        found: &Found,
    ) -> Vec<Origin> {
        let anywhere = |path: SlotPath| Origin {
            slot: path.eval(),
            path,
            txs: txs.to_vec(),
            accounts: None,
        };
        match at {
            At::Low(from, _) => vec![anywhere(SlotPath::slot(U256::from(from)))],
            At::Roots => fixed_roots().map(anywhere).collect(),
            At::Names => NAMESPACES
                .iter()
                .flat_map(|(id, slots)| {
                    let root = SlotPath::at(Root::Erc7201(String::from(*id)));
                    slots
                        .iter()
                        .map(move |slot| root.clone().plus(U256::from(*slot)))
                })
                .map(anywhere)
                .collect(),
            At::Inside(_) => {
                let mut taken = vec![0; self.input.txs().len()];
                found
                    .inside
                    .iter()
                    .filter_map(|(hash, inside)| {
                        let txs = match form {
                            // The place itself is the key, so every
                            // transaction that shows it takes part.
                            Form::Itself | Form::Array => {
                                if !meet(&inside.accounts, &open.accounts) {
                                    return None;
                                }
                                inside.txs.clone()
                            }
                            Form::Map(order, _) | Form::Text(order) => {
                                if inside.order.is_some_and(|other| other != order) {
                                    return None;
                                }
                                let near = is_near(form);
                                let mut own = Vec::new();
                                for tx in &inside.txs {
                                    let taken = &mut taken[*tx as usize];
                                    if *taken < INSIDE_PLACES
                                        && meet(&open.by_tx[*tx as usize], &inside.accounts)
                                        && (!near || self.logged_near(*tx, &inside.accounts))
                                    {
                                        *taken += 1;
                                        own.push(*tx);
                                    }
                                }
                                own
                            }
                        };
                        (!txs.is_empty()).then(|| Origin {
                            slot: *hash,
                            path: inside.path.clone(),
                            txs,
                            accounts: Some(inside.accounts.clone()),
                        })
                    })
                    .collect()
            }
            At::Code(_) => {
                let accounts = self.input.change_list().accounts();
                let mut origins = Vec::new();
                for account in &open.accounts {
                    let Some(code) = prestate.code(accounts[*account as usize].address) else {
                        continue;
                    };
                    let own: Vec<u32> = txs
                        .iter()
                        .copied()
                        .filter(|tx| open.by_tx[*tx as usize].binary_search(account).is_ok())
                        .collect();
                    if own.is_empty() {
                        continue;
                    }
                    origins.extend(constants(code).into_iter().map(|constant| Origin {
                        slot: constant,
                        path: SlotPath::slot(constant),
                        txs: own.clone(),
                        accounts: Some(vec![*account]),
                    }));
                }
                origins
            }
        }
    }

    /// Whether one of `accounts` logged an integer that transaction `tx`
    /// looks near.
    fn logged_near(&self, tx: u32, accounts: &[u32]) -> bool {
        let known = self.input.change_list().accounts();
        accounts.iter().any(|account| {
            let address = known[*account as usize].address;
            self.keys.near_by(tx).contains(&address)
        })
    }

    /// Mapping levels from `bases` down. Each path takes all its keys from
    /// one transaction of `txs`.
    fn map<'o>(
        &self,
        order: HashOrder,
        levels: &[Level],
        bases: &[Lanes],
        start: &dyn Fn(usize) -> Start<'o>,
        txs: &[u32],
        hits: &mut Vec<Hit>,
    ) {
        let Some((level, inner)) = levels.split_first() else {
            return;
        };
        let shown = level.shown(txs, |_| true);
        if inner.is_empty() {
            grid::map(order, bases, &shown.lanes(), |base, key, hash| {
                if let Some(hash) = self.touched.index.confirm(hash) {
                    let start = start(base).key(shown.keys[key], order);
                    hits.push(start.hit(hash, shown.owners(key)));
                }
            });
            return;
        }
        for (owners, positions) in shown.groups() {
            let keys: Vec<U256> = positions.iter().map(|at| shown.keys[*at]).collect();
            let lanes: Vec<Lanes> = keys.iter().map(|key| grid::lanes(*key)).collect();
            let next = grid::map_all(order, bases, &lanes);
            let start = |position: usize| {
                start(position / keys.len()).key(keys[position % keys.len()], order)
            };
            self.map(order, inner, &next, &start, owners, hits);
        }
    }

    /// One mapping level keyed by each byte string of each of `txs`.
    fn texts(&self, order: HashOrder, bases: &Bases<'_>, txs: &[u32], hits: &mut Vec<Hit>) {
        // Solidity hashes the bytes as they are, Vyper their hash.
        let enc = match order {
            HashOrder::KeySlot => BytesKeyEnc::Raw,
            HashOrder::SlotKey => BytesKeyEnc::Hashed,
        };
        for tx in txs {
            for text in self.keys.texts(*tx) {
                for (position, base) in bases.lanes().iter().enumerate() {
                    let hash = hash_key(grid::word(base), text, enc.into(), order);
                    if let Some(hash) = self.touched.index.confirm(&lanes(hash)) {
                        let mut start = bases.start(position);
                        start.path = start.path.bytes_key(text, enc, order);
                        hits.push(start.hit(hash, &[*tx]));
                    }
                }
            }
        }
    }

    /// Places what the hits of one stage reach, and remembers each as a place
    /// to look inside. With `own` a hit places only writes of transactions
    /// that show it.
    fn settle(&self, own: bool, mut hits: Vec<Hit>, found: &mut Found) {
        sort_hits(&mut hits);
        for hit in hits {
            for position in self.touched.targets_after(hit.hash) {
                let target = &self.touched.targets[position];
                let place = &mut found.places[position];
                if place.is_none()
                    && (!own || meet(&target.txs, &hit.txs))
                    && hit
                        .accounts
                        .as_ref()
                        .is_none_or(|accounts| accounts.binary_search(&target.account).is_ok())
                {
                    *place = Some(hit.path.clone().plus(target.slot - hit.hash));
                }
            }
            match found.inside.entry(hit.hash) {
                Entry::Occupied(mut known) => {
                    let txs = &mut known.get_mut().txs;
                    txs.extend(&hit.txs);
                    txs.sort_unstable();
                    txs.dedup();
                }
                Entry::Vacant(new) => {
                    new.insert(Inside {
                        accounts: self.touched.accounts_after(hit.hash),
                        order: order_of(&hit.path),
                        path: hit.path,
                        txs: hit.txs,
                    });
                }
            }
        }
    }
}

/// Sorts hits so that the first one to reach a slot is its place: the nearest
/// hash, then the fewest steps, then the lowest canonical bytes.
fn sort_hits(hits: &mut [Hit]) {
    hits.sort_by(|a, b| {
        b.hash
            .cmp(&a.hash)
            .then_with(|| a.path.steps().len().cmp(&b.path.steps().len()))
            .then_with(|| encode_path(&a.path).cmp(&encode_path(&b.path)))
    });
}
