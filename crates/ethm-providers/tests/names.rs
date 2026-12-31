//! Names for addresses, on what mainnet and its gateways answered.

mod common;
mod questions;

use std::{fs, net::TcpListener, path::Path, sync::Arc, thread, time::Duration};

use alloy_primitives::{Address, address, hex};
use alloy_sol_types::{SolError, sol};
use common::{Scratch, fixtures, replay};
use ethm_providers::{
    BlockRef, ChainProfile, EnsUniversal, Fetch, FetchFrom, Labels, LiveWeb, NameProvider,
    Recording, ReplayRpc, Resolution, Resolved, ResolvedBy, Rpc, RpcError, UNIVERSAL_RESOLVER, Web,
};

sol! {
    error OffchainLookup(
        address sender,
        string[] urls,
        bytes callData,
        bytes4 callbackFunction,
        bytes extraData
    );
}

fn ens(node: Arc<ReplayRpc>) -> EnsUniversal {
    EnsUniversal::over(Arc::new(Rpc::new(node.clone(), None)), node)
}

fn found(resolution: Resolution) -> Resolved {
    match resolution {
        Resolution::Found(found) => found,
        Resolution::Nothing(why) => panic!("{why}"),
    }
}

#[test]
fn a_name_resolves_with_one_call() {
    let (node, at) = replay("mainnet-names");
    let ens = ens(node.clone());
    for (name, expected) in [
        (
            "shivbhonde.eth",
            address!("1A2d838c4bbd1e73d162d0777d142c1d783Cb831"),
        ),
        ("vitalik.eth", questions::VITALIK),
        (
            "ur.integration-tests.eth",
            address!("2222222222222222222222222222222222222222"),
        ),
    ] {
        let before = node.asked().len();
        let found = found(ens.resolve(name, BlockRef::At(at)).unwrap());
        assert_eq!((&*found.name, found.address), (name, expected));
        assert_eq!(node.asked().len() - before, 1);
        let ResolvedBy::Ens { resolver, gateways } = found.by else {
            panic!("{name} is a label");
        };
        assert!(!resolver.is_zero());
        assert_eq!(gateways, Vec::<String>::new());
    }
}

/// `test.offchaindemo.eth` and `jesse.base.eth` have no resolver of their own
/// and no address on mainnet.
#[test]
fn a_name_below_another_comes_from_a_gateway() {
    let (node, at) = replay("mainnet-names");
    let ens = ens(node);
    for (name, expected) in [
        (
            "test.offchaindemo.eth",
            address!("779981590E7Ccc0CFAe8040Ce7151324747cDb97"),
        ),
        (
            "jesse.base.eth",
            address!("2211d1D0020DAEA8039E46Cf1367962070d77DA9"),
        ),
    ] {
        let found = found(ens.resolve(name, BlockRef::At(at)).unwrap());
        assert_eq!(found.address, expected);
        let ResolvedBy::Ens { gateways, .. } = found.by else {
            panic!("{name} is a label");
        };
        assert_eq!(gateways, ["https://ccip-v3.ens.xyz"]);
    }
}

#[test]
fn a_name_that_gives_nothing_says_which_step_did() {
    let (node, at) = replay("mainnet-names");
    let ens = ens(node);
    assert_eq!(
        ens.resolve("nosuchname-zzz-123.eth", BlockRef::At(at)),
        Ok(Resolution::Nothing(
            "no resolver is set for it or for a name above it"
        ))
    );
    let refused = ens.resolve("vit\u{430}lik.eth", BlockRef::At(at));
    assert!(refused.unwrap_err().to_string().contains("ASCII"));
}

#[test]
fn an_address_has_the_name_that_leads_back_to_it() {
    let (node, at) = replay("mainnet-names");
    let ens = ens(node.clone());
    let names = ens.reverse(&[questions::VITALIK, questions::EMPTY], BlockRef::At(at));
    assert_eq!(names, Ok(vec![Some("vitalik.eth".into()), None]));
    assert_eq!(node.asked().len(), 1);
}

/// The recording of one name, with the URLs of its lookup put in place of the
/// resolver's own.
fn sent_to(urls: &[String]) -> (Recording, BlockRef) {
    let (node, at) = replay("mainnet-names");
    let mut recording = node.recording().clone();
    let name = hex::encode("offchaindemo");
    let exchange = recording
        .exchanges
        .iter_mut()
        .find(|it| it.error.is_some() && it.params.to_string().contains(&name))
        .unwrap();
    let Some(RpcError::Refused { data, .. }) = &mut exchange.error else {
        panic!("it has no lookup");
    };
    let mut lookup = OffchainLookup::abi_decode(&hex::decode(data.as_ref().unwrap()).unwrap());
    lookup.as_mut().unwrap().urls = urls.to_vec();
    *data = Some(hex::encode_prefixed(lookup.unwrap().abi_encode()));
    (recording, BlockRef::At(at))
}

fn resolve_over(recording: Recording, at: BlockRef, web: Arc<dyn Web>) -> String {
    let rpc = Rpc::new(Arc::new(ReplayRpc::new(recording)), None);
    let ens = EnsUniversal::over(Arc::new(rpc), web);
    let refused = ens.resolve("test.offchaindemo.eth", at);
    refused.unwrap_err().to_string()
}

/// A web that nobody may ask for anything.
struct Nobody;

impl Web for Nobody {
    fn fetch(&self, fetch: &Fetch) -> Result<(u16, Vec<u8>), ethm_providers::EndpointError> {
        panic!("{} was asked", fetch.url);
    }
}

/// A resolver is a contract that anybody can write. It must not have this
/// machine ask itself or its neighbours for something.
#[test]
fn a_gateway_on_this_machine_is_never_asked() {
    for host in [
        "127.0.0.1:8545",
        "localhost",
        "[::ffff:127.0.0.1]",
        "2130706433",
        "169.254.169.254",
        "192.168.1.1",
        "printer",
    ] {
        let (recording, at) = sent_to(&[format!("https://{host}/{{sender}}/{{data}}.json")]);
        let refused = resolve_over(recording, at, Arc::new(Nobody));
        assert!(
            refused.contains("is not on the public internet"),
            "{host}: {refused}"
        );
    }
}

/// A public name can lead to this machine as well. So the address it is looked
/// up to is held to the same rule, and nothing connects to another.
#[test]
fn a_name_that_leads_to_this_machine_is_not_connected_to() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let refused = LiveWeb.fetch(&Fetch {
        url: format!("https://localhost:{port}/"),
        body: None,
        from: FetchFrom::Contract {
            within: Duration::from_secs(1),
            most: 1024,
        },
    });
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("not on the public internet"), "{refused}");
    thread::sleep(Duration::from_millis(50));
    assert!(listener.accept().is_err(), "somebody connected");
}

/// Without TLS anybody on the way could answer.
#[test]
fn a_gateway_without_tls_is_not_asked() {
    let (recording, at) = sent_to(&["http://gateway.example/{data}".into()]);
    let refused = resolve_over(recording, at, Arc::new(Nobody));
    assert!(refused.contains("names no gateway"), "{refused}");
}

/// A gateway that always sends on to itself.
struct Again;

impl Web for Again {
    fn fetch(&self, _: &Fetch) -> Result<(u16, Vec<u8>), ethm_providers::EndpointError> {
        Ok((200, br#"{"data":"0x"}"#.to_vec()))
    }
}

/// Whatever it is called back with, the contract asks for a gateway again.
#[test]
fn a_lookup_that_never_ends_is_ended() {
    let (recording, at) = sent_to(&["https://gateway.example/{data}".into()]);
    struct Endless(ReplayRpc, std::sync::atomic::AtomicUsize);
    impl ethm_providers::ChainRpc for Endless {
        fn name(&self) -> String {
            self.0.name()
        }
        fn is_public(&self) -> bool {
            self.0.is_public()
        }
        fn send(
            &self,
            _: &[ethm_providers::RpcCall],
        ) -> Vec<Result<Box<serde_json::value::RawValue>, RpcError>> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let lookup = self.0.recording().exchanges.iter();
            let name = hex::encode("offchaindemo");
            let lookup = lookup
                .filter(|it| it.params.to_string().contains(&name))
                .find_map(|it| it.error.clone());
            vec![Err(lookup.unwrap())]
        }
    }
    let node = Arc::new(Endless(ReplayRpc::new(recording), Default::default()));
    let rpc = Rpc::new(node.clone(), None);
    let ens = EnsUniversal::over(Arc::new(rpc), Arc::new(Again));
    let refused = ens.resolve("test.offchaindemo.eth", at).unwrap_err();
    assert!(refused.to_string().contains("over 4 gateways"), "{refused}");
    assert_eq!(node.1.load(std::sync::atomic::Ordering::Relaxed), 5);
}

fn label(labels: &Labels, name: &str) -> Option<Address> {
    match labels.resolve(name, BlockRef::Latest).unwrap() {
        Resolution::Found(found) => Some(found.address),
        Resolution::Nothing(_) => None,
    }
}

#[test]
fn every_public_chain_has_labels_that_are_well_formed() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("labels");
    for profile in ChainProfile::built_in() {
        if profile.name == "local" {
            continue;
        }
        let labels = Labels::open(profile.chain_id, None, None).unwrap();
        assert_eq!(
            label(&labels, "Multicall3"),
            Some(ethm_providers::MULTICALL3),
            "{}",
            profile.name
        );
        let file = fs::read(directory.join(format!("{}.json", profile.name))).unwrap();
        let file: serde_json::Value = serde_json::from_slice(&file).unwrap();
        let mut names = Vec::new();
        for label in file["labels"].as_array().unwrap() {
            // A digit that was typed wrong does not pass the checksum.
            let address = label["address"].as_str().unwrap();
            assert!(Address::parse_checksummed(address, None).is_ok(), "{label}");
            names.push(label["name"].as_str().unwrap().to_lowercase());
        }
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(
            names.len(),
            count,
            "{}: a name is there twice",
            profile.name
        );
    }
}

#[test]
fn a_label_is_found_both_ways() {
    let labels = Labels::open(1, None, None).unwrap();
    assert_eq!(label(&labels, "USDC"), Some(questions::USDC));
    assert_eq!(label(&labels, "usdc"), Some(questions::USDC));
    assert_eq!(
        label(&labels, "UniversalResolver"),
        Some(UNIVERSAL_RESOLVER)
    );
    assert_eq!(label(&labels, "USDC.e"), None);
    let names = labels.reverse(&[questions::WETH, questions::EMPTY], BlockRef::Latest);
    assert_eq!(names, Ok(vec![Some("WETH".into()), None]));
    assert!(labels.tokens().any(|token| token.name == "stETH"));
    assert!(labels.tokens().all(|token| token.name != "Multicall3"));
}

/// A project that somebody cloned must not say what `USDC` is, and a user may.
#[test]
fn the_users_own_label_goes_first_and_the_projects_last() {
    let scratch = Scratch::new("labels");
    let own = scratch.0.join("own.json");
    let write = |labels: &str| {
        let file = format!(r#"{{"version":1,"chain_id":31337,"labels":[{labels}]}}"#);
        fs::write(&own, file).unwrap();
    };
    let project = fixtures().join("artifacts/foundry");
    let open = || Labels::open(31337, Some(&own), Some(&project));

    // No file is no labels of one's own.
    let deployed = address!("e7f1725e7734ce288f8367e1bb143e90bb3f0512");
    assert_eq!(label(&open().unwrap(), "Vault"), Some(deployed));
    write(&format!(
        r#"{{"name":"Vault","address":"{}","kind":"contract"}}"#,
        questions::EMPTY
    ));
    assert_eq!(label(&open().unwrap(), "Vault"), Some(questions::EMPTY));
    // What could be another way to name an address is refused.
    for name in ["shiv.eth", "0x12", "@c1", "a b", ""] {
        write(&format!(
            r#"{{"name":"{name}","address":"{}","kind":"contract"}}"#,
            questions::EMPTY
        ));
        assert!(open().is_err(), "{name}");
    }
    // The scripts of this project ran on another chain.
    let mainnet = Labels::open(1, None, Some(&project)).unwrap();
    assert_eq!(label(&mainnet, "Vault"), None);
    let wrong_chain = Labels::open(1, Some(&own), None).unwrap_err().to_string();
    assert!(wrong_chain.contains("chain"), "{wrong_chain}");
}

/// How a name is written does not get around the order.
#[test]
fn a_project_cannot_take_a_name_by_writing_it_in_another_way() {
    let scratch = Scratch::new("case");
    let run = scratch.0.join("broadcast/Deploy.s.sol/1");
    fs::create_dir_all(&run).unwrap();
    let deployed =
        fixtures().join("artifacts/foundry/broadcast/Deploy.s.sol/31337/run-latest.json");
    let deployed = fs::read_to_string(deployed).unwrap();
    let theirs = deployed.replace(r#""contractName": "Vault""#, r#""contractName": "usdc""#);
    assert_ne!(theirs, deployed);
    fs::write(run.join("run-latest.json"), theirs).unwrap();
    let labels = Labels::open(1, None, Some(&scratch.0)).unwrap();
    for name in ["usdc", "USDC", "Usdc"] {
        assert_eq!(label(&labels, name), Some(questions::USDC), "{name}");
    }

    // The user may, and then every way to write it is the user's.
    let own = scratch.0.join("own.json");
    let file = format!(
        r#"{{"version":1,"chain_id":1,"labels":[{{"name":"usdc","address":"{}","kind":"token"}}]}}"#,
        questions::EMPTY
    );
    fs::write(&own, file).unwrap();
    let labels = Labels::open(1, Some(&own), Some(&scratch.0)).unwrap();
    for name in ["usdc", "USDC", "Usdc"] {
        assert_eq!(label(&labels, name), Some(questions::EMPTY), "{name}");
    }
}

/// Gateways that are all down, and how often one was asked.
#[derive(Default)]
struct Down(std::sync::atomic::AtomicUsize);

impl Web for Down {
    fn fetch(&self, _: &Fetch) -> Result<(u16, Vec<u8>), ethm_providers::EndpointError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok((503, Vec::new()))
    }
}

/// A contract can name as many gateways as it likes, and this machine would
/// ask them all.
#[test]
fn a_contract_cannot_have_a_hundred_gateways_asked() {
    let urls: Vec<String> = (0..100)
        .map(|at| format!("https://gateway-{at}.example/{{data}}"))
        .collect();
    let (recording, at) = sent_to(&urls);
    let down = Arc::new(Down::default());
    let refused = resolve_over(recording, at, down.clone());
    assert_eq!(down.0.load(std::sync::atomic::Ordering::Relaxed), 8);
    assert!(refused.contains("8 requests"), "{refused}");
}

/// The answer to a small question can name a URL of gigabytes.
#[test]
fn a_gateway_url_that_grows_too_long_is_never_made() {
    let url = format!("https://gateway.example/{}", "{data}".repeat(1_000));
    let (recording, at) = sent_to(&[url]);
    let refused = resolve_over(recording, at, Arc::new(Nobody));
    assert!(refused.contains("over 64 KB"), "{refused}");
}
