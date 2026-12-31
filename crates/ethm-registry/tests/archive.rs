//! An archive with holes, nodes that forget, and nodes that lie.

mod common;

use std::{
    fs,
    sync::{Arc, atomic::AtomicUsize},
};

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
        says: None,
        live: false,
        refuses: |_| false,
        refused: AtomicUsize::new(0),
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
    assert!(scratch.blocks().is_empty());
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

/// Two blocks at one height, and then two at each of two. There is a file for
/// every number all the time, and none of them says which block is on the
/// chain. Nor does a node that names another block for a number.
#[test]
fn a_reorg_at_the_same_height_is_followed() {
    let fork = Fork::at(LAST_BEFORE);
    let list = fork.chain.block(NEXT).unwrap().change_list;
    let orphan = fork.chain.add_child(LAST_BEFORE, &list, "orphan").unwrap();
    let above = fork.chain.add_child(orphan, &list, "above").unwrap();
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let lost = Arc::new(Partly {
        node: fork.chain.clone(),
        name: "lost",
        serves: |_, block| Some(block),
        says: Some(orphan),
        live: false,
        refuses: |_| false,
        refused: AtomicUsize::new(0),
    });
    let round = |head| {
        fork.moves_to(head);
        let archive = fork.archive(&tree, vec![lost.clone()]);
        let kept = archive.round(Some(4_219_716), None).unwrap().kept;
        kept.iter().map(|kept| kept.hash).collect::<Vec<_>>()
    };
    assert_eq!(round(orphan), [LAST_BEFORE, orphan]);
    // At the tip.
    assert_eq!(round(FIRST_AFTER), [FIRST_AFTER]);
    assert_eq!(round(above), [above]);
    // At the tip and below it, where both blocks of 4,219,717 are there.
    assert_eq!(round(NEXT), [NEXT]);
    assert!(round(above).is_empty());
}

/// What is there for a number is an orphan, and the block of the chain is
/// still missing.
#[test]
fn an_orphan_does_not_hide_a_hole() {
    let fork = Fork::at(LAST_BEFORE);
    let list = fork.chain.block(NEXT).unwrap().change_list;
    let orphan = fork.chain.add_child(LAST_BEFORE, &list, "orphan").unwrap();
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let forgets = partly(&fork, "forgets", |hash, block| {
        (hash != FIRST_AFTER).then_some(block)
    });
    let round = |head, node: &Arc<dyn StateBackend>| {
        fork.moves_to(head);
        let archive = fork.archive(&tree, vec![node.clone()]);
        let round = archive.round(None, None).unwrap();
        let kept: Vec<B256> = round.kept.iter().map(|kept| kept.hash).collect();
        let missing: Vec<u64> = round.missing.iter().map(|(number, _)| *number).collect();
        (kept, missing)
    };
    assert_eq!(round(orphan, &forgets), (vec![orphan], vec![]));
    assert_eq!(round(NEXT, &forgets), (vec![NEXT], vec![4_219_717]));
    // It is asked for again on every round, until a node has it.
    assert_eq!(round(NEXT, &forgets), (vec![], vec![4_219_717]));
    let node: Arc<dyn StateBackend> = fork.chain.clone();
    assert_eq!(round(NEXT, &node), (vec![FIRST_AFTER], vec![]));
    assert_eq!(round(NEXT, &node), (vec![], vec![]));
}

/// The first blocks of the range were not to be had. The next round, which
/// is not told where to start, still knows of them.
#[test]
fn the_earliest_block_that_was_asked_for_is_remembered() {
    let fork = Fork::at(NEXT);
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let forgets = partly(&fork, "forgets", |hash, block| {
        (hash == NEXT).then_some(block)
    });
    let first = fork
        .archive(&tree, vec![forgets])
        .round(Some(4_219_716), None)
        .unwrap();
    assert_eq!((first.kept.len(), first.missing.len()), (1, 2));
    let archive = fork.archive(&tree, vec![fork.chain.clone()]);
    let second = archive.round(None, None).unwrap();
    assert_eq!(second.range, Some((4_219_716, 4_219_718)));
    let kept: Vec<B256> = second.kept.iter().map(|kept| kept.hash).collect();
    assert_eq!(kept, [LAST_BEFORE, FIRST_AFTER]);
}

/// Two archives with the same wrong files are not two good archives.
#[test]
fn the_same_damage_on_both_sides_is_a_difference() {
    let fork = Fork::at(NEXT);
    let trees = [Scratch::new(), Scratch::new()];
    let [one, other] = [0, 1].map(|at: usize| LocalTree::new(&trees[at].0));
    let archive = |tree: &LocalTree| {
        let archive = fork.archive(tree, vec![fork.chain.clone()]);
        archive.round(Some(4_219_716), None).unwrap();
    };
    archive(&one);
    archive(&other);
    let found = |network| {
        let compared = compare(&one, &other, network, None, None).unwrap();
        let said = compared.differences.into_iter();
        (
            compared.same,
            said.map(|(_, what)| what).collect::<Vec<_>>(),
        )
    };
    assert_eq!(found(Network::Hoodi), (3, vec![]));

    for scratch in &trees {
        fs::remove_dir_all(scratch.0.join("hints/560048")).unwrap();
    }
    let (same, said) = found(Network::Hoodi);
    assert_eq!((same, said.len()), (0, 6));
    assert!(said.iter().all(|what| what.contains("has no hints")));

    // The block of one height under another, and all of them under another
    // chain.
    for scratch in &trees {
        let blocks = scratch.0.join("blocks/560048");
        fs::rename(
            blocks.join(format!("4219718-{NEXT}.json")),
            blocks.join(format!("4219719-{NEXT}.json")),
        )
        .unwrap();
    }
    let (_, said) = found(Network::Hoodi);
    let wrong = said
        .iter()
        .filter(|what| what.contains("it is block 4219718 of chain 560048"));
    assert_eq!(wrong.count(), 2, "{said:?}");
    for scratch in &trees {
        let blocks = scratch.0.join("blocks");
        fs::rename(blocks.join("560048"), blocks.join("1")).unwrap();
    }
    let (same, said) = found(Network::Mainnet);
    assert_eq!(same, 0);
    assert!(said.iter().any(|what| what.contains("of chain 560048")));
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
    assert!(scratch.blocks().is_empty());
    fork.moves_to(NEXT);
    let round = archive.round(Some(4_219_718), None).unwrap();
    assert_eq!(round.range, Some((4_219_718, 4_219_718)));
}
