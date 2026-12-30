//! A block made by hand so that every stage and every key class of the
//! profile has a write that nothing else would place. A recorded block shows
//! what is common, and a rule only a rare write needs could change there
//! with nobody the wiser.

use std::collections::BTreeMap;

use alloy_eip7928::{AccountChanges, BlockAccessIndex, SlotChanges, StorageChange};
use alloy_primitives::{Address, B256, Bytes, U256, address, keccak256};
use ethm_core::{BlockInput, ChangeList, TxView, ValueGrade, verify::Log};
use ethm_eip8317::{BytesKeyEnc, Erc1967Role, HashOrder, Root, SlotPath};

use HashOrder::{KeySlot, SlotKey};

/// One transaction to one contract of its own.
struct Case {
    tx: TxView,
    /// The slots it writes: the path of each, the value, and whether the
    /// search should find that path.
    writes: Vec<(SlotPath, U256, bool)>,
    /// The same for [`second_contract`].
    others: Vec<(SlotPath, U256, bool)>,
    reads: Vec<SlotPath>,
    /// The code of the first contract.
    code: Bytes,
}

pub(crate) struct Crafted {
    pub(crate) input: BlockInput,
    /// Every written slot and the place it should get, `None` for a write
    /// that has to stay dark.
    /// The search gets [`codes`](Self::codes) for it.
    pub(crate) places: Vec<(Address, SlotPath, bool)>,
    /// The code of the contracts that have one.
    pub(crate) codes: BTreeMap<Address, Bytes>,
}

/// An account that is read, and emits no log.
const SILENT: Address = address!("00000000000000000000000000000000000000dd");

/// The contract of the case at `position`.
fn contract(position: usize) -> Address {
    let mut bytes = [0xc0; 20];
    bytes[18..].copy_from_slice(&(position as u16).to_be_bytes());
    Address::from(bytes)
}

/// Another contract that belongs to the same case.
fn second_contract(by: Address) -> Address {
    let mut bytes = by.into_array();
    bytes[17] = 1;
    Address::from(bytes)
}

/// A word no other part of the block shows. It is no address and it fits in
/// no smaller integer.
fn word(seed: u64) -> U256 {
    U256::from_be_bytes(keccak256(seed.to_be_bytes()).0)
}

/// The same for an address.
fn person(seed: u64) -> U256 {
    word(seed) >> 96
}

fn at(slot: u64) -> SlotPath {
    SlotPath::slot(U256::from(slot))
}

fn n(value: u64) -> U256 {
    U256::from(value)
}

fn negative(value: u64) -> U256 {
    n(value).wrapping_neg()
}

fn data(words: &[U256]) -> Bytes {
    words
        .iter()
        .flat_map(|word| word.to_be_bytes::<32>())
        .collect()
}

fn log(address: Address, topics: &[U256], words: &[U256]) -> Log {
    let first = keccak256("Crafted()");
    Log {
        address,
        topics: [first]
            .into_iter()
            .chain(
                topics
                    .iter()
                    .map(|topic| B256::from(topic.to_be_bytes::<32>())),
            )
            .collect(),
        data: data(words),
    }
}

fn event(address: Address, signature: &str, topics: &[U256], words: &[U256]) -> Log {
    let mut log = log(address, topics, words);
    log.topics[0] = keccak256(signature);
    log
}

/// Calldata with a selector and these words.
fn call(words: &[U256]) -> Bytes {
    [&[0xde, 0xad, 0xbe, 0xef][..], &data(words)]
        .concat()
        .into()
}

/// Code that pushes these words. It starts with a `PUSH3` whose operand ends
/// in the opcode of a `PUSH32`.
fn pushes(words: &[U256]) -> Bytes {
    let mut code = vec![0x62, 0, 0, 0x7f];
    for word in words {
        code.push(0x7f);
        code.extend_from_slice(&word.to_be_bytes::<32>());
    }
    code.into()
}

/// A transaction that places every one of `writes`.
fn case(input: Bytes, logs: Vec<Log>, writes: impl IntoIterator<Item = SlotPath>) -> Case {
    Case {
        tx: TxView {
            to: None,
            input,
            logs,
        },
        writes: writes.into_iter().map(|path| (path, n(1), true)).collect(),
        others: Vec::new(),
        reads: Vec::new(),
        code: Bytes::new(),
    }
}

/// One case per line of the profile, each given its own contract.
fn cases() -> Vec<Box<dyn Fn(Address) -> Case>> {
    let stranger = address!("00000000000000000000000000000000000000ee");
    let silent = U256::from_be_slice(SILENT.as_slice());
    let namespace = |id: &str| SlotPath::at(Root::Erc7201(id.into()));
    let erc20 = namespace("openzeppelin.storage.ERC20");
    let access = namespace("openzeppelin.storage.AccessControl");
    let text = b"a text that is longer than one storage word";
    // The ABI's bytes: a length and then the content.
    let spelled = |text: &[u8]| -> Bytes {
        let mut padded = text.to_vec();
        padded.resize(text.len().next_multiple_of(32), 0);
        [&data(&[n(0x20), U256::from(text.len())]), &padded[..]]
            .concat()
            .into()
    };
    let spelled_call: Bytes = [&[0xde, 0xad, 0xbe, 0xef][..], &spelled(text)]
        .concat()
        .into();

    let mut cases: Vec<Box<dyn Fn(Address) -> Case>> = Vec::new();
    let mut add = |case: Box<dyn Fn(Address) -> Case>| cases.push(case);

    // Roots, Itself, and an array and a mapping right after one.
    let root = access.clone();
    add(Box::new(move |_| {
        case(
            Bytes::new(),
            vec![],
            [
                SlotPath::at(Root::Erc1967(Erc1967Role::Beacon)),
                SlotPath::at(Root::Keccak("diamond.standard.diamond.storage".into())).plus(n(3)),
                root.clone().plus(n(9)),
            ],
        )
    }));
    // Low, Array.
    add(Box::new(|_| {
        case(Bytes::new(), vec![], [at(63).deref().plus(n(70_000))])
    }));
    // Named and Small, at a low slot and in a namespace.
    let balances = erc20.clone();
    add(Box::new(move |by| {
        case(
            Bytes::new(),
            vec![log(stranger, &[person(1)], &[]), log(by, &[], &[])],
            [
                at(15).word_key(person(1), KeySlot).plus(n(2)),
                at(15).word_key(n(255), KeySlot),
                balances.clone().word_key(person(1), KeySlot),
            ],
        )
    }));
    // The slots of an upgradeable contract, past the first sixteen.
    add(Box::new(move |_| {
        case(
            Bytes::new(),
            vec![log(stranger, &[person(2)], &[])],
            [
                at(319).word_key(person(2), KeySlot),
                at(200).word_key(n(15), KeySlot),
            ],
        )
    }));
    // Every source of Shown: log data, calldata, an account packed in
    // calldata, an account that changed, a value written.
    add(Box::new(move |by| {
        let mut words = [n(0); 16];
        words[15] = word(3);
        let mut input = call(&[word(4)]).to_vec();
        input.push(7);
        input.extend_from_slice(contract(0).as_slice());
        let mut case = case(
            input.into(),
            vec![log(stranger, &[], &words)],
            [
                at(31).word_key(word(3), KeySlot),
                at(30).word_key(word(4), KeySlot),
                at(29).word_key(U256::from_be_slice(contract(0).as_slice()), KeySlot),
                at(28).word_key(U256::from_be_slice(by.as_slice()), KeySlot),
                at(27).word_key(word(5), KeySlot),
                access.clone().word_key(word(4), KeySlot),
            ],
        );
        case.writes.push((at(1), word(5), true));
        case
    }));
    // Parts of a word and hashes of what is shown.
    add(Box::new(move |_| {
        let words = [word(6), word(7), word(8)];
        let low = |bits: usize| U256::MAX >> (256 - bits);
        let hashed = |words: &[U256]| U256::from_be_bytes(keccak256(data(words)).0);
        case(
            call(&words),
            vec![log(stranger, &[], &[word(9), word(10)])],
            [
                at(0).word_key(words[0] >> 96, KeySlot),
                at(1).word_key(words[0] & low(160), KeySlot),
                at(2).word_key(words[0] >> 128, KeySlot),
                at(3).word_key(words[0] & low(128), KeySlot),
                at(4).word_key(words[0] >> 8, KeySlot),
                at(5).word_key(words[0] >> 64, KeySlot),
                at(6).word_key(hashed(&words), KeySlot),
                at(7).word_key(hashed(&words[1..]), KeySlot),
                at(8).word_key(hashed(&[word(9), word(10)]), KeySlot),
            ],
        )
    }));
    // A text key, from a log and from calldata.
    let shown = spelled(b"another");
    add(Box::new(move |by| {
        let mut said = log(by, &[], &[]);
        said.data = shown.clone();
        case(
            spelled_call.clone(),
            vec![said],
            [
                at(63).bytes_key(text, BytesKeyEnc::Raw, KeySlot),
                at(9).bytes_key(b"another", BytesKeyEnc::Raw, KeySlot),
                at(8).word_key(U256::from_be_bytes(keccak256(text).0), KeySlot),
            ],
        )
    }));
    // Inside a struct in a mapping: an array, and a mapping keyed by what
    // the contract logged.
    add(Box::new(move |by| {
        let user = at(2).word_key(person(11), KeySlot);
        case(
            Bytes::new(),
            vec![log(stranger, &[person(11)], &[]), log(by, &[], &[word(12)])],
            [
                user.clone(),
                user.clone().plus(n(23)).deref().plus(n(5)),
                user.plus(n(7)).word_key(word(12), KeySlot),
            ],
        )
    }));
    // Two levels keyed by what the contract logged, in a namespace, and one
    // level deeper in the list of what it logged at a low slot.
    let allowances = erc20.plus(n(1));
    add(Box::new(move |by| {
        let words: Vec<U256> = (20..40).map(word).collect();
        case(
            Bytes::new(),
            vec![log(by, &[person(13), person(14)], &words[..16])],
            [
                allowances
                    .clone()
                    .word_key(person(13), KeySlot)
                    .word_key(person(14), KeySlot),
                at(15)
                    .word_key(words[14], KeySlot)
                    .word_key(words[15], KeySlot),
            ],
        )
    }));
    // The ticks near one the contract logged, at a low slot and inside the
    // pool that logged it.
    add(Box::new(move |by| {
        let pool = at(6).word_key(word(15), KeySlot);
        case(
            Bytes::new(),
            vec![log(by, &[word(15)], &[negative(3_000), n(8_000_000)])],
            [
                pool.clone(),
                pool.plus(n(5)).word_key(negative(3_128), KeySlot),
                at(15).word_key(negative(2_936), KeySlot),
                at(7).word_key(n(8_000_256), KeySlot),
            ],
        )
    }));
    // Three levels, and two levels keyed by what only a stranger logged.
    add(Box::new(move |_| {
        let named: Vec<U256> = (50..73).map(person).collect();
        case(
            Bytes::new(),
            vec![
                log(stranger, &named[..3], &[]),
                log(stranger, &named[3..], &[]),
            ],
            [
                at(3)
                    .word_key(named[0], KeySlot)
                    .word_key(named[1], KeySlot)
                    .word_key(named[2], KeySlot),
                at(11)
                    .word_key(named[20], KeySlot)
                    .word_key(named[21], KeySlot),
            ],
        )
    }));
    // A topic of the contract over a word a stranger logged, and over an
    // account that was only read.
    add(Box::new(move |by| {
        let part = word(17) >> 96;
        case(
            Bytes::new(),
            vec![log(by, &[person(16)], &[]), log(stranger, &[], &[word(17)])],
            [
                at(5)
                    .word_key(person(16), KeySlot)
                    .word_key(word(17), KeySlot),
                at(4).word_key(person(16), KeySlot).word_key(part, KeySlot),
                at(11)
                    .word_key(person(16), KeySlot)
                    .word_key(silent, KeySlot),
            ],
        )
    }));
    // The same for Vyper: a key from calldata, a text, inside and nested.
    let vyper_call = {
        let mut bytes = data(&[n(0x60), n(3), word(18)]).to_vec();
        bytes.extend_from_slice(&spelled(text)[32..]);
        Bytes::from([&[0xde, 0xad, 0xbe, 0xef][..], &bytes].concat())
    };
    add(Box::new(move |by| {
        let user = at(31).word_key(word(18), SlotKey);
        case(
            vyper_call.clone(),
            vec![log(by, &[person(19), person(20)], &[])],
            [
                user.clone().plus(n(1)),
                user.plus(n(4)).word_key(person(19), SlotKey),
                at(40).bytes_key(text, BytesKeyEnc::Hashed, SlotKey),
                at(30)
                    .word_key(person(20), SlotKey)
                    .word_key(person(19), SlotKey),
            ],
        )
    }));
    // A key is shown by one transaction and used by another. Both have a
    // write nothing places, so both run in every stage.
    add(Box::new(move |_| {
        let mut case = case(call(&[word(21)]), vec![], []);
        case.writes
            .push((at(1).word_key(word(90), KeySlot), n(1), false));
        case
    }));
    add(Box::new(move |_| {
        let mut case = case(Bytes::new(), vec![], []);
        case.writes
            .push((at(20).word_key(word(21), KeySlot), n(1), false));
        case
    }));

    // Inside a place, a key places only writes of accounts that touched the
    // place: the second contract wrote the slot, and not the struct it would
    // be in.
    add(Box::new(move |by| {
        let user = at(2).word_key(person(22), KeySlot);
        let mut case = case(
            Bytes::new(),
            vec![log(stranger, &[person(22)], &[]), log(by, &[], &[word(23)])],
            [user.clone()],
        );
        let inside = user.plus(n(7)).word_key(word(23), KeySlot);
        case.others.push((inside, n(1), false));
        // Something of its own that nothing places keeps the case open.
        let dark = at(1).word_key(word(92), KeySlot);
        case.writes.push((dark, n(1), false));
        case
    }));
    // One contract has one compiler, so a place found in Solidity's order has
    // nothing in Vyper's inside it.
    add(Box::new(move |by| {
        let user = at(2).word_key(person(27), KeySlot);
        let mut case = case(
            Bytes::new(),
            vec![log(by, &[person(27)], &[word(28)])],
            [user.clone()],
        );
        let mixed = user.plus(n(4)).word_key(word(28), SlotKey);
        case.writes.push((mixed, n(1), false));
        case
    }));
    // A tick inside a pool is looked for only when the pool logged one.
    add(Box::new(move |by| {
        let pool = at(6).word_key(word(24), KeySlot);
        let mut case = case(
            Bytes::new(),
            vec![
                log(by, &[word(24)], &[]),
                log(second_contract(by), &[], &[n(5_000)]),
            ],
            [pool.clone()],
        );
        let tick = pool.plus(n(5)).word_key(n(5_100), KeySlot);
        case.writes.push((tick, n(1), false));
        case.others.push((at(9).deref(), n(1), true));
        case
    }));
    // The contract itself as the outer key, and the position of the
    // transaction, which is past the small integers here.
    add(Box::new(move |by| {
        let itself = U256::from_be_slice(by.as_slice());
        let position = U256::from_be_slice(&by[18..]);
        assert!(position >= n(16));
        case(
            Bytes::new(),
            vec![
                log(stranger, &[person(25)], &[]),
                log(by, &[person(26)], &[]),
            ],
            [
                at(14)
                    .word_key(itself, KeySlot)
                    .word_key(person(26), KeySlot),
                at(26).word_key(position, KeySlot),
            ],
        )
    }));

    // Storage that starts at a constant in the contract's code: a mapping by
    // each source of its keys, two levels, an array, and an array and a
    // mapping inside a struct found that way.
    add(Box::new(move |by| {
        let base = SlotPath::slot(word(60));
        let user = base.clone().word_key(person(61), KeySlot);
        let mut case = case(
            call(&[word(62)]),
            vec![log(by, &[person(61), person(63)], &[word(64)])],
            [
                user.clone().plus(n(1)),
                base.clone().plus(n(3)).word_key(word(62), KeySlot),
                base.clone().plus(n(3)).word_key(n(15), KeySlot),
                base.clone()
                    .plus(n(3))
                    .word_key(word(64), KeySlot)
                    .word_key(person(63), KeySlot),
                base.clone()
                    .word_key(word(64), KeySlot)
                    .word_key(n(0), KeySlot),
                base.plus(n(2)).deref().plus(n(5)),
                user.clone().plus(n(23)).deref().plus(n(5)),
                user.plus(n(7)).word_key(word(64), KeySlot),
            ],
        );
        case.code = pushes(&[word(60)]);
        case
    }));
    // Which constants count: the first sixteen that are neither a small
    // number nor a mask. They are only for the contract that has them.
    add(Box::new(move |_| {
        let small = U256::MAX >> 128;
        let mask = U256::MAX << 64;
        let mut words = vec![small, mask];
        words.extend((100..117).map(word));
        let array = |base: U256| SlotPath::slot(base).deref();
        let mut case = case(Bytes::new(), vec![], [array(word(100)), array(word(115))]);
        case.code = pushes(&words);
        for dark in [small, mask, word(116)] {
            case.writes.push((array(dark), n(1), false));
        }
        case.others.push((array(word(101)), n(1), false));
        case
    }));

    // The log cross-check.
    const TRANSFER: &str = "Transfer(address,address,uint256)";
    const APPROVAL: &str = "Approval(address,address,uint256)";
    // Both holders written. An allowance keyed by the spender first.
    add(Box::new(move |by| {
        let (from, to) = (person(31), person(32));
        case(
            Bytes::new(),
            vec![
                event(by, TRANSFER, &[from, to], &[n(5)]),
                event(by, APPROVAL, &[from, to], &[n(5)]),
            ],
            [
                at(0).word_key(from, KeySlot),
                at(0).word_key(to, KeySlot),
                at(1).word_key(to, KeySlot).word_key(from, KeySlot),
            ],
        )
    }));
    // A balance that came back to where it was is a read, and one is at a
    // struct member no write of this contract shows but its own.
    add(Box::new(move |by| {
        let (from, to) = (person(33), person(34));
        let mut case = case(
            Bytes::new(),
            vec![event(by, TRANSFER, &[from, to], &[n(5)])],
            [at(70).word_key(from, KeySlot).plus(n(2))],
        );
        case.reads = vec![at(70).word_key(to, KeySlot).plus(n(2))];
        case
    }));
    // Forged: no balance was touched, and every write is placed.
    add(Box::new(move |by| {
        let (from, to) = (person(35), person(36));
        case(
            Bytes::new(),
            vec![
                event(by, TRANSFER, &[from, to], &[n(5)]),
                event(by, TRANSFER, &[n(0), n(0)], &[n(5)]),
                event(by, TRANSFER, &[from, to, n(7)], &[]),
                event(by, APPROVAL, &[from, n(0), n(7)], &[]),
            ],
            [at(9).deref()],
        )
    }));
    // The same with a dark write, which may be the answer: no check.
    add(Box::new(move |by| {
        let mut case = case(
            Bytes::new(),
            vec![event(by, TRANSFER, &[person(37), person(38)], &[n(5)])],
            [],
        );
        case.writes
            .push((at(1).word_key(word(91), KeySlot), n(1), false));
        case
    }));
    // An upgrade with its event, one without, and an event with no write.
    let implementation = SlotPath::at(Root::Erc1967(Erc1967Role::Implementation));
    let admin = SlotPath::at(Root::Keccak("org.zeppelinos.proxy.admin".into()));
    add(Box::new(move |by| {
        case(
            Bytes::new(),
            vec![
                event(by, "Upgraded(address)", &[person(39)], &[]),
                event(by, "BeaconUpgraded(address)", &[person(39)], &[]),
            ],
            [implementation.clone(), admin.clone()],
        )
    }));
    // The protocol's own transfers: to an account of the list, and to one
    // that is not in it.
    add(Box::new(move |by| {
        let system = address!("fffffffffffffffffffffffffffffffffffffffe");
        let listed = U256::from_be_slice(stranger.as_slice());
        let by = U256::from_be_slice(by.as_slice());
        case(
            Bytes::new(),
            vec![
                event(system, TRANSFER, &[by, listed], &[n(5)]),
                event(system, TRANSFER, &[by, person(40)], &[n(5)]),
            ],
            [at(9).deref()],
        )
    }));
    cases
}

/// The block of every case, one transaction each.
pub(crate) fn block() -> Crafted {
    let mut places = Vec::new();
    let mut txs = Vec::new();
    // The account that only emits logs and is read.
    let mut accounts = vec![
        AccountChanges::new(address!("00000000000000000000000000000000000000ee")),
        AccountChanges::new(SILENT),
    ];
    let mut codes = BTreeMap::new();
    for (position, make) in cases().iter().enumerate() {
        let account = contract(position);
        let case = make(account);
        let index = BlockAccessIndex(position as u64 + 1);
        for (account, writes, reads) in [
            (account, &case.writes, &case.reads[..]),
            (second_contract(account), &case.others, &[]),
        ] {
            let mut changes = AccountChanges::new(account);
            for (path, value, placed) in writes {
                let slot = path.eval();
                let change = StorageChange::new(index, *value);
                changes
                    .storage_changes
                    .push(SlotChanges::new(slot, vec![change]));
                places.push((account, path.clone(), *placed && slot >= n(1 << 32)));
            }
            changes.storage_reads = reads.iter().map(SlotPath::eval).collect();
            changes.storage_changes.sort_by_key(|change| change.slot);
            if !(writes.is_empty() && reads.is_empty()) {
                accounts.push(changes);
            }
        }
        if !case.code.is_empty() {
            codes.insert(account, case.code);
        }
        txs.push(case.tx);
    }
    accounts.sort_by_key(|account| account.address);
    let list = ChangeList::unverified(&alloy_rlp::encode(&accounts)).unwrap();
    assert_eq!(list.grade(), ValueGrade::Unverified);
    Crafted {
        input: BlockInput::simulated(1, list, txs),
        places,
        codes,
    }
}
