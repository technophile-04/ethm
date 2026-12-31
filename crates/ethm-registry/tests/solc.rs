//! From recorded source to a Layout File. The compiler's own output is the
//! independent answer: every variable must be where it says.

use std::{fs, path::Path};

use alloy_primitives::{B256, U256};
use ethm_registry::{SolcError, from_source};
use ethm_state::{Source, SourceMatch};
use serde_json::{Value, json};

/// Every source in the recorded chains, as Sourcify served it, with the hash
/// of the code it is for.
fn recorded() -> Vec<(B256, Vec<u8>)> {
    let chains = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/chains");
    let mut all = Vec::new();
    for chain in fs::read_dir(chains).unwrap() {
        // A chain that no source was looked up on has none.
        let Ok(files) = fs::read_dir(chain.unwrap().path().join("sources")) else {
            continue;
        };
        for file in files {
            let path = file.unwrap().path();
            let hash = path.file_stem().unwrap().to_str().unwrap().parse().unwrap();
            all.push((hash, fs::read(path).unwrap()));
        }
    }
    all.sort();
    all
}

#[test]
fn every_variable_is_where_the_compiler_put_it() {
    let (mut variables, mut exact, mut partial, mut older) = (0, 0, 0, 0);
    for (hash, body) in recorded() {
        let source = Source::read(&body, hash).unwrap();
        let answer: Value = serde_json::from_slice(&body).unwrap();
        // Compilers give one from 0.5.13 on. An older one is an error, and
        // not a layout with nothing in it.
        if answer["storageLayout"].is_null() {
            let version = answer["compilation"]["compilerVersion"].as_str().unwrap();
            assert!(version.starts_with("0.4."), "{}: {version}", source.name);
            assert!(from_source(&source).is_err(), "{}", source.name);
            older += 1;
            continue;
        }
        let converted =
            from_source(&source).unwrap_or_else(|error| panic!("{}: {error}", source.name));
        for entry in answer["storageLayout"]["storage"].as_array().unwrap() {
            let slot: U256 = entry["slot"].as_str().unwrap().parse().unwrap();
            let offset = entry["offset"].as_u64().unwrap();
            let label = entry["label"].as_str().unwrap();
            // `label_at` names the first variable of a packed slot.
            if offset == 0 {
                let found = converted.layout.label_at(slot).unwrap();
                assert_eq!(found.split('$').next().unwrap(), label, "{}", source.name);
            }
            variables += 1;
        }
        assert_eq!(converted.envelope.layout(), converted.layout.id());
        match source.matched {
            SourceMatch::Exact => exact += 1,
            SourceMatch::Partial => partial += 1,
        }
    }
    assert!(
        variables > 40 && exact > 3 && partial > 0 && older == 3,
        "{variables} {exact} {partial} {older}"
    );
}

/// The names of two private variables called `__gap` must differ, or a reader
/// takes one for the other.
#[test]
fn a_name_that_is_there_twice_says_which_slot_it_is() {
    let (hash, body) = recorded()
        .into_iter()
        .find(|(_, body)| String::from_utf8_lossy(body).contains("EtnaSignalService"))
        .unwrap();
    let layout = from_source(&Source::read(&body, hash).unwrap())
        .unwrap()
        .layout;
    assert_eq!(layout.label_at(U256::from(1)), Some("__gap$1"));
    assert_eq!(layout.label_at(U256::from(52)), Some("__gap$52"));
    assert_eq!(layout.label_at(U256::from(51)), Some("_owner"));
}

/// Stored mutants of one answer, each with one thing wrong.
#[test]
fn an_answer_for_other_code_or_with_an_unknown_type_is_refused() {
    let (hash, body) = recorded().remove(0);
    assert!(Source::read(&body, B256::repeat_byte(1)).is_none());
    let mut other: Value = serde_json::from_slice(&body).unwrap();
    other["runtimeBytecode"]["onchainBytecode"] = json!("0x00");
    assert!(Source::read(&serde_json::to_vec(&other).unwrap(), hash).is_none());

    let mut strange: Value = serde_json::from_slice(&body).unwrap();
    strange["storageLayout"] = json!({
        "storage": [{ "label": "x", "slot": "0", "offset": 0, "type": "t_new" }],
        "types": { "t_new": { "encoding": "transient_mapping", "label": "x", "numberOfBytes": "32" } },
    });
    let source = Source::read(&serde_json::to_vec(&strange).unwrap(), hash).unwrap();
    assert_eq!(
        from_source(&source).unwrap_err(),
        SolcError::Type("t_new".into())
    );

    let mut vyper: Value = serde_json::from_slice(&body).unwrap();
    vyper["compilation"]["language"] = json!("Vyper");
    let source = Source::read(&serde_json::to_vec(&vyper).unwrap(), hash).unwrap();
    assert_eq!(from_source(&source).unwrap_err(), SolcError::None);
}
