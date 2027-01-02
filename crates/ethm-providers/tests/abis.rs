//! ABIs and signatures, on what Sourcify answered and what compilers wrote.

mod common;
mod questions;

use std::{fs, path::Path, sync::Arc};

use alloy_primitives::{Address, Bytes, address, hex};
use common::{Scratch, fixtures, replay};
use ethm_providers::{
    AbiLookup, AbiProvider, Code, Described, FunctionName, GivenAbi, LocalArtifacts, NameOrigin,
    ReplayRpc, Rpc, Selector, Sourcify, UNIVERSAL_RESOLVER, Wanted,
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

/// The contract has immutable values and calls a library. What runs is not byte
/// for byte what the compiler wrote.
#[test]
fn a_build_is_found_by_the_code_it_deployed() {
    for (project, code) in [("foundry", "vault.hex"), ("hardhat", "hardhat-vault.hex")] {
        let find = |code: Vec<u8>| {
            let code = Code::new(code.into());
            local(project).contract(31337, Address::ZERO, &code)
        };
        let code = running(code).bytes().to_vec();
        let found = find(code.clone()).unwrap().unwrap();
        assert_eq!(
            (found.origin, &*found.name),
            (NameOrigin::LocalAbi, "Vault")
        );
        assert!(found.abi.function("keeper").is_some());
        // One byte that the compiler wrote is another.
        let mut other = code;
        other[0] ^= 1;
        assert_eq!(find(other), Ok(None), "{project}");
    }
}

/// An immutable value is in the code once for each place that reads it. A
/// deployment writes the same value to all of them, so code that has two is
/// another contract's.
#[test]
fn an_immutable_value_is_the_same_wherever_it_is_read() {
    // The places of `keeper`, as the compiler gave them.
    for (project, code, places) in [
        ("foundry", "vault.hex", [198, 604]),
        ("hardhat", "hardhat-vault.hex", [174, 243]),
    ] {
        let with = |changed: &[usize]| {
            let mut code = running(code).bytes().to_vec();
            for at in changed {
                code[at + 31] ^= 1;
            }
            let code = Code::new(code.into());
            let found = local(project).contract(31337, Address::ZERO, &code);
            found.unwrap().is_some()
        };
        assert!(with(&places), "{project}: another keeper");
        assert!(!with(&places[..1]), "{project}: two keepers");
        assert!(!with(&places[1..]), "{project}: two keepers");
    }
}

/// A zero word in the code can be a constant. Without the compiler's list of
/// places, only the very same code is this build.
#[test]
fn a_word_of_zero_is_not_taken_for_an_immutable_value() {
    // OpenZeppelin publishes its artifacts without the list.
    let proxy = LocalArtifacts::new(fixtures().join("artifacts/openzeppelin"));
    let find = |code: &Code| proxy.contract(1, Address::ZERO, code).unwrap();
    let file = "artifacts/openzeppelin/artifacts/TransparentUpgradeableProxy.json";
    let built: serde_json::Value =
        serde_json::from_slice(&fs::read(fixtures().join(file)).unwrap()).unwrap();
    let built = hex::decode(built["deployedBytecode"].as_str().unwrap()).unwrap();
    assert!(find(&Code::new(built.into())).is_some());
    assert_eq!(find(&running("transparent-proxy.hex")), None);
}

/// The code that an artifact of the project deploys, which has no immutable
/// values.
fn built(project: &Path, artifact: &str) -> Code {
    let file = fs::read(project.join(artifact)).unwrap();
    let file: serde_json::Value = serde_json::from_slice(&file).unwrap();
    let code = &file["deployedBytecode"];
    let code = code["object"].as_str().or_else(|| code.as_str()).unwrap();
    Code::new(hex::decode(code).unwrap().into())
}

/// Foundry and both versions of Hardhat say in three ways what a contract was
/// made of.
#[test]
fn the_source_of_a_build_is_what_the_compiler_was_given() {
    let sizes = |found: &Described| -> Vec<(String, usize)> {
        let files = found.files.iter();
        files
            .map(|(path, text)| (path.clone(), text.len()))
            .collect()
    };
    let of = |project: &str, code: &Code| {
        let found = local(project).source(31337, Address::ZERO, code);
        found.unwrap().unwrap()
    };
    let upgrade = fixtures().join("artifacts/upgrade");
    let found = of(
        "upgrade",
        &built(&upgrade, "out/CounterV2.sol/CounterV2.json"),
    );
    assert_eq!(
        sizes(&found),
        [
            ("src/Counter.sol".into(), 677),
            ("src/CounterV2.sol".into(), 691)
        ]
    );
    assert_eq!(found.compiler, "Solidity 0.8.30+commit.73712a01");
    let layout = found.storage_layout.unwrap();
    assert_eq!(layout["storage"][2]["label"], "step");

    let found = of("hardhat", &running("hardhat-vault.hex"));
    assert_eq!(sizes(&found), [("contracts/Vault.sol".into(), 683)]);
    assert!(found.compiler.starts_with("Solidity 0.8."), "{found:?}");

    // It says nothing of what the compiler wrote of the source, and the file of
    // the build has the proxy too, which this contract does not import.
    let hardhat3 = fixtures().join("artifacts/hardhat3");
    let found = of(
        "hardhat3",
        &built(
            &hardhat3,
            "artifacts/contracts/CounterV2.sol/CounterV2.json",
        ),
    );
    assert_eq!(
        sizes(&found),
        [
            ("project/contracts/Counter.sol".into(), 677),
            ("project/contracts/CounterV2.sol".into(), 691)
        ]
    );
    assert_eq!(found.compiler, "Solidity 0.8.30+commit.73712a01");
}

/// A file that was edited is not what runs, and a link can lead to any file of
/// the machine.
#[test]
fn a_source_file_is_given_only_as_it_was_compiled() {
    let project = Scratch::new("edited");
    for path in [
        "out/CounterV2.sol/CounterV2.json",
        "src/Counter.sol",
        "src/CounterV2.sol",
    ] {
        let to = project.0.join(path);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(fixtures().join("artifacts/upgrade").join(path), to).unwrap();
    }
    let code = built(&project.0, "out/CounterV2.sol/CounterV2.json");
    let look = || {
        let found = LocalArtifacts::new(&project.0).source(31337, Address::ZERO, &code);
        let found = found.unwrap().unwrap();
        (found.files.into_keys().collect::<Vec<_>>(), found.changed)
    };
    let (base, next) = ("src/Counter.sol".to_owned(), "src/CounterV2.sol".to_owned());
    assert_eq!(look(), (vec![base.clone(), next.clone()], vec![]));

    let file = project.0.join(&next);
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("{text}\n")).unwrap();
    assert_eq!(look(), (vec![base.clone()], vec![next.clone()]));

    #[cfg(unix)]
    {
        let elsewhere = project.0.join("elsewhere.sol");
        fs::write(&elsewhere, text).unwrap();
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        assert_eq!(look(), (vec![base], vec![next]));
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
        let given = given.then(|| GivenAbi::open(&file).unwrap());
        AbiLookup::new(
            given.into_iter().collect(),
            artifacts.then(|| local("foundry")),
            vec![Box::new(Sourcify::over(web.clone()))],
            None,
        )
    };
    let origin = |lookup: AbiLookup, code: &Code| {
        let target = Wanted {
            is_target: true,
            ..Wanted::default()
        };
        let looked = lookup.contract(1, UNIVERSAL_RESOLVER, code, &target);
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
        let lookup = AbiLookup::new(Vec::new(), None, repositories, None);
        let looked = lookup.contract(1, UNIVERSAL_RESOLVER, &code, &Wanted::default());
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
    let lookup = AbiLookup::new(
        Vec::new(),
        Some(local("foundry")),
        vec![Box::new(down)],
        None,
    );
    let any = Wanted::default();
    let looked = lookup.contract(1, Address::ZERO, &running("vault.hex"), &any);
    assert_eq!(looked.found.unwrap().name, "Vault");
    let other = Code::new(Bytes::from_static(b"\x00"));
    let looked = lookup.contract(1, Address::ZERO, &other, &any);
    assert_eq!((looked.found, looked.silent.len()), (None, 1));
    // Those that are seen most need nobody.
    let usual = Selector::Function(hex!("34fcd5be").into());
    let other = Selector::Function(hex!("70480275").into());
    let looked = lookup.signatures(&[usual, other]);
    assert_eq!((looked.found.len(), looked.silent.len()), (1, 1));
    assert!(looked.found.contains_key(&usual));
}

#[test]
fn a_file_that_is_given_can_be_a_list_or_an_artifact() {
    let scratch = Scratch::new("given");
    let artifact = fixtures().join("artifacts/foundry/out/Vault.sol/Vault.json");
    let built: serde_json::Value = serde_json::from_slice(&fs::read(&artifact).unwrap()).unwrap();
    let list = scratch.0.join("abi.json");
    fs::write(&list, built["abi"].to_string()).unwrap();
    for file in [&artifact, &list] {
        let given = vec![GivenAbi::open(file).unwrap()];
        let lookup = AbiLookup::new(given, None, Vec::new(), None);
        let target = Wanted {
            is_target: true,
            ..Wanted::default()
        };
        let looked = lookup.contract(1, Address::ZERO, &Code::new(Bytes::new()), &target);
        assert!(looked.found.unwrap().abi.error("NotKeeper").is_some());
    }
    let refused = GivenAbi::open(&fixtures().join("artifacts/vault.hex")).unwrap_err();
    assert!(refused.to_string().contains("neither an ABI"), "{refused}");
    assert!(GivenAbi::open(Path::new("nowhere.json")).is_err());
}

/// Two files for two contracts of one question. Each names only the contract
/// it is about, and a contract that somebody else describes keeps that name.
#[test]
fn a_given_file_names_only_the_contract_it_is_about() {
    let scratch = Scratch::new("scoped");
    let vault = fixtures().join("artifacts/foundry/out/Vault.sol/Vault.json");
    let list = scratch.0.join("abi.json");
    let ask =
        r#"[{"type":"function","name":"ask","stateMutability":"view","inputs":[],"outputs":[]}]"#;
    fs::write(&list, ask).unwrap();
    let (_, exact, web) = recorded(UNIVERSAL_RESOLVER);
    let given = [&list, &vault].map(|file| GivenAbi::open(file).unwrap());
    let sourcify = Box::new(Sourcify::over(web));
    let lookup = AbiLookup::new(given.into(), None, vec![sourcify], None);
    let named = |code: &Code, function: &str| {
        let wanted = Wanted {
            functions: vec![FunctionName::Name(function.into())],
            is_target: false,
        };
        let looked = lookup.contract(1, UNIVERSAL_RESOLVER, code, &wanted);
        let found = looked.found?;
        Some((found.origin, found.abi.function("ask").is_some()))
    };
    // The second file has the very code.
    let by_code = named(&running("vault.hex"), "ask");
    assert_eq!(by_code, Some((NameOrigin::GivenAbi, false)));
    // Nobody describes this code, and the first file has its function.
    let nobody = Code::new(Bytes::from_static(b"\x00"));
    assert_eq!(named(&nobody, "ask"), Some((NameOrigin::GivenAbi, true)));
    assert_eq!(named(&nobody, "other"), None);
    assert_eq!(
        named(&exact, "implementation"),
        Some((NameOrigin::Exact, false))
    );
    // It is the one contract that the user named, so they said what it is.
    let target = Wanted {
        is_target: true,
        ..Wanted::default()
    };
    let looked = lookup.contract(1, UNIVERSAL_RESOLVER, &exact, &target);
    assert_eq!(looked.found.unwrap().origin, NameOrigin::GivenAbi);
}

/// A library has its own address in its code, so that nobody calls it but by
/// `DELEGATECALL`. Only the account it was deployed to can say which.
#[test]
fn a_library_is_found_by_its_own_address() {
    let code = running("shares.hex");
    let at = |address| {
        let found = local("foundry").contract(31337, address, &code);
        found.unwrap().map(|found| found.name)
    };
    let shares = address!("5fbdb2315678afecb367f032d93f642f64180aa3");
    assert_eq!(at(shares), Some("Shares".into()));
    assert_eq!(at(questions::EMPTY), None);
}
