//! Real rows of Sourcify's export, and answers of its API, to layouts.

mod common;

use std::fs;

use alloy_primitives::B256;
use common::{Scratch, fixtures, hash};
use ethm_eip8317::NameGrade;
use ethm_registry::{LocalTree, from_source, ingest_answers, ingest_export, seal};
use ethm_state::{Source, SourceMatch};
use serde_json::json;

/// The rows are of eight contracts: two that match their source exactly, one
/// of them with types it defines itself, five that match in part, and one in
/// Vyper.
#[test]
fn an_export_gives_a_layout_for_each_code_hash() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let done = ingest_export(&fixtures().join("sourcify-export"), &tree).unwrap();
    assert_eq!((done.exact, done.partial, done.changed), (3, 5, 8));
    assert_eq!(
        done.skipped.into_iter().collect::<Vec<_>>(),
        [(
            "the compiler gave no storage layout this build can read".to_owned(),
            1
        )]
    );
    let again = ingest_export(&fixtures().join("sourcify-export"), &tree).unwrap();
    assert_eq!(again.changed, 0);

    seal(&tree).unwrap();
    let hook = hash("0x5be8915265e76b37aff3bc974d915283120f048e4ce378bd32fab55e7ccef1bb");
    let layout = scratch.read().unwrap().layout(hook).unwrap().unwrap();
    assert!(
        layout
            .envelope
            .name_grades("pools")
            .contains(NameGrade::Build)
    );
}

/// Three real contracts with one runtime code and no metadata in it, so the
/// code cannot say which source it is of (sourcify issue 2961).
#[test]
fn two_layouts_for_one_code_hash_are_twins() {
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    let done = ingest_export(&fixtures().join("sourcify-export"), &tree).unwrap();
    let twins: Vec<_> = done
        .twins
        .values()
        .map(|entries| entries.iter().map(String::as_str).collect::<Vec<_>>())
        .collect();
    assert_eq!(twins, [["_report"]]);

    seal(&tree).unwrap();
    let code_hash = *done.twins.first_key_value().unwrap().0;
    let candidates = scratch.read().unwrap().candidates(code_hash).unwrap();
    assert_eq!(candidates.len(), 3);
    for one in &candidates {
        assert_eq!(one.envelope.contradictions()[0].kind.name(), "twin");
        assert!(one.envelope.name_grades("_report").is_empty());
    }
}

/// A source that names the first variable of another differently. The names
/// both have keep the compiler's word.
#[test]
fn only_the_entries_twins_disagree_on_lose_their_grade() {
    let answers = fixtures().join("chains/hoodi-upgrade/sources");
    let source = fs::read_dir(answers)
        .unwrap()
        .filter_map(|file| {
            let file = file.unwrap().path();
            let hash = file.file_stem()?.to_str()?.parse().ok()?;
            let source = Source::read(&fs::read(&file).unwrap(), hash)?;
            let entries = source.storage_layout.as_ref()?["storage"].as_array()?.len();
            (source.matched == SourceMatch::Exact && entries > 2).then_some(source)
        })
        .next()
        .unwrap();
    let mut other = source.clone();
    let entries = &mut other.storage_layout.as_mut().unwrap()["storage"];
    let (renamed, kept) = (
        entries[0]["label"].as_str().unwrap().to_owned(),
        entries[1]["label"].as_str().unwrap().to_owned(),
    );
    entries[0]["label"] = json!("somethingElse");

    let trees = [Scratch::new(), Scratch::new()];
    for (scratch, order) in trees.iter().zip([[&source, &other], [&other, &source]]) {
        let tree = LocalTree::new(&scratch.0);
        for source in order {
            tree.add(&from_source(source).unwrap()).unwrap();
        }
        assert!(!tree.add(&from_source(&source).unwrap()).unwrap().changed);
        seal(&tree).unwrap();
        let candidates = scratch
            .read()
            .unwrap()
            .candidates(source.code_hash)
            .unwrap();
        assert_eq!(candidates.len(), 2);
        for one in &candidates {
            let build = |name: &str| one.envelope.name_grades(name).contains(NameGrade::Build);
            assert!(build(&kept), "{kept}");
            let first = one
                .layout
                .labels()
                .find(|name| [&renamed[..], "somethingElse"].contains(name));
            assert!(!build(first.unwrap()));
        }
    }
    assert_eq!(trees[0].files(), trees[1].files());

    // One that matches only in part says nothing against an exact match.
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    other.matched = SourceMatch::Partial;
    tree.add(&from_source(&other).unwrap()).unwrap();
    tree.add(&from_source(&source).unwrap()).unwrap();
    seal(&tree).unwrap();
    let chosen = scratch
        .read()
        .unwrap()
        .layout(source.code_hash)
        .unwrap()
        .unwrap();
    assert!(
        chosen
            .envelope
            .name_grades(&renamed)
            .contains(NameGrade::Build)
    );
}

#[test]
fn an_answer_filed_under_another_hash_is_left_out() {
    let answers = fixtures().join("chains/hoodi-upgrade/sources");
    let scratch = Scratch::new();
    let copy = Scratch::new();
    let mut files: Vec<_> = fs::read_dir(answers)
        .unwrap()
        .map(|file| file.unwrap().path())
        .collect();
    files.sort();
    let wrong = format!("{}.json", B256::repeat_byte(7));
    fs::copy(&files[0], copy.0.join(files[0].file_name().unwrap())).unwrap();
    fs::copy(&files[0], copy.0.join(wrong)).unwrap();
    let done = ingest_answers(&copy.0, &LocalTree::new(&scratch.0)).unwrap();
    assert_eq!((done.exact + done.partial, done.skipped.len()), (1, 1));
}
