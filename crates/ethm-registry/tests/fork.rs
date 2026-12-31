//! The day a chain forks: from the last block whose header commits to no
//! Change List to the first whose header does, with nothing deployed or
//! configured in between.

mod common;

use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use alloy_consensus::Header;
use alloy_primitives::{Address, B256, Bytes, U256, keccak256};
use alloy_rlp::Decodable;
use common::{FIRST_AFTER, Fork, LAST_BEFORE, NEXT, Partly, Scratch, fixtures};
use ethm_core::verify;
use ethm_registry::{
    ArchiveError, Archived, ChooseError, Gate, LocalTree, Pinned, Proposal, Row, compare,
    ingest_answers, score, seal, verify as whole,
};
use ethm_state::{
    BackendError, BlockId, Network, RecordedBlock, RecordedHead, ServedBlock, State, StateBackend,
    StateError, Store, Want,
};
use serde_json::{Value, json};

/// A registry made before the fork, with the layouts of what is written to
/// around it.
fn registry() -> (Scratch, LocalTree) {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    ingest_answers(&fixtures().join("chains/hoodi-fork/sources"), &tree).unwrap();
    seal(&tree).unwrap();
    (scratch, tree)
}

#[test]
fn the_label_changes_with_the_first_committed_block_and_nothing_else() {
    let fork = Fork::at(LAST_BEFORE);
    let (scratch, tree) = registry();
    // One process, started before the fork.
    let state = fork.state(fork.chain.clone());
    let archive = fork.archive(&tree, vec![fork.chain.clone()]);
    let pinned = scratch.read().unwrap();
    let row = || -> Row {
        let head = state.find(BlockId::Latest).unwrap();
        score(&state, Some(&pinned), &state.block(head.hash()).unwrap()).unwrap()
    };

    let round = archive.round(None, None).unwrap();
    assert_eq!(round.range, Some((4_219_716, 4_219_716)));
    assert!(!round.kept[0].committed && round.trusted);
    let before = row();
    assert_eq!(before.names, "named (unverified)");
    assert_eq!((before.writes, before.named.unwrap().build), (12, 4));
    assert_eq!(before.unread, 0);

    fork.moves_to(FIRST_AFTER);
    let round = archive.round(None, None).unwrap();
    assert_eq!(round.kept.len(), 1);
    assert!(round.kept[0].committed);
    assert_eq!(row().names, "named and checked");

    fork.moves_to(NEXT);
    assert_eq!(archive.round(None, None).unwrap().kept.len(), 1);
    let after = row();
    assert_eq!(after.names, "named and checked");
    assert_eq!((after.writes, after.named.unwrap().build), (5, 2));

    // The rows and the blocks are part of the next snapshot, and one is made
    // again from the archive to the same byte.
    after.keep(&tree).unwrap();
    seal(&tree).unwrap();
    whole(&tree, None).unwrap();
    let node = Archived::new(scratch.read().unwrap(), Network::Hoodi, fork.chain.clone());
    let again = fork.state(Arc::new(node));
    let block = again.block(NEXT).unwrap();
    assert_eq!(score(&again, Some(&pinned), &block).unwrap(), after);
}

/// A node that has left the blocks around the fork behind, and the state of
/// one of them that is too old for it.
fn left_behind(fork: &Fork, refuses: fn(&Want) -> bool) -> (Arc<Partly>, State) {
    let mut head = NEXT;
    for number in 0..8 {
        let tag = number.to_string();
        head = fork.chain.add_child(head, b"[]", &tag).unwrap();
    }
    fork.moves_to(head);
    let node = Arc::new(Partly {
        node: fork.chain.clone(),
        name: "node",
        serves: |_, block| Some(block),
        says: None,
        live: true,
        refuses,
        refused: AtomicUsize::new(0),
    });
    let state = fork.state(node.clone());
    state.find(BlockId::Latest).unwrap();
    (node, state)
}

/// A block of a busy network writes to hundreds of accounts. A node that
/// keeps no state from then refuses each of them, and a row that says so of
/// all of them counts nothing: it is an error, after the first refusals. It
/// is one too when only the code is gone.
#[test]
fn a_block_too_old_for_the_node_is_no_row() {
    let (scratch, _) = registry();
    let pinned = scratch.read().unwrap();
    let refusals: [fn(&Want) -> bool; 2] = [
        |want| matches!(want, Want::Proof { .. }),
        |want| matches!(want, Want::Code { .. }),
    ];
    for refuses in refusals {
        let fork = Fork::at(NEXT);
        let (node, state) = left_behind(&fork, refuses);
        let block = state.block(FIRST_AFTER).unwrap();
        let Err(ChooseError::State(error)) = score(&state, Some(&pinned), &block) else {
            panic!("it has a row");
        };
        assert!(error.is_too_old() && error.is_missing(), "{error}");
        // As many as are asked at one time.
        let refused = node.refused.load(Ordering::Relaxed);
        assert!((1..=6).contains(&refused), "{refused}");
    }
}

/// Without the values from before, a gate would count less evidence and say
/// that the layout needs more. It needs another node.
#[test]
fn a_gate_says_that_the_values_from_before_are_too_old() {
    let (scratch, _) = registry();
    let read = |file: &Path| -> Value { serde_json::from_slice(&fs::read(file).unwrap()).unwrap() };
    let mut proposals = Vec::new();
    for envelope in fs::read_dir(scratch.0.join("envelopes")).unwrap() {
        let envelope = envelope.unwrap().path();
        let code_hash = envelope.file_stem().unwrap().to_str().unwrap();
        let id = read(&envelope)[0]["layout"].as_str().unwrap().to_owned();
        let mut file = read(&scratch.0.join(format!("layouts/{id}.json")));
        file["context"] = json!({ "codeHashes": [code_hash] });
        proposals.push(Proposal::read(file.to_string().as_bytes(), None).unwrap());
    }
    let held = |refuses: fn(&Want) -> bool| {
        let fork = Fork::at(NEXT);
        let (node, state) = left_behind(&fork, refuses);
        let block = state.block(LAST_BEFORE).unwrap();
        let wrote = block.input.change_list().accounts().iter();
        let wrote = wrote.filter(|it| !it.storage_changes.is_empty());
        let wrote: Vec<Address> = wrote.map(|it| it.address).collect();
        let mut ran = 0;
        for proposal in &proposals {
            let mut gate = Gate::new(proposal, None);
            gate.block(&state, &block, &wrote)?;
            ran += gate.ran().count();
        }
        assert_eq!(node.refused.load(Ordering::Relaxed), 0);
        Ok(ran)
    };
    assert!(held(|_| false).unwrap() > 0);
    // Which code an account runs is known, and its first slots are not.
    let values = |want: &Want| match want {
        Want::Proof { slots, .. } => slots.iter().any(|slot| *slot < U256::from(1_000)),
        _ => false,
    };
    let Err(ChooseError::State(error)) = held(values) else {
        panic!("it counts what it could not read");
    };
    assert!(error.is_too_old(), "{error}");
}

/// In a batch, a node is asked for what the snapshot does not have and for
/// nothing else. Each answer is in the place of its question.
#[test]
fn a_batch_asks_the_node_only_for_what_the_snapshot_lacks() {
    let fork = Fork::at(FIRST_AFTER);
    let (scratch, tree) = registry();
    let archive = fork.archive(&tree, vec![fork.chain.clone()]);
    archive.round(None, None).unwrap();
    seal(&tree).unwrap();
    let node = Partly {
        node: fork.chain.clone(),
        name: "node",
        serves: |hash, block| {
            assert_ne!(hash, FIRST_AFTER, "the snapshot has this one");
            Some(block)
        },
        says: None,
        live: false,
        refuses: |_| false,
        refused: AtomicUsize::new(0),
    };
    let archived = Archived::new(scratch.read().unwrap(), Network::Hoodi, Arc::new(node));
    let list = |hash| Ok(fork.chain.block(hash).unwrap().change_list.into());
    let header = |hash| fork.chain.header(BlockId::Hash(hash));
    let wants = [
        Want::Header(BlockId::Hash(NEXT)),
        Want::ChangeList(FIRST_AFTER),
        Want::ChangeList(NEXT),
        Want::Header(BlockId::Hash(FIRST_AFTER)),
    ];
    let canonical = |answers: Vec<Result<Bytes, _>>| -> Vec<Result<Value, BackendError>> {
        let read = |bytes: Bytes| serde_json::from_slice(&bytes).unwrap_or(json!(bytes));
        answers.into_iter().map(|it| it.map(read)).collect()
    };
    assert_eq!(
        canonical(archived.fetch_batch(&wants, None)),
        canonical(vec![
            header(NEXT),
            list(FIRST_AFTER),
            list(NEXT),
            header(FIRST_AFTER)
        ])
    );
}

/// The block at the fork as a chain would have it that did not fork: the same
/// header without the two fields the fork added, under its own hash.
fn mutant() -> RecordedBlock {
    let file = fixtures().join("mutants/fork/hoodi-4219717-without-commitment.json");
    RecordedBlock::read(&fs::read(file).unwrap()).unwrap()
}

#[test]
fn a_block_after_the_fork_with_no_commitment_is_refused_everywhere() {
    let mutant = mutant();
    let fork = Fork::at(LAST_BEFORE);
    let real = fork.chain.header(BlockId::Hash(FIRST_AFTER)).unwrap();
    let mut header = Header::decode(&mut real.as_ref()).unwrap();
    header.block_access_list_hash = None;
    header.slot_number = None;
    assert_eq!(alloy_rlp::encode(&header), mutant.served.header_rlp);
    assert_eq!(keccak256(&mutant.served.header_rlp), mutant.hash);
    // Nothing else is wrong with it.
    let parsed = verify::header(&mutant.served.header_rlp, mutant.hash).unwrap();
    assert_eq!(parsed.change_list_hash(), None);
    assert!(mutant.served.check(560_048, mutant.hash).is_ok());

    let refused = |error: &StateError| {
        assert!(
            matches!(
                error,
                StateError::NoCommitment {
                    number: 4_219_717,
                    ..
                }
            ) && !error.is_missing(),
            "{error}"
        );
    };
    refused(&mutant.check().unwrap_err());

    let kept: Value = serde_json::from_slice(&mutant.to_json()).unwrap();
    let file = format!("blocks/{}.json", mutant.hash);
    fs::write(fork.dir.0.join(file), kept.to_string()).unwrap();
    let (scratch, tree) = registry();
    fork.archive(&tree, vec![fork.chain.clone()])
        .round(None, None)
        .unwrap();
    fork.moves_to(mutant.hash);
    let before = scratch.files();
    match fork
        .archive(&tree, vec![fork.chain.clone()])
        .round(None, None)
    {
        Err(ArchiveError::State(error)) => refused(&error),
        other => panic!("{other:?}"),
    }
    assert_eq!(scratch.files(), before);
    let state = fork.state(fork.chain.clone());
    refused(
        &state
            .find(BlockId::Latest)
            .and_then(|head| state.block(head.hash()))
            .unwrap_err(),
    );
}

/// Two archives that ran apart through the fork hold the same bytes for
/// every block.
#[test]
fn two_archives_of_the_fork_are_the_same() {
    let fork = Fork::at(NEXT);
    let trees = [Scratch::new(), Scratch::new()];
    let [one, other] = [0, 1].map(|at: usize| LocalTree::new(&trees[at].0));
    fork.archive(&one, vec![fork.chain.clone()])
        .round(Some(4_219_716), None)
        .unwrap();
    for head in [LAST_BEFORE, FIRST_AFTER, NEXT] {
        fork.moves_to(head);
        fork.archive(&other, vec![fork.chain.clone()])
            .round(None, None)
            .unwrap();
    }
    assert_eq!(trees[0].files(), trees[1].files());
    let same = compare(&one, &other, Network::Hoodi, None, None).unwrap();
    assert_eq!(same.range, Some((4_219_716, 4_219_718)));
    assert_eq!((same.same, same.differences.len()), (3, 0));
}

/// The block before the fork commits to no Change List, so two of them pass
/// every check, and only the snapshot says which one a row was made with.
#[test]
fn a_row_has_the_writes_the_snapshot_has() {
    let fork = Fork::at(NEXT);
    let (scratch, tree) = registry();
    let archive = fork.archive(&tree, vec![fork.chain.clone()]);
    archive.round(Some(4_219_716), None).unwrap();
    seal(&tree).unwrap();
    let first = scratch.read().unwrap();
    let row = |pinned: &Arc<Pinned>| {
        let node = Archived::new(pinned.clone(), Network::Hoodi, fork.chain.clone());
        let state = fork.state(Arc::new(node));
        let block = state.block(LAST_BEFORE).unwrap();
        score(&state, Some(pinned), &block).unwrap()
    };
    let before = row(&first);
    assert!(before.archived);
    assert_eq!(before.writes, 12);

    // The archive gets the other one, and so does the node.
    let short = |file: std::path::PathBuf| {
        let mut block: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let accounts = block["change_list"].as_array_mut().unwrap();
        for account in accounts {
            account["storageChanges"] = json!([]);
        }
        fs::remove_file(&file).unwrap();
        fs::write(&file, block.to_string()).unwrap();
    };
    let kept = format!("blocks/560048/4219716-{LAST_BEFORE}.json");
    let bytes = fs::read(scratch.0.join(&kept)).unwrap();
    short(scratch.0.join(&kept));
    short(fork.dir.0.join(format!("blocks/{LAST_BEFORE}.json")));

    // The snapshot no longer has its file, and says so. It is not read as
    // the block it was.
    let node = Archived::new(first.clone(), Network::Hoodi, fork.chain.clone());
    let state = fork.state(Arc::new(node));
    let block = state.block(LAST_BEFORE).unwrap();
    assert!(score(&state, Some(&first), &block).is_err());

    // A later snapshot has the other one, and each has its own row.
    seal(&tree).unwrap();
    let second = row(&scratch.read().unwrap());
    assert!(second.archived);
    assert_eq!(second.writes, 0);
    fs::write(scratch.0.join(&kept), bytes).unwrap();
    assert_eq!(row(&first), before);

    // With no such block in the snapshot a row says that it is one node's.
    let (scratch, _) = registry();
    let row = row(&scratch.read().unwrap());
    assert_eq!((row.archived, row.writes), (false, 0));
}

/// What this machine read of such a block before is on its disk, from another
/// node. A row is not made with that.
#[test]
fn a_block_that_was_read_before_does_not_stand_in() {
    let fork = Fork::at(LAST_BEFORE);
    let disk = Scratch::new();
    let writes = |serves: fn(B256, ServedBlock) -> Option<ServedBlock>, kept: bool| {
        let store = Store::new(&disk.0);
        let state = State::new(
            Network::Hoodi,
            Arc::new(Partly {
                node: fork.chain.clone(),
                name: "node",
                serves,
                says: None,
                live: true,
                refuses: |_| false,
                refused: AtomicUsize::new(0),
            }),
            Arc::new(RecordedHead(fork.chain.clone())),
            fork.chain.clone(),
            if kept { store } else { store.without_blocks() },
        );
        let listed = state.listed(LAST_BEFORE).unwrap();
        let block = state.block(LAST_BEFORE).unwrap();
        // The Change List alone is from where the block is.
        assert_eq!(listed.change_list.hash(), block.input.change_list().hash());
        block.input.change_list().accounts().len()
    };
    let nothing = |_, mut block: ServedBlock| {
        block.change_list = b"[]".into();
        Some(block)
    };
    let all = |_, block| Some(block);
    assert_eq!(writes(nothing, true), 0);
    // Right for a reader who asks what the chain did, and not for a row.
    assert_eq!(writes(all, true), 0);
    assert!(writes(all, false) > 0);
}

/// The archive never rests, and readers have the last snapshot until there
/// is a new one: what a job writes over stays readable as it was published.
#[test]
fn a_snapshot_is_still_whole_while_jobs_go_on() {
    let fork = Fork::at(LAST_BEFORE);
    let (scratch, tree) = registry();
    let archive = fork.archive(&tree, vec![fork.chain.clone()]);
    archive.round(None, None).unwrap();
    let first = seal(&tree).unwrap();
    let state = fork.state(fork.chain.clone());
    let block = state.block(LAST_BEFORE).unwrap();
    let row = |pinned| score(&state, Some(&pinned), &block).unwrap();
    let before = row(scratch.read().unwrap());
    before.keep(&tree).unwrap();
    let kept = scratch.files();

    // More hints for slots that share a file, and another envelope for the
    // same code.
    fork.moves_to(NEXT);
    archive.round(None, None).unwrap();
    for (file, bytes) in kept {
        let envelopes = file.starts_with("envelopes/") || file.starts_with("hints/by-slot/");
        if envelopes {
            let changed = if file.ends_with(".rlp") {
                vec![0xc0]
            } else {
                [&bytes[..], b" "].concat()
            };
            let part = scratch.0.join(".part");
            fs::write(&part, changed).unwrap();
            fs::rename(part, scratch.0.join(file)).unwrap();
        }
    }
    let again = scratch.read().unwrap();
    assert_eq!(again.snapshot().id(), first.id());
    assert_eq!(row(again), before);
    whole(&tree, Some(first.id().number)).unwrap();

    let second = seal(&tree).unwrap();
    assert_ne!(second.id(), first.id());
    whole(&tree, None).unwrap();
    whole(&tree, Some(first.id().number)).unwrap();
}
