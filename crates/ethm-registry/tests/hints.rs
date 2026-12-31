//! Key Hints from running transactions again, with a node that is honest, one
//! that lies and one that will not.

mod common;

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    thread,
};

use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use common::{Scratch, fixtures, wrote};
use ethm_core::{BlockInput, HintSet, KeyOrigin, LayoutSet, Prestate, prepare};
use ethm_eip8317::{HashOrder, SlotPath};
use ethm_registry::{
    LocalTree, RecordedTraces, RegistryError, TraceNode, TraceSource, collect_hints, score_alone,
    seal,
};
use ethm_state::{BackendError, RecordedBlock};
use serde_json::json;

const HOLDER: Address = Address::repeat_byte(0x11);
const RUN: B256 = B256::repeat_byte(0x22);

/// A node that says a run hashed these.
struct Says(Vec<Vec<u8>>);

impl TraceSource for Says {
    fn name(&self) -> String {
        "a test".into()
    }

    fn hash_inputs(&self, transaction: B256) -> Result<Vec<Bytes>, BackendError> {
        assert_eq!(transaction, RUN);
        Ok(self.0.iter().cloned().map(Bytes::from).collect())
    }
}

/// Block 26,743,249 of mainnet and the hashes of its transactions.
fn mainnet() -> (BlockInput, Vec<B256>) {
    let file = fs::read(fixtures().join("blocks/mainnet-26743249-reth.json")).unwrap();
    let (input, transactions) = RecordedBlock::read(&file).unwrap().check().unwrap();
    let hashes = transactions.txs().iter().map(|tx| tx.hash).collect();
    (input, hashes)
}

/// Three writes of the block have keys that are in no log and no calldata.
/// The trace a node gave has them, and each write is then placed and marked
/// as supplied.
#[test]
fn a_run_gives_the_keys_no_transaction_shows() {
    let (input, transactions) = mainnet();
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    seal(&tree).unwrap();
    let pinned = scratch.read().unwrap();
    let source = RecordedTraces::new(fixtures());
    let collect = || collect_hints(&tree, Some(&*pinned), &source, &input, &transactions).unwrap();
    let done = collect();
    assert_eq!((done.open, done.runs, done.found), (3, 1, 3));
    assert!(done.missing.is_empty());

    // The snapshot before does not have them, and the next one does.
    let tiers = || {
        let row = score_alone(&input, None, Some(&scratch.read().unwrap())).unwrap();
        let placed = [Some(row.generic), row.recipes, row.hints];
        (row.writes, placed.map(|tier| tier.unwrap().placed()))
    };
    assert_eq!(tiers(), (217, [211, 214, 214]));
    let with = seal(&tree).unwrap();
    assert!(with.tree("hints").unwrap().files >= 2);
    assert_eq!(tiers(), (217, [211, 214, 217]));

    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let bare = prepare(&input, &layouts, &none);
    let slots = bare.unplaced().slots().to_vec();
    let supplied = scratch.read().unwrap().supplied(&bare.unplaced()).unwrap();
    let stream = bare.hinted(supplied).decode(&Prestate::empty());
    let supplied = stream.facts.iter().filter(|fact| {
        let storage = fact.storage();
        storage.is_some_and(|storage| {
            storage.key_origin == KeyOrigin::Supplied
                && slots.contains(&(fact.account, storage.slot))
        })
    });
    assert_eq!(supplied.count(), 6);

    // The same work again changes nothing.
    assert_eq!(collect(), done);
    assert_eq!(seal(&tree).unwrap(), with);
}

/// Each way a run can come to a slot.
#[test]
fn a_path_is_put_together_from_the_hashes_of_a_run() {
    let word = |n: U256| n.to_be_bytes::<32>();
    let secret = U256::from_be_bytes(keccak256("a key nobody shows").0);
    let account = secret >> 96;
    // What a namespace starts from is a constant, and no run hashes it.
    let space = U256::from_be_bytes(keccak256("a namespace").0);
    let four = U256::from(4);
    let paths = [
        SlotPath::slot(four).word_key(secret, HashOrder::KeySlot),
        SlotPath::slot(four)
            .word_key(account, HashOrder::KeySlot)
            .plus(U256::from(2))
            .word_key(secret, HashOrder::KeySlot)
            .plus(U256::from(1)),
        SlotPath::slot(four).word_key(account, HashOrder::SlotKey),
        SlotPath::slot(space).word_key(four, HashOrder::KeySlot),
        SlotPath::slot(four)
            .word_key(secret, HashOrder::KeySlot)
            .deref()
            .plus(U256::from((1_u64 << 24) - 1)),
        SlotPath::slot(four).bytes_key(
            b"a name",
            ethm_eip8317::BytesKeyEnc::Raw,
            HashOrder::KeySlot,
        ),
    ];
    // The hash inputs a machine would show, level by level.
    let first = SlotPath::slot(four)
        .word_key(secret, HashOrder::KeySlot)
        .eval();
    let outer = SlotPath::slot(four)
        .word_key(account, HashOrder::KeySlot)
        .eval();
    let says = Says(vec![
        [word(secret), word(four)].concat(),
        [word(account), word(four)].concat(),
        [word(secret), word(outer + U256::from(2))].concat(),
        [word(four), word(account)].concat(),
        [word(four), word(space)].concat(),
        word(first).to_vec(),
        [b"a name".as_slice(), &word(four)].concat(),
        // Too short and too long to be a key with its slot.
        vec![1; 31],
        vec![1; 2000],
    ]);
    let slots: Vec<U256> = paths.iter().map(SlotPath::eval).collect();
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let input = wrote(HOLDER, &slots);
    let done = collect_hints(&tree, None, &says, &input, &[RUN]).unwrap();
    assert_eq!((done.open, done.found), (slots.len(), slots.len()));

    seal(&tree).unwrap();
    let pinned = scratch.read().unwrap();
    let (layouts, none) = (LayoutSet::empty(), HintSet::default());
    let kept = pinned
        .supplied(&prepare(&input, &layouts, &none).unplaced())
        .unwrap();
    for (slot, path) in slots.iter().zip(&paths) {
        assert_eq!(kept.path(*slot), Some(path));
    }
    // Any later block that writes the slot has the hint too.
    let later = wrote(Address::repeat_byte(0x33), &slots[..1]);
    let kept = pinned
        .supplied(&prepare(&later, &layouts, &none).unplaced())
        .unwrap();
    assert_eq!(kept.path(slots[0]), Some(&paths[0]));
}

/// What a node says is hashed here. One that says anything else than what was
/// hashed gives no hint, and nothing is written.
#[test]
fn a_node_that_lies_gives_nothing() {
    let secret = U256::from_be_bytes(keccak256("a key nobody shows").0);
    let slot = SlotPath::slot(U256::from(4))
        .word_key(secret, HashOrder::KeySlot)
        .eval();
    let input = wrote(HOLDER, &[slot]);
    let mut preimage = [secret.to_be_bytes::<32>(), U256::from(4).to_be_bytes()].concat();
    preimage[7] ^= 1;
    let says = Says(vec![preimage, slot.to_be_bytes::<32>().to_vec()]);
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let done = collect_hints(&tree, None, &says, &input, &[RUN]).unwrap();
    assert_eq!((done.open, done.runs, done.found), (1, 1, 0));
    assert!(scratch.files().is_empty());
}

/// A file with a key changed after it was collected is never published.
#[test]
fn a_forged_file_stops_the_snapshot() {
    let (input, transactions) = mainnet();
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let source = RecordedTraces::new(fixtures());
    let done = collect_hints(&tree, None, &source, &input, &transactions).unwrap();
    // Without recipes there is more to look for than the recording has.
    assert!(done.found >= 3 && !done.missing.is_empty(), "{done:?}");
    let file = format!("hints/traced/1/{}.rlp", input.hash());
    let file = scratch.0.join(file);
    let mut bytes = fs::read(&file).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&file, bytes).unwrap();
    let error = seal(&tree).unwrap_err();
    assert!(matches!(&error, RegistryError::Invalid { path, .. } if path.contains("traced")));
}

/// A node on this machine that gives each request the same answer.
fn node(answer: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (mut request, mut some) = (Vec::new(), [0; 4096]);
            // The request ends with the last brace of its body.
            while !request.ends_with(b"}") {
                match stream.read(&mut some).unwrap() {
                    0 => break,
                    count => request.extend_from_slice(&some[..count]),
                }
            }
            assert!(request.windows(22).any(|w| w == b"debug_traceTransaction"));
            let length = answer.len();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{answer}"
            )
            .unwrap();
        }
    });
    url
}

#[test]
fn a_node_that_runs_nothing_says_so() {
    let ask = |answer| TraceNode::new(&node(answer)).hash_inputs(RUN);
    let good = ask(r#"{"jsonrpc":"2.0","id":1,"result":["0x0102"]}"#);
    assert_eq!(good, Ok(vec![Bytes::from(vec![1, 2])]));
    // It need not have run the tracer it was given, with its limit.
    let sized = |bytes: usize| format!("0x{}", "00".repeat(bytes));
    let long = json!({"jsonrpc": "2.0", "id": 1, "result": [sized(1025), sized(1024)]});
    let long = ask(Box::leak(long.to_string().into_boxed_str())).unwrap();
    assert_eq!(long, [Bytes::from(vec![0; 1024])]);
    for (answer, says) in [
        (
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"the method debug_traceTransaction does not exist"}}"#,
            "refused debug_traceTransaction",
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":null}"#,
            "does not have a trace of transaction",
        ),
        // A client that knows no JavaScript gives its own form of a trace.
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"gas":21000,"structLogs":[]}}"#,
            "runs no tracer",
        ),
    ] {
        let error = ask(answer).unwrap_err();
        assert!(matches!(error, BackendError::NotFound(_)), "{error}");
        assert!(error.to_string().contains(says), "{error}");
    }
}
