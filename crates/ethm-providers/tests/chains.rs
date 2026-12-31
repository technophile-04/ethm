//! Which node is asked, and which chain it is on.

mod common;

use std::{cell::RefCell, sync::Arc};

use common::replay;
use ethm_providers::{ChainError, ChainId, ChainProfile, EvmRules, NodeChoice, ReplayRpc};

fn none(_: &str) -> Option<String> {
    None
}

/// The recorded node, saying that it is on this chain.
fn node_on(chain_id: u64) -> Arc<ReplayRpc> {
    let (node, _) = replay("local-calls");
    let mut recording = node.recording().clone();
    recording.exchanges = serde_json::from_value(serde_json::json!([
        { "method": "eth_chainId", "params": [], "result": format!("{chain_id:#x}") }
    ]))
    .unwrap();
    Arc::new(ReplayRpc::new(recording))
}

#[test]
fn a_chain_that_is_named_has_a_node() {
    for (name, chain_id, rules) in [
        ("mainnet", 1, EvmRules::Ethereum),
        ("base", 8453, EvmRules::OpStack),
        ("arbitrum", 42161, EvmRules::Arbitrum),
        ("optimism", 10, EvmRules::OpStack),
        ("sepolia", 11_155_111, EvmRules::Ethereum),
        ("hoodi", 560_048, EvmRules::Ethereum),
    ] {
        for chain in [name.to_owned(), chain_id.to_string()] {
            let choice = NodeChoice::new(Some(chain.parse().unwrap()), None, none).unwrap();
            // A chain's own node is not asked which chain it is on.
            let (profile, _) = choice.open(None).unwrap();
            assert_eq!((&*profile.name, profile.chain_id), (name, chain_id));
            assert_eq!(profile.rules, rules);
            assert_eq!(Some(choice.url()), profile.rpc_url);
        }
    }
    assert_eq!(
        "polygon".parse::<ChainId>(),
        Err(ChainError::Unknown("polygon".into()))
    );
    assert_eq!(
        NodeChoice::new(Some(ChainId(137)), None, none),
        Err(ChainError::NoNode(137))
    );
}

#[test]
fn a_node_that_is_named_says_which_chain_it_is_on() {
    let choice = NodeChoice::new(None, Some("https://node.example/v2/SECRET"), none).unwrap();
    let (profile, _) = choice.open_over(node_on(8453), None).unwrap();
    assert_eq!(profile.name, "base");
    let (profile, _) = choice.open_over(node_on(137), None).unwrap();
    assert_eq!(profile, ChainProfile::of(137));
    assert_eq!((&*profile.name, profile.rpc_url), ("chain-137", None));
    assert_eq!(profile.rules, EvmRules::Unknown);
    // A chain that is named too has to be that one.
    let choice = NodeChoice::new(Some(ChainId(8453)), Some("https://node.example"), none).unwrap();
    let refused = choice.open_over(node_on(1), None).err().unwrap();
    assert!(
        refused
            .to_string()
            .contains("is on chain 1, and base is chain 8453")
    );
    let refused = NodeChoice::new(None, Some("node.example/SECRET"), none).unwrap_err();
    assert!(!refused.to_string().contains("SECRET"));
}

/// Anvil can fork any chain, and is then on that one.
#[test]
fn a_local_node_is_on_the_chain_it_says() {
    let choice = NodeChoice::new(Some(ChainId(31337)), None, none).unwrap();
    assert_eq!(choice.url(), "http://127.0.0.1:8545");
    for (chain_id, name) in [(31337, "local"), (1, "mainnet")] {
        let (profile, _) = choice.open_over(node_on(chain_id), None).unwrap();
        assert_eq!(profile.name, name);
    }
}

/// A flag goes before the variable of the chain, and that one before the one
/// that other tools use too. Nothing else is looked for.
#[test]
fn a_variable_names_a_node_when_no_flag_does() {
    let asked = RefCell::new(Vec::new());
    let url = |rpc: Option<&str>, set: &[(&str, &str)]| {
        let variable = |name: &str| {
            asked.borrow_mut().push(name.to_owned());
            let set = set.iter().find(|(it, _)| *it == name);
            set.map(|(_, url)| (*url).to_owned())
        };
        let choice = NodeChoice::new(Some(ChainId(8453)), rpc, variable).unwrap();
        choice.url().to_owned()
    };
    let own = ("ETHM_RPC_BASE", "https://own.example");
    let shared = ("ETH_RPC_URL", "https://shared.example");
    let flag = Some("https://flag.example");
    assert_eq!(url(flag, &[own, shared]), "https://flag.example");
    assert_eq!(url(None, &[own, shared]), own.1);
    assert_eq!(url(None, &[shared]), shared.1);
    assert_eq!(
        url(None, &[("ETH_RPC_URL", "")]),
        "https://base-rpc.publicnode.com"
    );
    let mut asked = asked.into_inner();
    asked.sort();
    asked.dedup();
    assert_eq!(asked, ["ETHM_RPC_BASE", "ETH_RPC_URL"]);
}

/// The path of a node's URL is often its key, and a log prints what it is given.
#[test]
fn a_choice_is_printed_without_its_key() {
    let choice = NodeChoice::new(None, Some("https://me:pa55@node.example/v2/SECRET"), |_| {
        None
    });
    let printed = format!("{:?}", choice.unwrap());
    assert!(printed.contains("https://node.example"), "{printed}");
    assert!(
        !printed.contains("SECRET") && !printed.contains("pa55"),
        "{printed}"
    );
}

/// What has the name of a chain in a file finds that chain again, also one
/// that has only an id.
#[test]
fn a_chain_is_written_by_its_name() {
    for (chain, name) in [(1, "mainnet"), (560_048, "hoodi"), (137, "chain-137")] {
        let written = serde_json::to_value(ChainId(chain)).unwrap();
        assert_eq!(written, name);
        assert_eq!(
            serde_json::from_value::<ChainId>(written).unwrap(),
            ChainId(chain)
        );
    }
    assert_eq!("8453".parse(), Ok(ChainId(8453)));
}

/// A recording is chosen like a node, and says which chain it is of.
#[test]
fn a_recording_answers_for_a_node() {
    let file = common::fixtures().join("rpc/local-calls.json.gz");
    let url = format!("fixture:{}", file.display());
    let choice = NodeChoice::new(None, Some(&url), none).unwrap();
    assert!(choice.recording().unwrap().is_some());
    let gone = NodeChoice::new(None, Some("fixture:/nowhere.json"), none).unwrap();
    assert!(matches!(gone.open(None), Err(ChainError::Recording(_))));
}
