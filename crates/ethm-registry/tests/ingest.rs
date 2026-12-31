//! Real rows of Sourcify's export, and answers of its API, to layouts.

mod common;

use std::{fs, path::Path, sync::Arc};

use alloy_primitives::{Address, B256};
use common::{Scratch, fixtures, hash};
use ethm_eip8317::NameGrade;
use ethm_registry::{LocalTree, from_source, ingest_answers, ingest_export, seal};
use ethm_state::{Source, SourceMatch};
use parquet::{
    data_type::{ByteArray, ByteArrayType, Int64Type},
    file::writer::SerializedFileWriter,
    schema::parser::parse_message_type,
};
use serde_json::json;

const HOLDER: Address = Address::repeat_byte(0x11);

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
    let layout = scratch
        .read()
        .unwrap()
        .layout(1, HOLDER, hook)
        .unwrap()
        .unwrap();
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
    for one in candidates.iter() {
        assert_eq!(one.envelope.contradictions()[0].kind.name(), "twin");
        assert!(one.envelope.name_grades("_report").is_empty());
    }
}

/// A real source that matches its code exactly, with a few variables.
fn exact_source() -> Source {
    let answers = fixtures().join("chains/hoodi-upgrade/sources");
    fs::read_dir(answers)
        .unwrap()
        .filter_map(|file| {
            let file = file.unwrap().path();
            let hash = file.file_stem()?.to_str()?.parse().ok()?;
            let source = Source::read(&fs::read(&file).unwrap(), hash)?;
            let entries = source.storage_layout.as_ref()?["storage"].as_array()?.len();
            (source.matched == SourceMatch::Exact && entries > 2).then_some(source)
        })
        .next()
        .unwrap()
}

/// The source with another name for its first variable.
fn renamed(source: &Source, name: &str) -> Source {
    let mut other = source.clone();
    other.storage_layout.as_mut().unwrap()["storage"][0]["label"] = json!(name);
    other
}

/// The names of a layout that have the compiler's word and those that lost
/// it, for each layout by its first variable.
fn graded(scratch: &Scratch, code_hash: B256) -> Vec<(String, bool, usize)> {
    let all = scratch.read().unwrap().candidates(code_hash).unwrap();
    let mut all: Vec<_> = all
        .iter()
        .map(|one| {
            let first = one.layout.labels().next().unwrap().to_owned();
            let build = one.envelope.name_grades(&first).contains(NameGrade::Build);
            (first, build, one.envelope.contradictions().len())
        })
        .collect();
    all.sort();
    all
}

/// Which layouts are twins is a fact of what is there, so neither the order
/// they came in nor what was there in between shows. In some of these orders
/// two partial matches are twins until one of them turns out to be exact.
#[test]
fn twins_do_not_depend_on_the_order_layouts_come_in() {
    let exact = exact_source();
    let of = |name: &str, matched| Source {
        matched,
        ..renamed(&exact, name)
    };
    let adds = [
        of("a", SourceMatch::Partial),
        of("b", SourceMatch::Partial),
        of("c", SourceMatch::Partial),
        of("a", SourceMatch::Exact),
    ];
    let mut first: Option<Vec<(String, Vec<u8>)>> = None;
    for order in 0..24 {
        let mut left: Vec<&Source> = adds.iter().collect();
        let mut at = order;
        let scratch = Scratch::new();
        let tree = LocalTree::new(&scratch.0);
        let mut last = None;
        for choices in (1..=4).rev() {
            let source = left.remove(at % choices);
            at /= choices;
            last = Some(tree.add(&from_source(source).unwrap()).unwrap());
        }
        // There is one exact match, so nothing speaks against its names.
        assert_eq!(last.unwrap().twins, None);
        seal(&tree).unwrap();
        assert_eq!(
            graded(&scratch, exact.code_hash),
            [
                ("a".to_owned(), true, 0),
                ("b".to_owned(), false, 1),
                ("c".to_owned(), false, 1),
            ],
            "order {order}"
        );
        let files = scratch.files();
        assert_eq!(first.get_or_insert(files.clone()), &files, "order {order}");
    }
}

/// What twins differ on is told from both sides, and only when a compiler
/// gave both layouts.
#[test]
fn an_added_twin_says_every_entry_that_differs() {
    let source = exact_source();
    let mut longer = source.clone();
    let entries = longer.storage_layout.as_mut().unwrap()["storage"]
        .as_array_mut()
        .unwrap();
    let mut extra = entries[0].clone();
    extra["slot"] = json!("4096");
    extra["label"] = json!("extra");
    entries.push(extra);
    for order in [[&source, &longer], [&longer, &source]] {
        let scratch = Scratch::new();
        let tree = LocalTree::new(&scratch.0);
        let [first, second] = order.map(|one| tree.add(&from_source(one).unwrap()).unwrap());
        assert_eq!(first.twins, None);
        assert_eq!(
            second.twins.unwrap().into_iter().collect::<Vec<_>>(),
            ["extra"]
        );
    }

    let getters = ["a", "b"].map(|name| {
        let mut one = from_source(&renamed(&source, name)).unwrap();
        one.envelope = one.envelope.without_evidence();
        one
    });
    let scratch = Scratch::new();
    let tree = LocalTree::new(&scratch.0);
    for one in &getters {
        assert_eq!(tree.add(one).unwrap().twins, None);
    }
}

/// A cell of an export.
enum Cell {
    Number(i64),
    Bytes(Vec<u8>),
}

/// Writes a table of an export: its columns, and then its rows.
fn table(dir: &Path, name: &str, columns: &[&str], rows: Vec<Vec<Cell>>) {
    let fields: String = columns
        .iter()
        .zip(&rows[0])
        .map(|(name, cell)| match cell {
            Cell::Number(_) => format!("required int64 {name}; "),
            Cell::Bytes(_) => format!("required binary {name}; "),
        })
        .collect();
    let schema = parse_message_type(&format!("message {name} {{ {fields} }}")).unwrap();
    let dir = dir.join(name);
    fs::create_dir_all(&dir).unwrap();
    let file = fs::File::create(dir.join("part.parquet")).unwrap();
    let mut file = SerializedFileWriter::new(file, Arc::new(schema), Arc::default()).unwrap();
    let mut group = file.next_row_group().unwrap();
    for at in 0..columns.len() {
        let mut column = group.next_column().unwrap().unwrap();
        let cells = rows.iter().map(|row| &row[at]);
        match &rows[0][at] {
            Cell::Number(_) => {
                let cells: Vec<i64> = cells
                    .map(|cell| match cell {
                        Cell::Number(number) => *number,
                        Cell::Bytes(_) => unreachable!(),
                    })
                    .collect();
                column.typed::<Int64Type>().write_batch(&cells, None, None)
            }
            Cell::Bytes(_) => {
                let cells: Vec<ByteArray> = cells
                    .map(|cell| match cell {
                        Cell::Bytes(bytes) => bytes.clone().into(),
                        Cell::Number(_) => unreachable!(),
                    })
                    .collect();
                column
                    .typed::<ByteArrayType>()
                    .write_batch(&cells, None, None)
            }
        }
        .unwrap();
        column.close().unwrap();
    }
    group.close().unwrap();
    file.close().unwrap();
}

/// One contract that was deployed twice. One deployment was matched in part
/// and the other exactly, and both have the same code.
#[test]
fn the_better_match_of_two_deployments_holds_for_the_code() {
    let source = exact_source();
    let word = |text: &str| Cell::Bytes(text.into());
    let layout = json!({ "storageLayout": source.storage_layout }).to_string();
    for matches in [["partial", "perfect"], ["perfect", "partial"]] {
        let (export, scratch) = (Scratch::new(), Scratch::new());
        let dir = &export.0;
        table(
            dir,
            "sourcify_matches",
            &["verified_contract_id", "runtime_match"],
            (1..)
                .zip(matches)
                .map(|(id, how)| vec![Cell::Number(id), word(how)])
                .collect(),
        );
        table(
            dir,
            "verified_contracts",
            &["id", "deployment_id", "compilation_id"],
            [(1, "one"), (2, "two")]
                .map(|(id, at)| vec![Cell::Number(id), word(at), word("built")])
                .into(),
        );
        table(
            dir,
            "contract_deployments",
            &["id", "contract_id"],
            ["one", "two"]
                .map(|at| vec![word(at), word("contract")])
                .into(),
        );
        table(
            dir,
            "contracts",
            &["id", "runtime_code_hash"],
            vec![vec![word("contract"), word("sha256")]],
        );
        let hash = Cell::Bytes(source.code_hash.to_vec());
        table(
            dir,
            "code",
            &["code_hash", "code_hash_keccak"],
            vec![vec![word("sha256"), hash]],
        );
        table(
            dir,
            "compiled_contracts",
            &["id", "version", "language", "name", "compilation_artifacts"],
            vec![vec![
                word("built"),
                word(&source.compiler),
                word("solidity"),
                word(&source.name),
                word(&layout),
            ]],
        );
        let done = ingest_export(dir, &LocalTree::new(&scratch.0)).unwrap();
        assert_eq!((done.exact, done.partial, done.changed), (1, 0, 1));
        assert!(done.skipped.is_empty() && done.twins.is_empty());
    }
}

/// A source that names the first variable of another differently. The names
/// both have keep the compiler's word.
#[test]
fn only_the_entries_twins_disagree_on_lose_their_grade() {
    let source = exact_source();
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
        for one in candidates.iter() {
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
        .layout(1, HOLDER, source.code_hash)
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
