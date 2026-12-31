//! The recipes that come with this build. Each file says what it is for and
//! where its derivation can be read.

/// Embeds `rules/recipes/<name>.json`.
macro_rules! built_in {
    ($($name:literal,)*) => {
        /// The name of every recipe of this build with its file.
        pub(crate) const BUILT_IN: &[(&str, &[u8])] = &[
            $(($name, include_bytes!(concat!("../rules/recipes/", $name, ".json"))),)*
        ];
    };
}

built_in![
    "aave-power-snapshots",
    "across-fills",
    "angstrom-rewards",
    "aztec-rollup",
    "bitmap-nonces",
    "ekubo-pools",
    "erc20-hidden-spender",
    "erc7201-namespaces",
    "erc7821-nonces",
    "fields-of-one-log",
    "jit-settler",
    "keystone-forwarder",
    "layerzero-endpoint-received",
    "layerzero-endpoint-sent",
    "layerzero-uln",
    "olo-book",
    "permit2",
    "session-modules",
    "solady-erc20",
    "solady-erc20-spent",
    "ssv-network",
    "staked-v3-positions",
    "time-buckets",
    "traced-namespaces",
    "two-level-mappings",
    "uma-votes",
    "uniswap-v3-crossed-ticks",
    "uniswap-v3-positions",
    "uniswap-v4-crossed-ticks",
    "uniswap-v4-positions",
    "uniswap-v4-protocol-fees",
    "upgradeable-gaps",
];

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, fs};

    use ethm_core::{Recipe, Recipes};

    use super::*;

    #[test]
    fn every_recipe_file_is_built_in_and_is_sound() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/recipes");
        let files: BTreeSet<String> = fs::read_dir(dir)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        let named = |(name, _): &(&str, _)| format!("{name}.json");
        assert_eq!(files, BUILT_IN.iter().map(named).collect());
        let read = |(name, file): &(&str, &[u8])| {
            let recipe = Recipe::parse(file).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(recipe.name(), *name);
            recipe
        };
        Recipes::new(BUILT_IN.iter().map(read).collect()).unwrap();
    }
}
