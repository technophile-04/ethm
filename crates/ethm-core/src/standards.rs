//! The standards table: a few events whose meaning a standard fixes, held
//! against the writes of the transaction that emitted them.
//!
//! This is a table of standards and never a handler for one contract. It
//! knows which places an event names, and it checks that the emitter wrote
//! them. It knows nothing about amounts.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::String,
    vec::Vec,
};

use alloy_primitives::{Address, B256, U256, keccak256};
use ethm_eip8317::{Erc1967Role, HashOrder, KeyEnc, Root, SlotPath, Step};

use crate::{
    canon::check_order,
    fact::{CrossCheck, Event, Fact, Subject, Verdict},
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

/// Which table event a log is, by its signature hash and its shape.
fn event_of(log: &Log, signatures: &[(B256, Event, usize, Option<usize>)]) -> Option<Event> {
    let first = log.topics.first()?;
    signatures
        .iter()
        .find(|(signature, _, topics, data)| {
            signature == first
                && log.topics.len() == *topics
                && data.is_none_or(|length| log.data.len() == length)
        })
        .map(|(_, event, _, _)| *event)
}

/// The word keys of a path's mapping levels, outermost first. `None` when a
/// level is keyed by a byte string.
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

/// How many low slots are tried as the base of a mapping that an event names
/// and no write of the transaction shows.
const QUIET_BASES: u64 = 64;

/// The same path with other word keys at its mapping levels. `None` when the
/// path has a different number of levels, or a level keyed by a byte string.
fn rekey(path: &SlotPath, keys: &[U256]) -> Option<SlotPath> {
    let mut next = keys.iter();
    let mut steps = Vec::with_capacity(path.steps().len());
    for step in path.steps() {
        steps.push(match step {
            Step::Key {
                enc: KeyEnc::Word,
                order,
                ..
            } => Step::Key {
                key: next.next()?.to_be_bytes_vec().into(),
                enc: KeyEnc::Word,
                order: *order,
            },
            Step::Key { .. } | Step::Deref => return None,
            Step::Add(n) => Step::Add(*n),
        });
    }
    next.next()
        .is_none()
        .then(|| SlotPath::new(path.root().clone(), steps).ok())
        .flatten()
}

/// The slots an account touched in the block without the write showing in
/// this transaction: a slot written back to the value it had comes out of
/// EIP-7928 as a read, and a slot another transaction changed is listed under
/// that one. A balance that goes up and down by the same amount inside one
/// transaction is the common case.
///
/// The answer is still checked by hash: a slot counts only when it is the
/// event's keys hashed over a mapping base, and the Change List lists it.
fn quiet(
    touched: &BTreeSet<U256>,
    shapes: &[&SlotPath],
    alternatives: &[Vec<U256>],
) -> Option<U256> {
    for keys in alternatives {
        for shape in shapes {
            if let Some(slot) = rekey(shape, keys).map(|path| path.eval())
                && touched.contains(&slot)
            {
                return Some(slot);
            }
        }
        for base in 0..QUIET_BASES {
            for order in [HashOrder::KeySlot, HashOrder::SlotKey] {
                let path = keys
                    .iter()
                    .fold(SlotPath::slot(U256::from(base)), |path, key| {
                        path.word_key(*key, order)
                    });
                let slot = path.eval();
                if touched.contains(&slot) {
                    return Some(slot);
                }
            }
        }
    }
    None
}

/// Holds every table event of the block against the storage Facts of its
/// transaction, and every write to a slot a standard owns against the logs.
pub(crate) fn cross_check(input: &BlockInput, facts: &[Fact]) -> Vec<CrossCheck> {
    let signature = |text: &str| keccak256(text.as_bytes());
    let transfer = signature("Transfer(address,address,uint256)");
    let approval = signature("Approval(address,address,uint256)");
    // (signature, event, topic count, data length).
    let signatures = [
        (transfer, Event::Erc20Transfer, 3, Some(32)),
        (transfer, Event::Erc721Transfer, 4, None),
        (approval, Event::Erc20Approval, 3, Some(32)),
        (approval, Event::Erc721Approval, 4, None),
        (signature("Upgraded(address)"), Event::Upgraded, 2, None),
        (
            signature("AdminChanged(address,address)"),
            Event::AdminChanged,
            1,
            Some(64),
        ),
        (
            signature("BeaconUpgraded(address)"),
            Event::BeaconUpgraded,
            2,
            None,
        ),
    ];

    let mut writes: BTreeMap<(u32, Address), Vec<&Fact>> = BTreeMap::new();
    for fact in facts {
        if matches!(fact.subject, Subject::Storage(_)) {
            writes
                .entry((fact.at.idx, fact.account))
                .or_default()
                .push(fact);
        }
    }
    let slot = |fact: &Fact| match fact.subject {
        Subject::Storage(slot) => slot,
        _ => U256::ZERO,
    };
    let owned_slots = owned_slots();
    let owned = |event: Event| -> Vec<U256> {
        owned_slots
            .iter()
            .filter(|(_, announces)| *announces == event)
            .map(|(slot, _)| *slot)
            .collect()
    };

    // Every slot an account read or wrote anywhere in the block, and every
    // placed path of its writes, for events whose write nets out.
    let mut touched: BTreeMap<Address, BTreeSet<U256>> = BTreeMap::new();
    for account in input.change_list().accounts() {
        let slots = touched.entry(account.address).or_default();
        slots.extend(account.storage_reads.iter().copied());
        slots.extend(account.storage_changes.iter().map(|changes| changes.slot));
    }
    let mut shapes: BTreeMap<Address, Vec<&SlotPath>> = BTreeMap::new();
    for fact in facts {
        if let (Subject::Storage(_), Some(path)) = (&fact.subject, &fact.path) {
            shapes.entry(fact.account).or_default().push(path);
        }
    }

    // Who the Change List lists at all, and whose balance changed where. An
    // ETH transfer has no slot: its place is the balance of both parties.
    let mut balances: BTreeSet<(u32, Address)> = BTreeSet::new();
    for account in input.change_list().accounts() {
        for change in &account.balance_changes {
            balances.insert((change.block_access_index.0 as u32, account.address));
        }
    }

    let mut checks = Vec::new();
    // (idx, account, event) of every table event seen, for the write side.
    let mut announced: Vec<(u32, Address, Event)> = Vec::new();
    for (position, tx) in input.txs().iter().enumerate() {
        let idx = position as u32 + 1;
        for (log_index, log) in tx.logs.iter().enumerate() {
            let Some(event) = event_of(log, &signatures) else {
                continue;
            };
            if log.address == SYSTEM {
                if event != Event::Erc20Transfer {
                    continue;
                }
                // A party whose balance comes back to where it started has
                // no balance change, and the Change List still lists it.
                let answered = [1, 2].into_iter().all(|n| {
                    let party = Address::from_word(log.topics[n]);
                    balances.contains(&(idx, party)) || touched.contains_key(&party)
                });
                checks.push(CrossCheck {
                    idx,
                    account: log.address,
                    event: Event::EthTransfer,
                    log: Some(log_index as u32),
                    verdict: if answered {
                        Verdict::Matched
                    } else {
                        Verdict::LogWithoutWrite
                    },
                    slots: Vec::new(),
                });
                continue;
            }
            announced.push((idx, log.address, event));
            let none = Vec::new();
            let written = writes.get(&(idx, log.address)).unwrap_or(&none);
            let topic = |n: usize| U256::from_be_bytes(log.topics[n].0);
            // The key lists a write must have to answer the event. An empty
            // list means the event names no place that has to change.
            let wanted: Vec<Vec<Vec<U256>>> = match event {
                // A transfer names the balance of both holders whatever the
                // amount. A token that moves nothing still stores each
                // balance back, and the Change List lists that slot as
                // touched, so a real transfer of zero is answered. A log
                // from code that never goes near a balance is not: that is
                // how a transfer is forged to put an address in a history.
                Event::Erc20Transfer => [topic(1), topic(2)]
                    .into_iter()
                    .filter(|holder| !holder.is_zero())
                    .map(|holder| alloc::vec![alloc::vec![holder]])
                    .collect(),
                Event::Erc721Transfer => alloc::vec![alloc::vec![alloc::vec![topic(3)]]],
                Event::Erc20Approval => {
                    let (owner, spender) = (topic(1), topic(2));
                    alloc::vec![alloc::vec![
                        alloc::vec![owner, spender],
                        alloc::vec![spender, owner]
                    ]]
                }
                // Clearing an approval that was never set writes nothing.
                Event::Erc721Approval if topic(2).is_zero() => Vec::new(),
                Event::Erc721Approval => alloc::vec![alloc::vec![alloc::vec![topic(3)]]],
                Event::Upgraded
                | Event::AdminChanged
                | Event::BeaconUpgraded
                | Event::EthTransfer => Vec::new(),
            };
            let mut slots: Vec<U256> = Vec::new();
            let verdict = if matches!(
                event,
                Event::Upgraded | Event::AdminChanged | Event::BeaconUpgraded
            ) {
                let slots_owned = owned(event);
                slots.extend(
                    written
                        .iter()
                        .map(|fact| slot(fact))
                        .filter(|slot| slots_owned.contains(slot)),
                );
                if slots.is_empty() {
                    Verdict::LogWithoutWrite
                } else {
                    Verdict::Matched
                }
            } else {
                let mut answered = true;
                for alternatives in &wanted {
                    let answers: Vec<U256> = written
                        .iter()
                        .filter(|fact| {
                            fact.path
                                .as_ref()
                                .and_then(word_keys)
                                .is_some_and(|keys| alternatives.contains(&keys))
                        })
                        .map(|fact| slot(fact))
                        .collect();
                    if answers.is_empty() {
                        let quiet = touched.get(&log.address).and_then(|touched| {
                            let shapes = shapes.get(&log.address).map_or(&[][..], Vec::as_slice);
                            quiet(touched, shapes, alternatives)
                        });
                        answered &= quiet.is_some();
                        slots.extend(quiet);
                    } else {
                        slots.extend(answers);
                    }
                }
                // A transfer from nobody to nobody names no balance, so
                // nothing can answer it.
                let placeless = event == Event::Erc20Transfer && wanted.is_empty();
                if answered && !placeless {
                    Verdict::Matched
                } else if written.iter().any(|fact| fact.path.is_none()) {
                    // The emitter wrote a slot nobody can place. It may be the
                    // answer, so the check says nothing.
                    continue;
                } else {
                    Verdict::LogWithoutWrite
                }
            };
            slots.sort();
            slots.dedup();
            checks.push(CrossCheck {
                idx,
                account: log.address,
                event,
                log: Some(log_index as u32),
                verdict,
                slots,
            });
        }
    }

    // A slot a standard owns changed and its event is missing. One check
    // per event lists every such slot the account wrote.
    for ((idx, account), written) in &writes {
        for event in [Event::Upgraded, Event::AdminChanged, Event::BeaconUpgraded] {
            if announced.contains(&(*idx, *account, event)) {
                continue;
            }
            let mut slots: Vec<U256> = owned(event)
                .into_iter()
                .filter(|owned| written.iter().any(|fact| slot(fact) == *owned))
                .collect();
            if slots.is_empty() {
                continue;
            }
            slots.sort();
            slots.dedup();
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
