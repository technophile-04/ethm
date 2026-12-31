//! An archive with holes, nodes that forget, and nodes that lie.

mod common;

use std::{fs, sync::Arc};

use alloy_primitives::B256;
use common::{FIRST_AFTER, Fork, LAST_BEFORE, NEXT, Partly, Scratch};
use ethm_registry::{LocalTree, compare};
use ethm_state::{Network, ServedBlock, StateBackend};

fn partly(
    fork: &Fork,
    name: &'static str,
    serves: fn(B256, ServedBlock) -> Option<ServedBlock>,
) -> Arc<dyn StateBackend> {
    Arc::new(Partly {
        node: fork.chain.clone(),
        name,
        serves,
    })
}

/// A block no node had is asked for again, and it is there once one has it.
#[test]
fn a_hole_is_filled_when_a_node_can() {
    let fork = Fork::at(NEXT);
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let forgets = partly(&fork, "forgets", |hash, block| {
        (hash != FIRST_AFTER).then_some(block)
    });
    let from = Some(4_219_716);
    let first = fork
        .archive(&tree, vec![forgets.clone()])
        .round(from, None)
        .unwrap();
    let kept: Vec<u64> = first.kept.iter().map(|kept| kept.number).collect();
    assert_eq!(kept, [4_219_716, 4_219_718]);
    assert_eq!(first.missing.len(), 1);
    assert_eq!(first.missing[0].0, 4_219_717);
    assert!(first.missing[0].1.contains("pruned history unavailable"));

    let both = fork.archive(&tree, vec![forgets, fork.chain.clone()]);
    let second = both.round(None, None).unwrap();
    assert_eq!(second.range, Some((4_219_716, 4_219_718)));
    assert_eq!(second.kept.len(), 1);
    assert_eq!(
        second.kept[0].from,
        "recording ".to_owned() + &dir_name(&fork)
    );
    assert!(second.missing.is_empty());
    assert_eq!(both.round(None, None).unwrap().kept, []);
}

fn dir_name(fork: &Fork) -> String {
    fork.dir.0.file_name().unwrap().to_str().unwrap().into()
}

/// A Change List that is not the one the header commits to is not kept. The
/// next node is asked.
#[test]
fn a_wrong_change_list_is_not_kept() {
    let fork = Fork::at(FIRST_AFTER);
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let lies = partly(&fork, "lies", |_, mut block| {
        block.change_list = b"[]".into();
        Some(block)
    });
    let alone = fork
        .archive(&tree, vec![lies.clone()])
        .round(None, None)
        .unwrap();
    assert_eq!((alone.kept.len(), alone.missing.len()), (0, 1));
    assert_eq!(scratch.files(), []);
    let both = fork.archive(&tree, vec![lies, fork.chain.clone()]);
    let round = both.round(None, None).unwrap();
    assert_eq!(round.kept.len(), 1);
    assert!(round.notes[0].contains("from lies"), "{:?}", round.notes);
}

/// The block below a hole decides nothing: what is kept for a number is on
/// the chain only when the block above it says so.
#[test]
fn a_block_that_was_reorged_out_is_fetched_again() {
    let fork = Fork::at(LAST_BEFORE);
    let list = fork.chain.block(NEXT).unwrap().change_list;
    let orphan = fork.chain.add_child(LAST_BEFORE, &list, "orphan").unwrap();
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let round = |head| {
        fork.moves_to(head);
        let archive = fork.archive(&tree, vec![fork.chain.clone()]);
        let kept = archive.round(Some(4_219_716), None).unwrap().kept;
        kept.iter().map(|kept| kept.hash).collect::<Vec<_>>()
    };
    assert_eq!(round(orphan), [LAST_BEFORE, orphan]);
    assert_eq!(round(NEXT), [FIRST_AFTER, NEXT]);
}

#[test]
fn a_comparison_finds_each_difference() {
    let fork = Fork::at(NEXT);
    let trees = [Scratch::new(), Scratch::new()];
    let [one, other] = [0, 1].map(|at: usize| LocalTree::new(&trees[at].0));
    for tree in [&one, &other] {
        fork.archive(tree, vec![fork.chain.clone()])
            .round(Some(4_219_716), None)
            .unwrap();
    }
    let file = |number: u64, hash: B256| {
        trees[1]
            .0
            .join(format!("blocks/560048/{number}-{hash}.json"))
    };
    fs::remove_file(file(4_219_717, FIRST_AFTER)).unwrap();
    // Before the fork a header commits to no list, so two archives can hold
    // two of them, and each passes its own checks.
    let before = file(4_219_716, LAST_BEFORE);
    let mut block: serde_json::Value = serde_json::from_slice(&fs::read(&before).unwrap()).unwrap();
    block["change_list"][0]["storageChanges"] = serde_json::json!([]);
    fs::write(&before, block.to_string()).unwrap();
    fs::write(trees[1].0.join(format!("hints/560048/{NEXT}.rlp")), [0xc0]).unwrap();

    let found = compare(&one, &other, Network::Hoodi, None, None).unwrap();
    assert_eq!(found.same, 0);
    let found: Vec<(u64, bool)> = found
        .differences
        .iter()
        .zip([
            "the change lists differ",
            "the second archive does not have",
            "the hints differ",
        ])
        .map(|((number, what), wanted)| (*number, what.starts_with(wanted)))
        .collect();
    assert_eq!(
        found,
        [(4_219_716, true), (4_219_717, true), (4_219_718, true)]
    );
}

/// A job that is started for blocks still to come keeps none before them.
#[test]
fn a_range_that_is_not_settled_yet_keeps_nothing() {
    let fork = Fork::at(FIRST_AFTER);
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let archive = fork.archive(&tree, vec![fork.chain.clone()]);
    let round = archive.round(Some(4_219_718), None).unwrap();
    assert_eq!((round.range, round.head), (None, 4_219_717));
    assert_eq!(scratch.files(), []);
    fork.moves_to(NEXT);
    let round = archive.round(Some(4_219_718), None).unwrap();
    assert_eq!(round.range, Some((4_219_718, 4_219_718)));
}
