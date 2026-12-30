//! Step 0: the places an account's own layouts lead to.
//!
//! A layout says where its hashed storage starts, how the levels follow each
//! other, in which order each hashes and what type of key it takes. So the
//! search asks it first, and spends hashes only on keys the layout would
//! accept. A path is kept when the layout then finds a value at it.

use alloc::{collections::BTreeMap, vec::Vec};

use alloy_primitives::U256;
use ethm_eip8317::{HashStep, KeyType, Layout, SearchPlan, SlotPath, ValueKind, hash_key};

use super::{Found, Hit, Level, Placed, Search, Shown, Start, sort_hits};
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
    /// Hashes left to spend.
    left: usize,
    hits: Vec<Hit>,
}

impl Search<'_> {
    /// Places the writes of every account that has a layout, as far as its
    /// layouts reach.
    pub(super) fn follow_layouts(&self, layouts: &LayoutSet, found: &mut Found) {
        if layouts.is_empty() {
            return;
        }
        let accounts = self.input.change_list().accounts();
        let mut by_account: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        for (position, target) in self.touched.targets.iter().enumerate() {
            by_account.entry(target.account).or_default().push(position);
        }
        for (account, targets) in by_account {
            for layout in layouts.of(accounts[account as usize].address) {
                self.follow(layout, &targets, found);
            }
        }
    }

    /// Follows one layout for the writes at `targets`, which are one
    /// account's, in slot order.
    fn follow(&self, layout: &Layout, targets: &[usize], found: &mut Found) {
        let open: Vec<usize> = targets
            .iter()
            .copied()
            .filter(|position| found.places[*position].is_none())
            .collect();
        let plan = layout.search_plan();
        if open.is_empty() || plan.roots.is_empty() {
            return;
        }
        let target = |position: &usize| &self.touched.targets[*position];
        let mut txs: Vec<u32> = open
            .iter()
            .flat_map(|position| target(position).txs.iter().copied())
            .collect();
        txs.sort_unstable();
        txs.dedup();
        let mut guide = Guide {
            search: self,
            plan,
            slots: Index::new(open.iter().map(|position| target(position).slot).collect()),
            first: Level::new(&self.keys, &txs, guide::FIRST),
            inner: Level::new(&self.keys, &txs, guide::INNER),
            left: guide::HASHES,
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

        let mut hits = guide.hits;
        sort_hits(&mut hits);
        for hit in hits {
            for at in guide.slots.reach(hit.hash) {
                let place = &mut found.places[open[at]];
                let slot = guide.slots.slot(at);
                if place.is_none() {
                    let path = hit.path.clone().plus(slot - hit.hash);
                    if !layout.locate(slot, Some(&path)).hits.is_empty() {
                        *place = Some(Placed {
                            path,
                            supplied: false,
                        });
                    }
                }
            }
        }
    }
}

impl Guide<'_> {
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
        let node = &self.plan.nodes[node];
        let deeper = !node.inner.is_empty() && depth < guide::DEPTH;
        match node.step {
            HashStep::Deref => {
                let bases = &bases[..bases.len().min(self.left)];
                self.left -= bases.len();
                let hashes = grid::derefs(bases);
                for (position, hash) in hashes.iter().enumerate() {
                    self.keep(hash, || path(position).deref());
                }
                if deeper {
                    self.descend(&node.inner, &hashes, &|at| path(at).deref(), txs, depth);
                }
            }
            HashStep::Key(key) => match key.enc.bytes() {
                None => self.words(&node.inner, key, bases, path, txs, depth, deeper),
                Some(enc) => {
                    for tx in txs {
                        for text in self.search.keys.texts(*tx) {
                            let bases = &bases[..bases.len().min(self.left)];
                            self.left -= bases.len();
                            let hashes: Vec<Lanes> = bases
                                .iter()
                                .map(|base| {
                                    lanes(hash_key(grid::word(base), text, key.enc, key.order))
                                })
                                .collect();
                            let path = |at: usize| path(at).bytes_key(text, enc, key.order);
                            for (position, hash) in hashes.iter().enumerate() {
                                self.keep(hash, || path(position));
                            }
                            if deeper {
                                self.descend(&node.inner, &hashes, &path, &[*tx], depth);
                            }
                        }
                    }
                }
            },
        }
    }

    /// A mapping level keyed by a word.
    #[expect(
        clippy::too_many_arguments,
        reason = "one step of a recursion: each argument changes on the way down"
    )]
    fn words(
        &mut self,
        inner: &[(U256, usize)],
        key: KeyType,
        bases: &[Lanes],
        path: &dyn Fn(usize) -> SlotPath,
        txs: &[u32],
        depth: u8,
        deeper: bool,
    ) {
        let inside = keys_of(&self.inner, guide::WHOLE_INNER, key, txs);
        let shown = if depth == 1 {
            &keys_of(&self.first, guide::WHOLE_FIRST, key, txs)
        } else {
            &inside
        };
        if shown.keys.is_empty() {
            return;
        }
        let bases = &bases[..bases.len().min(self.left / shown.keys.len())];
        self.left -= bases.len() * shown.keys.len();
        // The keys whose value is touched itself: what is inside them is
        // looked at whatever class the key is of.
        let mut touched: BTreeMap<Vec<u32>, Vec<(usize, U256, Lanes)>> = BTreeMap::new();
        let (slots, hits) = (&self.slots, &mut self.hits);
        grid::map(key.order, bases, &shown.lanes(), |base, position, hash| {
            let Some(at) = slots.confirm(hash) else {
                return;
            };
            let (word, owners) = (shown.keys[position], shown.owners(position));
            let start = Start {
                path: path(base),
                accounts: None,
            };
            hits.push(start.key(word, key.order).hit(at, owners));
            touched
                .entry(owners.to_vec())
                .or_default()
                .push((base, word, *hash));
        });
        if !deeper {
            return;
        }
        for (owners, found) in touched {
            let hashes: Vec<Lanes> = found.iter().map(|(_, _, hash)| *hash).collect();
            let path = |at: usize| path(found[at].0).word_key(found[at].1, key.order);
            self.descend(inner, &hashes, &path, &owners, depth);
        }
        // A struct is often left alone while a mapping inside it changes, so
        // the likeliest keys go on with nothing touched at their own value.
        for (owners, positions) in inside.groups() {
            let words: Vec<U256> = positions.iter().map(|at| inside.keys[*at]).collect();
            let bases = &bases[..bases.len().min(self.left / words.len())];
            self.left -= bases.len() * words.len();
            let keys: Vec<Lanes> = words.iter().map(|word| lanes(*word)).collect();
            let hashes = grid::map_all(key.order, bases, &keys);
            let path =
                |at: usize| path(at / words.len()).word_key(words[at % words.len()], key.order);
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
