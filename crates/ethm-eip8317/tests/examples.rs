//! The example files of EIP-8317 are valid, and their slots are where the
//! ERCs they cite put them.

mod common;

use alloy_primitives::{Address, B256, address, b256};
use common::{example, slot};
use ethm_eip8317::{EntryPath, Erc1967Role, Layout, Root, SlotPath};
use serde_json::Value;

const EXAMPLES: [&str; 6] = [
    "example-erc20.json",
    "example-eip7702-namespaced.json",
    "example-erc8042-diamond.json",
    "example-erc1967-proxy.json",
    "example-uniswap-v2-pair.json",
    "example-usdc-v2-2.json",
];

const USDC: Address = address!("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48");

#[test]
fn every_example_of_the_eip_is_valid() {
    for name in EXAMPLES {
        Layout::parse(&example(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}

/// Expected ids: `cast keccak` of the file dumped by Python with sorted keys
/// and no whitespace, which is RFC 8785 for a file without floats.
#[test]
fn the_layout_id_is_keccak256_of_the_canonical_json() {
    let id = |name: &str| Layout::parse(&example(name)).unwrap().id().0;
    assert_eq!(
        id("example-erc1967-proxy.json"),
        b256!("f2afb0d9ac9cf1250addca058f3f46ece6eb276f611d38c5fc1edd5fed482537")
    );
    assert_eq!(
        id("example-usdc-v2-2.json"),
        b256!("95c785cc10aa65981786f293cda0b9d734cf1fde4316cc40b3a74c796b6fe423")
    );
}

#[test]
fn whitespace_and_key_order_do_not_change_the_id_and_content_does() {
    let bytes = example("example-usdc-v2-2.json");
    let original = Layout::parse(&bytes).unwrap().id();

    // serde_json's map is sorted, so this both reorders and reformats.
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    let reformatted = serde_json::to_vec_pretty(&value).unwrap();
    assert_ne!(reformatted, bytes);
    assert_eq!(Layout::parse(&reformatted).unwrap().id(), original);

    value["storage"][2]["label"] = "owner".into();
    let renamed = Layout::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert_ne!(renamed.id(), original);
}

/// The slots ERC-1967 prints in its own text.
#[test]
fn erc1967_roles_give_the_slots_of_erc1967() {
    let layout = Layout::parse(&example("example-erc1967-proxy.json")).unwrap();
    let at = |name: &str| layout.slot_of(&EntryPath::named(name)).unwrap();

    assert_eq!(
        at("implementation"),
        SlotPath::at(Root::Erc1967(Erc1967Role::Implementation))
    );
    assert_eq!(
        at("implementation").eval(),
        slot("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc")
    );
    assert_eq!(
        at("admin").eval(),
        slot("0xb53127684a568b3173ae13b9f8a6016e243e63b6e8ee1178d6a717850b5d6103")
    );
    assert_eq!(
        Root::Erc1967(Erc1967Role::Beacon).eval(),
        slot("0xa3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6cb3582b35133d50")
    );
}

/// `example.main` is the worked example of ERC-7201. The other slot is
/// `cast index-erc7201` of the example file's namespace.
#[test]
fn erc7201_namespaces_give_the_slots_of_erc7201() {
    assert_eq!(
        Root::Erc7201("example.main".into()).eval(),
        slot("0x183a6125c38840424c4a85fa12bab2ab606c4b6d0e7cc73c0c06ba5300eab500")
    );

    let layout = Layout::parse(&example("example-eip7702-namespaced.json")).unwrap();
    let base = slot("0xf85256a9d7b0e69eb5de612211cd9bb706b46fbcb44b70025864c5fa47c68100");
    let member = |name: &str| layout.slot_of(&EntryPath::named(name)).unwrap().eval();
    assert_eq!(member("spendingLimit.dailyLimit"), base);
    assert_eq!(member("spendingLimit.spentToday"), base + slot("0x1"));
    assert_eq!(member("spendingLimit.status"), base + slot("0x2"));
}

/// `cast keccak` of the namespace strings.
#[test]
fn keccak256_namespaces_hash_the_string() {
    let usdc = Layout::parse(&example("example-usdc-v2-2.json")).unwrap();
    assert_eq!(
        usdc.slot_of(&EntryPath::named("implementation"))
            .unwrap()
            .eval(),
        slot("0x7050c9e0f4ca769c69bd3a8ef740bc37934f8e2c036e5a723fd8ee048ed3f8c3")
    );
    assert_eq!(
        usdc.slot_of(&EntryPath::named("admin")).unwrap().eval(),
        slot("0x10d6a54a4754c8869d6886b5f5d7fbfa5b4522237ea5c60d11bc4e7a1ff9390b")
    );

    let diamond = Layout::parse(&example("example-erc8042-diamond.json")).unwrap();
    assert_eq!(
        diamond
            .slot_of(&EntryPath::named("diamondStorage.facetAddress"))
            .unwrap()
            .eval(),
        slot("0x5de5110c7d4a1a1c20c5e9230135b699a0526af1b39e3d9a8e92dfd31cfe4d30")
    );
}

#[test]
fn a_deployments_context_matches_that_address_on_that_chain_only() {
    let usdc = Layout::parse(&example("example-usdc-v2-2.json")).unwrap();
    let other = address!("dAC17F958D2ee523a2206206994597C13D831ec7");

    assert!(usdc.applies(1, USDC, None, None));
    assert!(!usdc.applies(11155111, USDC, None, None));
    assert!(!usdc.applies(1, other, None, None));
}

#[test]
fn a_code_hash_context_matches_any_account_with_that_code_on_any_chain() {
    let pair = Layout::parse(&example("example-uniswap-v2-pair.json")).unwrap();
    let hash = b256!("5b83bdbcc56b2e630f2807bbadd2b0c21619108066b92a58de081261089e9ce5");

    assert!(pair.applies(1, USDC, Some(hash), None));
    assert!(pair.applies(8453, Address::ZERO, Some(hash), None));
    assert!(!pair.applies(1, USDC, Some(B256::repeat_byte(1)), None));
    // An unknown code hash never satisfies a binding that asks for one.
    assert!(!pair.applies(1, USDC, None, None));
}
