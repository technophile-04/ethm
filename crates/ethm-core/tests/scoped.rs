//! A search for a few accounts says of them what the search for the whole
//! block says, byte for byte, and it may stop long before.

mod common;

use alloy_primitives::{Address, Bytes, keccak256};
use common::{
    BONDING_CURVE, HOODI_GETH, MAINNET_RETH, SEPOLIA_GETH, TEST_DOLLAR, USDC, block, layouts,
};
use ethm_core::{
    AccountFacts, FactStream, HintSet, KeyHint, NeedSet, Prestate, prepare, prepare_for,
};

/// The bonding curve with one entry at the wrong bytes.
const SHIFTED: &str = "mutants/layouts/sepolia-bonding-curve-shifted-offset.json";

/// Made up prior values for all that is needed.
fn made_up(needs: &NeedSet) -> Prestate {
    let mut prestate = Prestate::empty();
    for (account, slot) in &needs.slots {
        let mixed = keccak256([account.as_slice(), &slot.to_be_bytes::<32>()].concat());
        prestate = prestate.with_slot(*account, *slot, mixed.into());
    }
    for account in &needs.codes {
        let code = [&[0x7f][..], keccak256(account).as_slice()].concat();
        prestate = prestate.with_code(*account, Bytes::from(code));
    }
    prestate
}

/// What a whole stream says of some accounts.
fn part(stream: &FactStream, accounts: &[Address]) -> AccountFacts {
    let holds = |account: &Address| accounts.contains(account);
    let of = |facts: &FactStream| {
        let facts = facts.facts.iter().filter(|fact| holds(&fact.account));
        facts.cloned().collect()
    };
    let checks = stream.header.checks.iter();
    AccountFacts {
        facts: of(stream),
        contradictions: stream.contradictions.clone(),
        checks: checks
            .filter(|check| holds(&check.account))
            .cloned()
            .collect(),
    }
}

/// Holds the search for one account, for a third of the block and for nobody
/// against the whole stream, and returns how much was shown wrong.
fn compare(name: &str, files: &[&str]) -> usize {
    let input = block(name).input();
    let layouts = layouts(files, &input);
    let accounts: Vec<Address> = input
        .change_list()
        .accounts()
        .iter()
        .map(|account| account.address)
        .collect();
    let few: Vec<Address> = input
        .change_list()
        .accounts()
        .iter()
        .filter(|account| {
            layouts.at(account.address, u32::MAX).is_some() || account.storage_changes.len() > 2
        })
        .map(|account| account.address)
        .collect();
    // A hint can place a write, so it can end a search too.
    let bare = prepare(&input, &layouts, &HintSet::default()).decode(&Prestate::empty());
    let hints = bare.facts.iter().filter_map(|fact| fact.storage());
    let hints = hints
        .filter_map(|storage| KeyHint::new(storage.slot, storage.path.clone()?).ok())
        .step_by(3)
        .collect();
    let mut contradicted = 0;
    for hints in [HintSet::default(), HintSet::new(hints)] {
        let whole = prepare(&input, &layouts, &hints);
        let needs = whole.needs();
        let prestates = [Prestate::empty(), made_up(&needs)];
        let streams = prestates.each_ref().map(|known| whole.decode(known));
        contradicted += streams[1].contradictions.len();

        let alone = few.chunks(1).step_by(few.len().div_ceil(8));
        let together = accounts.chunks(accounts.len().div_ceil(3));
        let nobody = [Address::repeat_byte(0xee)];
        for asked in alone.chain(together).chain([&[][..], &nobody]) {
            let scoped = prepare_for(&input, &layouts, &hints, asked);
            let mut expected = needs.clone();
            expected
                .slots
                .retain(|(account, _)| asked.contains(account));
            expected.codes.retain(|account| asked.contains(account));
            assert_eq!(scoped.needs(), expected, "{name} {files:?} {asked:?}");
            for (known, stream) in prestates.iter().zip(&streams) {
                let (said, expected) = (scoped.decode(known), part(stream, asked));
                assert_eq!(said, expected, "{name} {files:?} {asked:?}");
                let bytes = |said: &AccountFacts| -> Vec<Vec<u8>> {
                    said.facts.iter().map(|fact| fact.encode()).collect()
                };
                assert_eq!(bytes(&said), bytes(&expected));
            }
        }
    }
    contradicted
}

#[test]
fn some_accounts_read_as_they_do_in_the_whole_stream() {
    let cases = [
        (HOODI_GETH, &[][..]),
        (SEPOLIA_GETH, &[]),
        (MAINNET_RETH, &[]),
        (SEPOLIA_GETH, &[BONDING_CURVE, TEST_DOLLAR]),
        (SEPOLIA_GETH, &[SHIFTED]),
        (MAINNET_RETH, &[USDC]),
    ];
    let contradicted: usize = std::thread::scope(|scope| {
        cases
            .map(|(name, files)| scope.spawn(move || compare(name, files)))
            .into_iter()
            .map(|case| case.join().unwrap())
            .sum()
    });
    assert!(contradicted > 0, "no layout was ever shown wrong");
}
