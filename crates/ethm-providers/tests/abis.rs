//! ABIs and signatures, on what Sourcify answered and what compilers wrote.

mod common;
mod questions;

use std::{fs, path::Path, sync::Arc};

use alloy_primitives::{Address, Bytes, hex};
use common::{Scratch, fixtures, replay};
use ethm_providers::{
    AbiLookup, AbiProvider, Code, GivenAbi, LocalArtifacts, NameOrigin, ReplayRpc, Rpc, Selector,
    Sourcify, UNIVERSAL_RESOLVER,
};

fn running(file: &str) -> Code {
    let text = fs::read_to_string(fixtures().join("artifacts").join(file)).unwrap();
    Code::new(hex::decode(text.trim()).unwrap().into())
}

/// The code at an address of the recording, and Sourcify as it was then.
fn recorded(address: Address) -> (Sourcify, Code, Arc<ReplayRpc>) {
    let (web, at) = replay("mainnet-abis");
    let code = Rpc::new(web.clone(), None).code(address, at).unwrap();
    (Sourcify::over(web.clone()), Code::new(code), web)
}

#[test]
fn a_match_without_the_metadata_is_used_and_called_partial() {
    let (sourcify, code, _) = recorded(questions::POOL_MANAGER);
    let found = sourcify.contract(1, questions::POOL_MANAGER, &code);
    let found = found.unwrap().unwrap();
    assert_eq!(found.origin, NameOrigin::PartialAbi);
    assert_eq!(found.origin.word(), Some("partial abi"));
    assert_eq!(found.name, "PoolManager");
    assert_eq!(found.compiler, "solc 0.8.26+commit.8a97fa7a");
    assert!(found.abi.function("swap").is_some());
    assert!(found.abi.event("ModifyLiquidity").is_some());
    assert!(found.files.contains_key("lib/v4-core/src/PoolManager.sol"));
}

#[test]
fn a_match_with_the_metadata_needs_no_word() {
    let (sourcify, code, _) = recorded(UNIVERSAL_RESOLVER);
    let found = sourcify.contract(1, UNIVERSAL_RESOLVER, &code);
    let found = found.unwrap().unwrap();
    assert_eq!(found.origin, NameOrigin::Exact);
    assert_eq!(found.origin.word(), None);
}

/// An address can hold other code by now, and on a fork somebody else's.
#[test]
fn source_of_other_code_is_not_used() {
    let (sourcify, _, _) = recorded(UNIVERSAL_RESOLVER);
    let other = running("vault.hex");
    assert_eq!(sourcify.contract(1, UNIVERSAL_RESOLVER, &other), Ok(None));
}

#[test]
fn a_selector_has_the_signatures_that_hash_to_it() {
    let (sourcify, _, web) = recorded(UNIVERSAL_RESOLVER);
    let found = sourcify.signatures(&questions::SELECTORS).unwrap();
    let of = |at: usize| found[&questions::SELECTORS[at]][0].as_str();
    assert_eq!(of(0), "executeBatch((address,uint256,bytes)[])");
    assert_eq!(of(1), "Transfer(address,address,uint256)");
    assert_eq!(of(2), "CurrencyNotSettled()");

    // A database that says something else is not believed.
    let mut recording = web.recording().clone();
    for fetched in &mut recording.fetched {
        fetched.answer = fetched.answer.replace("CurrencyNotSettled", "AllIsWell");
    }
    let sourcify = Sourcify::over(Arc::new(ReplayRpc::new(recording)));
    let found = sourcify.signatures(&questions::SELECTORS).unwrap();
    assert!(!found.contains_key(&questions::SELECTORS[2]));
    assert_eq!(found.len(), 2);
}

fn local(project: &str) -> LocalArtifacts {
    LocalArtifacts::new(fixtures().join("artifacts").join(project))
}

/// Both contracts have immutable values, and one calls a library. What runs is
/// not byte for byte what the compiler wrote.
#[test]
fn a_build_is_found_by_the_code_it_deployed() {
    for (project, code, name, function) in [
        ("foundry", "vault.hex", "Vault", "keeper"),
        (
            "hardhat",
            "transparent-proxy.hex",
            "TransparentUpgradeableProxy",
            "",
        ),
    ] {
        let found = local(project).contract(31337, Address::ZERO, &running(code));
        let found = found.unwrap().unwrap();
        assert_eq!((found.origin, &*found.name), (NameOrigin::LocalAbi, name));
        assert_eq!(found.abi.function(function).is_some(), !function.is_empty());
        // One byte that the compiler wrote is another.
        let mut other = running(code).bytes().to_vec();
        other[0] ^= 1;
        let other = Code::new(other.into());
        assert_eq!(
            local(project).contract(31337, Address::ZERO, &other),
            Ok(None)
        );
    }
}

/// The daemon goes on while somebody builds.
#[test]
fn a_new_build_is_seen() {
    let project = Scratch::new("build");
    let artifacts = LocalArtifacts::new(&project.0);
    let find = || {
        let found = artifacts.contract(31337, Address::ZERO, &running("vault.hex"));
        found.unwrap().map(|found| found.name)
    };
    assert_eq!(find(), None);
    let out = project.0.join("out/Vault.sol");
    fs::create_dir_all(&out).unwrap();
    let built = fixtures().join("artifacts/foundry/out/Vault.sol/Vault.json");
    fs::copy(&built, out.join("Vault.json")).unwrap();
    assert_eq!(find(), Some("Vault".into()));
    fs::write(out.join("Vault.json"), "{}").unwrap();
    assert_eq!(find(), None);
}

/// An account with no code is no contract that has none.
#[test]
fn no_code_is_no_build() {
    let found = local("foundry").contract(1, Address::ZERO, &Code::new(Bytes::new()));
    assert_eq!(found, Ok(None));
}

#[test]
fn the_first_that_knows_the_code_gives_the_names() {
    let (_, exact, web) = recorded(UNIVERSAL_RESOLVER);
    let vault = running("vault.hex");
    let file = fixtures().join("artifacts/foundry/out/Vault.sol/Vault.json");
    let lookup = |given: bool, artifacts: bool| {
        AbiLookup::new(
            given.then(|| GivenAbi::open(&file).unwrap()),
            artifacts.then(|| local("foundry")),
            vec![Box::new(Sourcify::over(web.clone()))],
            None,
        )
    };
    let origin = |lookup: AbiLookup, code: &Code| {
        let looked = lookup.contract(1, UNIVERSAL_RESOLVER, code);
        assert_eq!(looked.silent, []);
        looked.found.map(|found| found.origin)
    };
    assert_eq!(
        origin(lookup(true, true), &exact),
        Some(NameOrigin::GivenAbi)
    );
    assert_eq!(
        origin(lookup(false, true), &vault),
        Some(NameOrigin::LocalAbi)
    );
    assert_eq!(origin(lookup(false, true), &exact), Some(NameOrigin::Exact));
    assert_eq!(origin(lookup(false, false), &vault), None);
}

/// A repository that has only a partial match is asked first here, and the one
/// with an exact match still wins.
#[test]
fn an_exact_match_goes_before_a_partial_one() {
    let (_, code, web) = recorded(UNIVERSAL_RESOLVER);
    let mut partial = web.recording().clone();
    for fetched in &mut partial.fetched {
        let said = r#""runtimeMatch":"exact_match""#;
        fetched.answer = fetched.answer.replace(said, r#""runtimeMatch":"match""#);
    }
    let sourcify = |recording| -> Box<dyn AbiProvider> {
        Box::new(Sourcify::over(Arc::new(ReplayRpc::new(recording))))
    };
    let both = vec![sourcify(partial.clone()), sourcify(web.recording().clone())];
    let of = |repositories| {
        let lookup = AbiLookup::new(None, None, repositories, None);
        let looked = lookup.contract(1, UNIVERSAL_RESOLVER, &code);
        looked.found.unwrap().origin
    };
    assert_eq!(of(both), NameOrigin::Exact);
    assert_eq!(of(vec![sourcify(partial)]), NameOrigin::PartialAbi);
}

/// A repository that is down takes away its names and nothing else.
#[test]
fn a_silent_repository_is_named_and_skipped() {
    let (_, _, web) = recorded(UNIVERSAL_RESOLVER);
    let mut recording = web.recording().clone();
    recording.fetched.clear();
    let down = Sourcify::over(Arc::new(ReplayRpc::new(recording)));
    let lookup = AbiLookup::new(None, Some(local("foundry")), vec![Box::new(down)], None);
    let looked = lookup.contract(1, Address::ZERO, &running("vault.hex"));
    assert_eq!(looked.found.unwrap().name, "Vault");
    let other = Code::new(Bytes::from_static(b"\x00"));
    let looked = lookup.contract(1, Address::ZERO, &other);
    assert_eq!((looked.found, looked.silent.len()), (None, 1));
    let looked = lookup.signatures(&[Selector::Function(hex!("34fcd5be").into())]);
    assert_eq!((looked.found.len(), looked.silent.len()), (0, 1));
}

#[test]
fn a_file_that_is_given_can_be_a_list_or_an_artifact() {
    let scratch = Scratch::new("given");
    let artifact = fixtures().join("artifacts/foundry/out/Vault.sol/Vault.json");
    let built: serde_json::Value = serde_json::from_slice(&fs::read(&artifact).unwrap()).unwrap();
    let list = scratch.0.join("abi.json");
    fs::write(&list, built["abi"].to_string()).unwrap();
    for file in [&artifact, &list] {
        let given = GivenAbi::open(file).unwrap();
        let found = given.contract(1, Address::ZERO, &Code::new(Bytes::new()));
        assert!(found.unwrap().unwrap().abi.error("NotKeeper").is_some());
    }
    let refused = GivenAbi::open(&fixtures().join("artifacts/vault.hex")).unwrap_err();
    assert!(refused.to_string().contains("neither an ABI"), "{refused}");
    assert!(GivenAbi::open(Path::new("nowhere.json")).is_err());
}
