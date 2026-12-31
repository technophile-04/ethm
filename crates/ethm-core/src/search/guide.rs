//! Step 0: the places an account's own layouts lead to.
//!
//! A layout says where its hashed storage starts, how the levels follow each
//! other, in which order each hashes and what type of key it takes. So the
//! search asks it first, and spends hashes only on keys the layout would
//! accept. A path is kept when the layout then finds a value at it.

use alloc::{collections::BTreeMap, vec, vec::Vec};

use alloy_primitives::U256;
use ethm_eip8317::{
    HashStep, KeyType, Layout, LayoutId, SearchPlan, SlotPath, ValueKind, hash_key,
};

use super::{Given, Hit, Level, Search, Shown, Start, sort_hits};
use crate::{
    grid::{self, Lanes, lanes},
    profile::guide,
    sets::LayoutSet,
    touched::Index,
};

/// One layout followed for one account.
struct Guide<'s> {
    search: &'s Search<'s>,
    plan: &'s SearchPlan,
    /// The slots the account wrote.
    slots: Index,
    first: Level,
    inner: Level,
    /// Hashes left to spend. At zero the walk is over.
    left: usize,
    hits: Vec<Hit>,
}

/// Hashes of a mapping level to go on from, by who shows the key: the
/// position of the base and of the key, and the hash.
type Onward<'k> = BTreeMap<&'k [u32], Vec<(u32, u32, Lanes)>>;

impl Search<'_> {
    /// By target: the place its account's layouts lead to. Each layout is
    /// followed as if it were the only one, and the earliest assigned one
    /// that places a write wins, so adding a layout takes no place away.
    pub(super) fn follow_layouts(&self, layouts: &LayoutSet) -> Vec<Option<Given>> {
        let mut given: Vec<Option<Given>> = vec![None; self.touched.targets.len()];
        if layouts.is_empty() {
            return given;
        }
        let accounts = self.input.change_list().accounts();
        let mut by_account: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        for (position, target) in self.touched.targets.iter().enumerate() {
            by_account.entry(target.account).or_default().push(position);
        }
        for (account, targets) in by_account {
            let mut followed: Vec<LayoutId> = Vec::new();
            for layout in layouts.of(accounts[account as usize].address) {
                let done = targets.iter().all(|target| given[*target].is_some());
                if !done && !followed.contains(&layout.id()) {
                    followed.push(layout.id());
                    self.follow(layout, &targets, &mut given);
                }
            }
        }
        given
    }

    /// Follows one layout for the writes at `targets`, which are all of one
    /// account's, in slot order.
    fn follow(&self, layout: &Layout, targets: &[usize], given: &mut [Option<Given>]) {
        let walk = self.walk(layout.search_plan(), targets, guide::HASHES);
        let mut hits = walk.hits;
        sort_hits(&mut hits);
        for hit in hits {
            for at in walk.slots.reach(hit.hash) {
                let given = &mut given[targets[at]];
                let slot = walk.slots.slot(at);
                if given.is_none() {
                    let path = hit.path.clone().plus(slot - hit.hash);
                    if !layout.locate(slot, Some(&path)).hits.is_empty() {
                        *given = Some(Given { path, hint: false });
                    }
                }
            }
        }
    }

    /// Walks a plan with `left` hashes to spend.
    fn walk<'s>(&'s self, plan: &'s SearchPlan, targets: &[usize], left: usize) -> Guide<'s> {
        let target = |position: &usize| &self.touched.targets[*position];
        let mut txs: Vec<u32> = targets
            .iter()
            .flat_map(|position| target(position).txs.iter().copied())
            .collect();
        txs.sort_unstable();
        txs.dedup();
        let mut guide = Guide {
            search: self,
            plan,
            slots: Index::new(targets.iter().map(|at| target(at).slot).collect()),
            // Every key an inner level tries is tried at the first one too.
            first: Level::new(&self.keys, &txs, &[guide::FIRST, guide::INNER].concat()),
            inner: Level::new(&self.keys, &txs, guide::INNER),
            left,
            hits: Vec::new(),
        };
        let mut roots: BTreeMap<usize, Vec<&SlotPath>> = BTreeMap::new();
        for (path, node) in &plan.roots {
            roots.entry(*node).or_default().push(path);
        }
        for (node, paths) in roots {
            let bases: Vec<Lanes> = paths.iter().map(|path| lanes(path.eval())).collect();
            guide.step(node, &bases, &|position| paths[position].clone(), &txs, 1);
        }
        guide
    }
}

impl Guide<'_> {
    /// Pays for `each` hashes from each of `bases`, and gives the bases that
    /// can be paid for. When that is not all of them, the walk ends here.
    fn afford<'b>(&mut self, bases: &'b [Lanes], each: usize) -> &'b [Lanes] {
        let fit = self.left / each;
        if fit < bases.len() {
            self.left = 0;
            &bases[..fit]
        } else {
            self.left -= bases.len() * each;
            bases
        }
    }

    /// Takes the hashing step of one node from each of `bases`, and goes on
    /// from there.
    fn step(
        &mut self,
        node: usize,
        bases: &[Lanes],
        path: &dyn Fn(usize) -> SlotPath,
        txs: &[u32],
        depth: u8,
    ) {
        if bases.is_empty() || self.left == 0 {
            return;
        }
        let node = &self.plan.nodes[node];
        let inner = if depth < guide::DEPTH {
            &node.inner[..]
        } else {
            &[]
        };
        match node.step {
            HashStep::Deref => {
                let hashes = grid::derefs(self.afford(bases, 1));
                for (position, hash) in hashes.iter().enumerate() {
                    self.keep(hash, || path(position).deref());
                }
                self.descend(inner, &hashes, &|at| path(at).deref(), txs, depth);
            }
            HashStep::Key(key) => match key.enc.bytes() {
                None => self.words(inner, key, bases, path, txs, depth),
                Some(enc) => {
                    for tx in txs {
                        for text in self.search.keys.texts(*tx) {
                            let hashes: Vec<Lanes> = self
                                .afford(bases, 1)
                                .iter()
                                .map(|base| {
                                    lanes(hash_key(grid::word(base), text, key.enc, key.order))
                                })
                                .collect();
                            let path = |at: usize| path(at).bytes_key(text, enc, key.order);
                            for (position, hash) in hashes.iter().enumerate() {
                                self.keep(hash, || path(position));
                            }
                            self.descend(inner, &hashes, &path, &[*tx], depth);
                        }
                    }
                }
            },
        }
    }

    /// A mapping level keyed by a word. Every key is hashed once at every
    /// base, and gone inside at most once.
    fn words(
        &mut self,
        inner: &[(U256, usize)],
        key: KeyType,
        bases: &[Lanes],
        path: &dyn Fn(usize) -> SlotPath,
        txs: &[u32],
        depth: u8,
    ) {
        let shown = if depth == 1 {
            keys_of(&self.first, guide::WHOLE_FIRST, key, txs)
        } else {
            keys_of(&self.inner, guide::WHOLE_INNER, key, txs)
        };
        if shown.keys.is_empty() {
            return;
        }
        // A struct is often left alone while a mapping inside it changes, so
        // the likeliest keys go on with nothing touched at their own value.
        let likely = keys_of(&self.inner, guide::WHOLE_INNER, key, txs);
        let likely_by: BTreeMap<U256, &[u32]> = (0..likely.keys.len())
            .filter(|_| !inner.is_empty())
            .map(|position| (likely.keys[position], likely.owners(position)))
            .collect();
        let likely_by: Vec<Option<&[u32]>> = shown
            .keys
            .iter()
            .map(|word| likely_by.get(word).copied())
            .collect();

        let bases = self.afford(bases, shown.keys.len());
        let (mut touched, mut untouched) = (Onward::new(), Onward::new());
        let (slots, hits) = (&self.slots, &mut self.hits);
        grid::map(key.order, bases, &shown.lanes(), |base, position, hash| {
            let onward = (base as u32, position as u32, *hash);
            if let Some(at) = slots.confirm(hash) {
                let owners = shown.owners(position);
                let start = Start {
                    path: path(base),
                    accounts: None,
                };
                hits.push(start.key(shown.keys[position], key.order).hit(at, owners));
                touched.entry(owners).or_default().push(onward);
            } else if let Some(owners) = likely_by[position] {
                untouched.entry(owners).or_default().push(onward);
            }
        });
        for (owners, onward) in touched.into_iter().chain(untouched) {
            let hashes: Vec<Lanes> = onward.iter().map(|(_, _, hash)| *hash).collect();
            let path = |at: usize| {
                let (base, position, _) = onward[at];
                path(base as usize).word_key(shown.keys[position as usize], key.order)
            };
            self.descend(inner, &hashes, &path, owners, depth);
        }
    }

    /// Goes on to every hashed place declared after each of `hashes`.
    fn descend(
        &mut self,
        inner: &[(U256, usize)],
        hashes: &[Lanes],
        path: &dyn Fn(usize) -> SlotPath,
        txs: &[u32],
        depth: u8,
    ) {
        for (offset, node) in inner {
            if self.left == 0 {
                return;
            }
            let bases: Vec<Lanes> = hashes
                .iter()
                .map(|hash| lanes(grid::word(hash).wrapping_add(*offset)))
                .collect();
            self.step(*node, &bases, &|at| path(at).plus(*offset), txs, depth + 1);
        }
    }

    fn keep(&mut self, hash: &Lanes, path: impl Fn() -> SlotPath) {
        if let Some(hash) = self.slots.confirm(hash) {
            self.hits.push(Hit {
                hash,
                path: path(),
                txs: Vec::new(),
                accounts: None,
            });
        }
    }
}

/// The keys to try at a mapping: every value of its key type when the type
/// is at most `whole` bytes wide, and else the keys of `level` it takes.
fn keys_of(level: &Level, whole: u8, key: KeyType, txs: &[u32]) -> Shown {
    if key.bytes <= whole && key.kind != ValueKind::Address {
        Level::of_shared(every_value(key)).shown(txs, |_| true)
    } else {
        level.shown(txs, |word| key.takes(word))
    }
}

/// Every value of a key type of one or two bytes, as `abi.encode` pads it.
fn every_value(key: KeyType) -> Vec<U256> {
    let bits = 8 * usize::from(key.bytes);
    let mut values: Vec<U256> = (0..1u64 << bits)
        .map(U256::from)
        .map(|value| match key.kind {
            ValueKind::Bytes => value << (256 - bits),
            ValueKind::Int if value.bit(bits - 1) => value | (U256::MAX << bits),
            _ => value,
        })
        .filter(|value| key.takes(*value))
        .collect();
    values.sort_unstable();
    values
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
    use alloy_primitives::Address;
    use ethm_eip8317::HashOrder;
    use serde_json::json;

    use super::*;
    use crate::search::Scope;
    use crate::{BlockInput, ChangeList, HintSet, TxView};

    /// Two entries, each keyed by a bool, a bool and a bool, so every level
    /// has two keys and nothing the block shows adds one.
    fn layout() -> Layout {
        let mapping = |value: &str| json!({ "encoding": "mapping", "key": "t_bool", "value": value, "label": "m", "numberOfBytes": "32" });
        let file = json!({
            "compiler": { "language": "Solidity", "version": "0.8.24" },
            "context": { "deployments": [{ "chainId": 1, "address": Address::ZERO }] },
            "storage": [
                { "label": "a", "type": "t_1", "slot": "5000" },
                { "label": "b", "type": "t_1", "slot": "5001" }
            ],
            "types": {
                "t_1": mapping("t_2"), "t_2": mapping("t_3"), "t_3": mapping("t_bool"),
                "t_bool": { "encoding": "inplace", "decodeAs": "bool", "label": "bool", "numberOfBytes": "1" }
            },
        });
        Layout::parse(&serde_json::to_vec(&file).unwrap()).unwrap()
    }

    fn key(path: SlotPath, key: u64) -> SlotPath {
        path.word_key(U256::from(key), HashOrder::KeySlot)
    }

    /// Every key is paid for once at every place, whether or not something
    /// is touched there, and the walk ends when the budget does.
    #[test]
    fn a_walk_hashes_each_key_once_and_ends_with_its_budget() {
        let first = key(SlotPath::slot(U256::from(5000)), 1);
        let deepest = key(key(first.clone(), 0), 1);
        let mut changes = AccountChanges::new(Address::ZERO);
        changes.storage_changes = [&first, &deepest]
            .iter()
            .map(|path| {
                let change = StorageChange::new(BlockAccessIndex(1), U256::from(1));
                SlotChanges::new(path.eval(), vec![change])
            })
            .collect();
        let list = ChangeList::unverified(&alloy_rlp::encode(vec![changes])).unwrap();
        let input = BlockInput::simulated(1, list, vec![TxView::default()]);
        let (search, _) = Search::run(
            &input,
            &LayoutSet::empty(),
            &HintSet::default(),
            Scope::Block,
        );
        let layout = layout();
        let spent = |left: usize| {
            let walk = search.walk(layout.search_plan(), &[0, 1], left);
            (left - walk.left, walk.hits.len())
        };
        // 2 places and 2 keys, then 4 places, then 8.
        assert_eq!(spent(1000), (4 + 8 + 16, 2));
        assert_eq!(spent(28), (28, 2));
        // One place fits of the two, and nothing is looked at inside it.
        assert_eq!(spent(3), (3, 1));
        assert_eq!(spent(0), (0, 0));
    }
}
