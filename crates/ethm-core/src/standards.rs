//! The standards table: a few events whose meaning a standard fixes, held
//! against the writes of the transaction that emitted them.
//!
//! This is a table of standards and never a handler for one contract. It
//! knows which places an event names, and it checks that the emitter wrote
//! them. It knows nothing about amounts.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::String,
    vec,
    vec::Vec,
};

use alloy_primitives::{Address, B256, U256, keccak256};
use ethm_eip8317::{Erc1967Role, HashOrder, KeyEnc, Root, SlotPath, Step};

use crate::{
    canon::{check_order, event_tag},
    fact::{CrossCheck, Event, Fact, Verdict},
    grid::{self, Lanes, lanes},
    input::BlockInput,
    verify::Log,
};

/// The slots ERC-1967 owns, and the events that announce a write to each.
const ERC1967: [(Erc1967Role, Event); 3] = [
    (Erc1967Role::Implementation, Event::Upgraded),
    (Erc1967Role::Admin, Event::AdminChanged),
    (Erc1967Role::Beacon, Event::BeaconUpgraded),
];

/// The slots the ZeppelinOS proxies used for the same two roles before
/// ERC-1967, with the same events.
const LEGACY: [(&str, Event); 2] = [
    ("org.zeppelinos.proxy.implementation", Event::Upgraded),
    ("org.zeppelinos.proxy.admin", Event::AdminChanged),
];

/// The address EIP-7708 logs ETH transfers from.
const SYSTEM: Address = Address::new([
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xfe,
]);

/// Every slot a standard owns, with the event that announces a write to it:
/// the ERC-1967 slots and the ZeppelinOS slots before them. Both sides of
/// the check read this one table.
fn owned_slots() -> Vec<(U256, Event)> {
    let standard = ERC1967
        .iter()
        .map(|(role, event)| (Root::Erc1967(*role).eval(), *event));
    let legacy = LEGACY
        .iter()
        .map(|(id, event)| (Root::Keccak(String::from(*id)).eval(), *event));
    standard.chain(legacy).collect()
}

/// The table events, with what tells one log from another: the signature
/// hash, the number of topics and, where two standards share both, the
/// length of the data.
struct Signatures([(B256, Event, usize, Option<usize>); 7]);

impl Signatures {
    fn new() -> Self {
        let hash = |text: &str| keccak256(text.as_bytes());
        let transfer = hash("Transfer(address,address,uint256)");
        let approval = hash("Approval(address,address,uint256)");
        let admin = hash("AdminChanged(address,address)");
        Self([
            (transfer, Event::Erc20Transfer, 3, Some(32)),
            (transfer, Event::Erc721Transfer, 4, None),
            (approval, Event::Erc20Approval, 3, Some(32)),
            (approval, Event::Erc721Approval, 4, None),
            (hash("Upgraded(address)"), Event::Upgraded, 2, None),
            (admin, Event::AdminChanged, 1, Some(64)),
            (
                hash("BeaconUpgraded(address)"),
                Event::BeaconUpgraded,
                2,
                None,
            ),
        ])
    }

    fn event_of(&self, log: &Log) -> Option<Event> {
        let first = log.topics.first()?;
        self.0
            .iter()
            .find(|(signature, _, topics, data)| {
                signature == first
                    && log.topics.len() == *topics
                    && data.is_none_or(|length| log.data.len() == length)
            })
            .map(|(_, event, _, _)| *event)
    }
}

/// The word keys of a path's mapping levels, outermost first. `None` when a
/// level is keyed by a byte string or the path has a deref in it.
fn word_keys(path: &SlotPath) -> Option<Vec<U256>> {
    path.steps()
        .iter()
        .filter_map(|step| match step {
            Step::Key { key, enc, .. } => {
                Some((*enc == KeyEnc::Word).then(|| U256::from_be_slice(key)))
            }
            Step::Deref => Some(None),
            Step::Add(_) => None,
        })
        .collect()
}

/// The same path with other word keys. `None` when it takes a different
/// number of them.
fn rekey(path: &SlotPath, keys: &[U256]) -> Option<SlotPath> {
    let mut next = keys.iter();
    let mut to = SlotPath::at(path.root().clone());
    for step in path.steps() {
        to = match step {
            Step::Key { order, .. } => to.word_key(*next.next()?, *order),
            Step::Add(n) => to.plus(*n),
            Step::Deref => return None,
        };
    }
    next.next().is_none().then_some(to)
}

/// How many low slots are tried as the base of a mapping that an event names
/// and no write of the transaction shows.
const QUIET_BASES: u64 = 64;

/// A write of one transaction to one account.
struct Write {
    slot: U256,
    placed: bool,
    keys: Option<Vec<U256>>,
}

/// The key lists that would answer one place an event names: any of them
/// will do.
type Alternatives = Vec<Vec<U256>>;

/// What one account touched in the block.
#[derive(Default)]
struct Account {
    /// Every slot it read or wrote.
    slots: BTreeSet<U256>,
    /// The distinct paths of its placed writes, with their keys left out.
    shapes: BTreeSet<SlotPath>,
}

impl Account {
    /// The slot that answers an event without showing as a write of its
    /// transaction. A slot written back to the value it had comes out of
    /// EIP-7928 as a read, and a slot another transaction changed is listed
    /// under that one. A balance that goes up and down by the same amount
    /// inside one transaction is the common case.
    ///
    /// The answer is still checked by hash: a slot counts only when it is
    /// the event's keys hashed over a mapping base, and the Change List lists
    /// it. Of several the lowest is the answer.
    fn quiet(&self, alternatives: &Alternatives) -> Option<U256> {
        let low: Vec<Lanes> = (0..QUIET_BASES)
            .map(|slot| lanes(U256::from(slot)))
            .collect();
        let mut answers: Vec<U256> = Vec::new();
        for keys in alternatives {
            answers.extend(
                self.shapes
                    .iter()
                    .filter_map(|shape| rekey(shape, keys))
                    .map(|path| path.eval()),
            );
            for order in [HashOrder::KeySlot, HashOrder::SlotKey] {
                let hashes = keys.iter().fold(low.clone(), |bases, key| {
                    grid::map_all(order, &bases, &[lanes(*key)])
                });
                answers.extend(hashes.iter().map(grid::word));
            }
        }
        answers
            .into_iter()
            .filter(|slot| self.slots.contains(slot))
            .min()
    }
}

/// The places an ERC-20 or ERC-721 event says its emitter wrote.
fn named_places(event: Event, log: &Log) -> Vec<Alternatives> {
    let topic = |n: usize| U256::from_be_bytes(log.topics[n].0);
    match event {
        // A transfer names the balance of both holders whatever the amount.
        // A token that moves nothing still stores each balance back, and the
        // Change List lists that slot as touched, so a real transfer of zero
        // is answered. A log from code that never goes near a balance is
        // not: that is how a transfer is forged to put an address in a
        // history.
        Event::Erc20Transfer => [topic(1), topic(2)]
            .into_iter()
            .filter(|holder| !holder.is_zero())
            .map(|holder| vec![vec![holder]])
            .collect(),
        Event::Erc20Approval => {
            let (owner, spender) = (topic(1), topic(2));
            vec![vec![vec![owner, spender], vec![spender, owner]]]
        }
        // Clearing an approval that was never set writes nothing.
        Event::Erc721Approval if topic(2).is_zero() => Vec::new(),
        Event::Erc721Transfer | Event::Erc721Approval => vec![vec![vec![topic(3)]]],
        Event::Upgraded | Event::AdminChanged | Event::BeaconUpgraded | Event::EthTransfer => {
            Vec::new()
        }
    }
}

/// The events that announce a write to a slot a standard owns.
const OWNED: [Event; 3] = [Event::Upgraded, Event::AdminChanged, Event::BeaconUpgraded];

/// Holds every table event of the block against the storage Facts of its
/// transaction, and every write to a slot a standard owns against the logs.
///
/// Only the accounts that `holds` accepts are checked, and `facts` has all of
/// theirs. A check reads the storage of no account but its own.
pub(crate) fn cross_check(
    input: &BlockInput,
    facts: &[Fact],
    holds: impl Fn(Address) -> bool,
) -> Vec<CrossCheck> {
    let mut accounts: BTreeMap<Address, Account> = BTreeMap::new();
    // Whose balance changed where. An ETH transfer has no slot: its place is
    // the balance of both parties.
    let mut balances: BTreeSet<(u32, Address)> = BTreeSet::new();
    for account in input.change_list().accounts() {
        let slots = &mut accounts.entry(account.address).or_default().slots;
        if holds(account.address) {
            slots.extend(account.storage_reads.iter().copied());
            slots.extend(account.storage_changes.iter().map(|changes| changes.slot));
        }
        for change in &account.balance_changes {
            balances.insert((change.block_access_index.0 as u32, account.address));
        }
    }
    let mut writes: BTreeMap<(u32, Address), Vec<Write>> = BTreeMap::new();
    for fact in facts {
        let Some(storage) = fact.storage() else {
            continue;
        };
        let keys = storage.path.as_ref().and_then(word_keys);
        if let (Some(path), Some(keys)) = (&storage.path, &keys)
            && let Some(shape) = rekey(path, &vec![U256::ZERO; keys.len()])
        {
            let account = accounts.entry(fact.account).or_default();
            account.shapes.insert(shape);
        }
        writes
            .entry((fact.at.idx, fact.account))
            .or_default()
            .push(Write {
                slot: storage.slot,
                placed: storage.path.is_some(),
                keys,
            });
    }

    let signatures = Signatures::new();
    let owned_slots = owned_slots();
    let owned = |event: Event, written: &[Write]| -> Vec<U256> {
        written
            .iter()
            .map(|write| write.slot)
            .filter(|slot| owned_slots.contains(&(*slot, event)))
            .collect()
    };
    let nobody = Account::default();
    let mut checks = Vec::new();
    // (idx, account, event) of every table event seen, for the write side.
    let mut announced: BTreeSet<(u32, Address, u8)> = BTreeSet::new();
    let mut quiet: BTreeMap<(Address, Alternatives), Option<U256>> = BTreeMap::new();
    for (idx, tx) in (1u32..).zip(input.txs()) {
        for (position, log) in (0u32..).zip(&tx.logs) {
            if !holds(log.address) {
                continue;
            }
            let Some(event) = signatures.event_of(log) else {
                continue;
            };
            let mut check = CrossCheck {
                idx,
                account: log.address,
                event,
                log: Some(position),
                verdict: Verdict::Matched,
                slots: Vec::new(),
            };
            if log.address == SYSTEM {
                if event != Event::Erc20Transfer {
                    continue;
                }
                check.event = Event::EthTransfer;
                // A party whose balance comes back to where it started has
                // no balance change, and the Change List still lists it.
                let answered = [1, 2].into_iter().all(|n| {
                    let party = Address::from_word(log.topics[n]);
                    balances.contains(&(idx, party)) || accounts.contains_key(&party)
                });
                if !answered {
                    check.verdict = Verdict::LogWithoutWrite;
                }
                checks.push(check);
                continue;
            }
            let written = writes
                .get(&(idx, log.address))
                .map_or(&[][..], Vec::as_slice);
            if OWNED.contains(&event) {
                announced.insert((idx, log.address, event_tag(event)));
                check.slots = owned(event, written);
                if check.slots.is_empty() {
                    check.verdict = Verdict::LogWithoutWrite;
                }
            } else {
                let account = accounts.get(&log.address).unwrap_or(&nobody);
                let places = named_places(event, log);
                // A transfer from nobody to nobody names no balance, so
                // nothing can answer it.
                let mut answered = event != Event::Erc20Transfer || !places.is_empty();
                for alternatives in places {
                    let before = check.slots.len();
                    check.slots.extend(
                        written
                            .iter()
                            .filter(|write| {
                                write
                                    .keys
                                    .as_ref()
                                    .is_some_and(|keys| alternatives.contains(keys))
                            })
                            .map(|write| write.slot),
                    );
                    if check.slots.len() == before {
                        let answer = *quiet
                            .entry((log.address, alternatives))
                            .or_insert_with_key(|(_, alternatives)| account.quiet(alternatives));
                        answered &= answer.is_some();
                        check.slots.extend(answer);
                    }
                }
                if !answered {
                    // The emitter wrote a slot nobody can place. It may be
                    // the answer, so the check says nothing.
                    if written.iter().any(|write| !write.placed) {
                        continue;
                    }
                    check.verdict = Verdict::LogWithoutWrite;
                }
            }
            check.slots.sort_unstable();
            check.slots.dedup();
            checks.push(check);
        }
    }

    // A slot a standard owns changed and its event is missing. One check
    // per event lists every such slot the account wrote.
    for ((idx, account), written) in &writes {
        for event in OWNED {
            let mut slots = owned(event, written);
            if slots.is_empty() || announced.contains(&(*idx, *account, event_tag(event))) {
                continue;
            }
            slots.sort_unstable();
            checks.push(CrossCheck {
                idx: *idx,
                account: *account,
                event,
                log: None,
                verdict: Verdict::WriteWithoutLog,
                slots,
            });
        }
    }
    checks.sort_by_key(check_order);
    checks
}
