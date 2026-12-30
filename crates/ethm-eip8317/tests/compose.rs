//! Joining Layout Parts into the layout of one account.

mod common;

use alloy_primitives::{B256, U256, keccak256};
use common::{example, parse, slot, solidity};
use ethm_eip8317::{Clash, EntryPath, Layout, LayoutPart, PartRole};
use serde_json::json;

fn parts<'a>(proxy: &'a Layout, implementation: &'a Layout) -> [LayoutPart<'a>; 2] {
    [
        LayoutPart {
            layout: proxy,
            role: PartRole::Proxy,
        },
        LayoutPart {
            layout: implementation,
            role: PartRole::Implementation,
        },
    ]
}

#[test]
fn a_proxy_and_its_implementation_join_into_one_layout() {
    let proxy = Layout::parse(&example("example-erc1967-proxy.json")).unwrap();
    let token = Layout::parse(&example("example-erc20.json")).unwrap();
    let joined = Layout::compose(&parts(&proxy, &token)).unwrap();

    // The proxy's own slot, as ERC-1967 prints it.
    let implementation = joined
        .slot_of(&EntryPath::named("implementation"))
        .unwrap()
        .eval();
    assert_eq!(
        implementation,
        slot("0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc")
    );
    assert_eq!(
        joined.locate(implementation, None).hits[0].layout,
        proxy.id()
    );

    // The implementation's slots, read through the same layout.
    let supply = joined.locate(U256::ZERO, None);
    assert_eq!(supply.hits[0].entry, "_totalSupply");
    assert_eq!(supply.hits[0].layout, token.id());
}

#[test]
fn the_joined_id_commits_to_the_parts_in_order() {
    let proxy = Layout::parse(&example("example-erc1967-proxy.json")).unwrap();
    let token = Layout::parse(&example("example-erc20.json")).unwrap();
    let joined = Layout::compose(&parts(&proxy, &token)).unwrap();

    let mut ids = proxy.id().0.to_vec();
    ids.extend_from_slice(token.id().0.as_slice());
    assert_eq!(joined.id().0, keccak256(&ids));
    assert_ne!(
        Layout::compose(&parts(&token, &proxy)).unwrap().id(),
        joined.id()
    );
}

#[test]
fn the_joined_layout_applies_where_its_first_part_does() {
    let proxy = Layout::parse(&example("example-erc1967-proxy.json")).unwrap();
    let token = Layout::parse(&example("example-erc20.json")).unwrap();
    let joined = Layout::compose(&parts(&proxy, &token)).unwrap();
    let account = alloy_primitives::Address::repeat_byte(7);
    let proxy_code = B256::with_last_byte(3);
    let token_code = B256::with_last_byte(1);

    assert!(joined.applies(1, account, Some(proxy_code), None));
    assert!(!joined.applies(1, account, Some(token_code), None));
}

#[test]
fn parts_that_describe_one_slot_differently_clash() {
    let first = parse(&solidity(
        json!([{ "label": "owner", "slot": "0", "type": "t_address" }]),
        json!({}),
    ));
    let second = parse(&solidity(
        json!([{ "label": "total", "slot": "0", "type": "t_uint256" }]),
        json!({}),
    ));

    assert_eq!(
        Layout::compose(&parts(&first, &second)).unwrap_err(),
        Clash {
            slot: U256::ZERO,
            first: "owner".into(),
            second: "total".into()
        }
    );
}

#[test]
fn parts_may_share_a_slot_when_their_bytes_stay_apart() {
    let first = parse(&solidity(
        json!([{ "label": "owner", "slot": "0", "type": "t_address" }]),
        json!({}),
    ));
    let second = parse(&solidity(
        json!([{ "label": "paused", "slot": "0", "offset": 20, "type": "t_bool" }]),
        json!({}),
    ));
    let joined = Layout::compose(&parts(&first, &second)).unwrap();

    let names: Vec<String> = joined
        .locate(U256::ZERO, None)
        .hits
        .iter()
        .map(|hit| hit.name())
        .collect();
    assert_eq!(names, ["owner", "paused"]);
}

#[test]
fn a_scalar_both_parts_state_the_same_way_is_kept_once() {
    let first = parse(&solidity(
        json!([{ "label": "owner", "slot": "0", "type": "t_address" }]),
        json!({}),
    ));
    let second = parse(&solidity(
        json!([{ "label": "_owner", "slot": "0", "type": "t_address" }, { "label": "total", "slot": "1", "type": "t_uint256" }]),
        json!({}),
    ));
    let joined = Layout::compose(&parts(&first, &second)).unwrap();

    let hits = joined.locate(U256::ZERO, None).hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entry, "owner");
    // So no write to the slot has a bit explained twice.
    let decoded = joined.decode(
        &joined.locate(U256::ZERO, None),
        U256::from(5),
        Some(U256::ZERO),
    );
    assert_eq!(decoded.double_explained, U256::ZERO);
}
