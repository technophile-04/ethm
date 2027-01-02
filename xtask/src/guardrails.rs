//! Rules a compiler cannot see: which crate may depend on which, how large
//! `AGENTS.md` may grow, and that every stored mutant is still caught.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    process::Command,
};

use serde_json::Value;

use crate::{Result, root};

/// The layered crates, top to bottom. A crate may depend only on crates
/// listed after it.
const LAYERS: [&str; 9] = [
    "ethm-cli",
    "ethm-daemon",
    "ethm-query",
    "ethm-registry",
    "ethm-views",
    "ethm-state",
    TOLD,
    "ethm-core",
    "ethm-eip8317",
];

/// The crate of what somebody else said. It stands above the kernel and may
/// still link none of it: what is told then has no way to become a checked
/// input, whatever its code does.
const TOLD: &str = "ethm-providers";

/// The crates that check, decode and choose layouts.
const KERNEL: [&str; 3] = ["ethm-registry", "ethm-core", "ethm-eip8317"];

/// Crates that stay pure: no async runtime, no EVM and no network client in
/// anything they link.
const PURE: [&str; 3] = ["ethm-core", "ethm-eip8317", "ethm-wasm"];

/// What `ethm-wasm` binds.
const WASM_BINDS: [&str; 2] = ["ethm-core", "ethm-eip8317"];

/// Other decoders are design references and never dependencies.
const REFERENCE_ONLY: [&str; 3] = ["balq", "skim", "evm-storage"];

/// What only the jobs of `ethm-registry` need. The binary that reads a chain
/// links none of it.
const JOBS_ONLY: [&str; 1] = ["parquet"];

const AGENTS_MD_LIMIT: usize = 8 * 1024;

pub(crate) fn run() -> Result {
    // With all features, so that a crate behind one is in the graph and what
    // it links is seen too.
    let metadata = cargo(&[
        "metadata",
        "--format-version",
        "1",
        "--locked",
        "--all-features",
    ])?;
    let mut violations = layer_violations(&serde_json::from_str(&metadata)?);

    for krate in PURE {
        violations.extend(purity_violations(krate, &tree(krate)?));
    }
    violations.extend(job_violations(&tree("ethm-cli")?));

    let agents_md = fs::metadata(root().join("AGENTS.md"))?.len() as usize;
    violations.extend(agents_md_violation(agents_md));

    if violations.is_empty() {
        println!("dependency rules hold");
        println!("AGENTS.md is {agents_md} of {AGENTS_MD_LIMIT} bytes");
    }

    // Stored mutants: changed bytes for `ethm-core`, a header without its
    // commitment and a snapshot with a wrong root for the registry's jobs, and
    // changed fixtures, layouts, stale examples and a raised text cap for the
    // `ethm` binary,
    // whose tests also hold the text snapshots, the examples and the token
    // budget. The raised cap is the mutant of the budget itself: its answers
    // must fail the check that the stored snapshots pass.
    let mutants = stored(&root().join("fixtures/mutants"))?;
    if mutants == 0 {
        violations.push("fixtures/mutants holds no stored mutant".into());
    }
    for (package, test) in [
        ("ethm-core", "mutants"),
        ("ethm-cli", "diff"),
        ("ethm-cli", "chain"),
        ("ethm-cli", "skills"),
        ("ethm-cli", "mcp"),
        ("ethm-cli", "fork"),
        ("ethm-cli", "told"),
        ("ethm-cli", "dev_loop"),
        ("ethm-cli", "logs"),
        ("ethm-daemon", "sessions"),
        ("ethm-query", "call"),
        ("ethm-query", "show"),
        ("ethm-query", "logs"),
        ("ethm-query", "proven"),
        ("ethm-query", "since"),
        ("ethm-query", "source"),
        ("ethm-providers", "archives"),
        ("ethm-providers", "history"),
        ("ethm-views", "follow"),
        ("ethm-views", "getters"),
        ("ethm-registry", "fork"),
        ("ethm-registry", "jobs"),
    ] {
        let passed = Command::new(env!("CARGO"))
            .args([
                "test",
                "--quiet",
                "--locked",
                "--package",
                package,
                "--test",
                test,
            ])
            .current_dir(root())
            .status()?
            .success();
        if !passed {
            violations.push(format!(
                "{package} --test {test}: a stored mutant was not caught, the text left its budget, or an example is stale"
            ));
        }
    }
    // Mutants of the source come last: each needs its test to pass first.
    violations.extend(crate::mutants::uncaught()?);
    if violations.is_empty() {
        println!(
            "{mutants} stored mutants are caught, every example is what the binary prints, and the default text is inside its token budget"
        );
    }

    if violations.is_empty() {
        return Ok(());
    }
    for violation in &violations {
        eprintln!("violation: {violation}");
    }
    Err("guardrails failed".into())
}

/// The stored mutants under `dir`: every file but an evidence envelope,
/// which belongs to the layout beside it.
fn stored(dir: &std::path::Path) -> Result<usize> {
    let mut count = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            count += stored(&path)?;
        } else if !path.to_string_lossy().ends_with(".envelope.json") {
            count += 1;
        }
    }
    Ok(count)
}

/// What a crate links, as `cargo tree` prints it. It resolves features for
/// this crate alone. `cargo metadata` resolves them for the whole workspace,
/// where another member's features would show up under it.
fn tree(krate: &str) -> Result<String> {
    cargo(&[
        "tree",
        "--locked",
        "--package",
        krate,
        "--edges",
        "normal",
        "--prefix",
        "none",
        "--target",
        "all",
    ])
}

fn cargo(args: &[&str]) -> Result<String> {
    let ran = Command::new(env!("CARGO"))
        .args(args)
        .current_dir(root())
        .output()?;
    if ran.status.success() {
        Ok(String::from_utf8(ran.stdout)?)
    } else {
        Err(String::from_utf8_lossy(&ran.stderr).into())
    }
}

fn agents_md_violation(bytes: usize) -> Option<String> {
    (bytes > AGENTS_MD_LIMIT)
        .then(|| format!("AGENTS.md is {bytes} bytes, the limit is {AGENTS_MD_LIMIT}"))
}

/// Checks the layer rule against `cargo metadata` output. Every kind of
/// dependency counts, so a test helper cannot reach upward either, and so does
/// one behind a feature that is off.
fn layer_violations(metadata: &Value) -> Vec<String> {
    let names: BTreeMap<&str, &str> = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|package| Some((package["id"].as_str()?, package["name"].as_str()?)))
        .collect();

    let mut deps: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for node in metadata["resolve"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(from) = node["id"].as_str().and_then(|id| names.get(id)) else {
            continue;
        };
        for dep in node["deps"].as_array().into_iter().flatten() {
            if let Some(to) = dep["pkg"].as_str().and_then(|id| names.get(id)) {
                deps.entry(from).or_default().insert(to);
            }
        }
    }

    // Cargo resolves an optional dependency only when its feature is on.
    for package in metadata["packages"].as_array().into_iter().flatten() {
        let Some(from) = package["name"].as_str() else {
            continue;
        };
        for dep in package["dependencies"].as_array().into_iter().flatten() {
            deps.entry(from).or_default().extend(dep["name"].as_str());
        }
    }

    let mut violations = Vec::new();

    for (layer, krate) in LAYERS.iter().enumerate() {
        for dep in deps.get(krate).into_iter().flatten() {
            // `told_violations` has the stricter rule for these.
            if *krate == TOLD && KERNEL.contains(dep) {
                continue;
            }
            if dep.starts_with("ethm-") && !LAYERS[layer + 1..].contains(dep) {
                violations.push(format!("{krate} depends on {dep}, which is not below it"));
            }
        }
    }

    violations.extend(told_violations(&deps));

    for dep in deps.get("ethm-wasm").into_iter().flatten() {
        if dep.starts_with("ethm-") && !WASM_BINDS.contains(dep) {
            violations.push(format!(
                "ethm-wasm depends on {dep}, it binds only {WASM_BINDS:?}"
            ));
        }
    }

    for name in names.values().filter(|name| REFERENCE_ONLY.contains(name)) {
        violations.push(format!(
            "{name} is in the dependency graph, it is a reference only"
        ));
    }

    violations
}

/// Checks that no path leads from what is told to a kernel crate. A crate on
/// the way may be in no layer, so the whole graph below is walked.
fn told_violations(deps: &BTreeMap<&str, BTreeSet<&str>>) -> Vec<String> {
    let mut violations = Vec::new();
    let mut seen = BTreeSet::from([TOLD]);
    let mut open = vec![TOLD];
    while let Some(krate) = open.pop() {
        for dep in deps.get(krate).into_iter().flatten() {
            if KERNEL.contains(dep) {
                let link = if krate == TOLD {
                    format!("depends on {dep}")
                } else {
                    format!("links {dep} through {krate}")
                };
                violations.push(format!(
                    "{TOLD} {link}, and what is told must link no kernel crate"
                ));
            } else if seen.insert(dep) {
                open.push(dep);
            }
        }
    }
    violations
}

/// Checks everything a pure crate links, given as the output of
/// `cargo tree --prefix none`: one `name version` line per crate.
fn purity_violations(krate: &str, tree: &str) -> Vec<String> {
    linked(tree)
        .into_iter()
        .filter(|dep| breaks_purity(dep))
        .map(|dep| format!("{krate} links {dep}, which a pure crate must not"))
        .collect()
}

/// Checks that the binary a user reads a chain with has no job of a registry
/// in it.
fn job_violations(tree: &str) -> Vec<String> {
    linked(tree)
        .into_iter()
        .filter(|dep| JOBS_ONLY.contains(dep))
        .map(|dep| format!("ethm-cli links {dep}, which only the jobs of ethm-registry need"))
        .collect()
}

fn linked(tree: &str) -> BTreeSet<&str> {
    tree.lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect()
}

fn breaks_purity(krate: &str) -> bool {
    const EXACT: [&str; 10] = [
        "tokio",
        "mio",
        "socket2",
        "hyper",
        "h2",
        "reqwest",
        "ureq",
        "curl",
        "rustls",
        "native-tls",
    ];
    const FAMILIES: [&str; 4] = [
        "revm",
        "alloy-provider",
        "alloy-transport",
        "alloy-rpc-client",
    ];
    EXACT.contains(&krate)
        || FAMILIES.iter().any(|family| {
            krate
                .strip_prefix(family)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// `cargo metadata` output for a graph given as `(from, to)` edges.
    fn metadata(edges: &[(&str, &str)]) -> Value {
        let names: BTreeSet<&str> = edges.iter().flat_map(|(from, to)| [*from, *to]).collect();
        let packages: Vec<Value> = names
            .iter()
            .map(|name| json!({ "id": format!("id:{name}"), "name": name }))
            .collect();
        let nodes: Vec<Value> = names
            .iter()
            .map(|name| {
                let deps: Vec<Value> = edges
                    .iter()
                    .filter(|(from, _)| from == name)
                    .map(|(_, to)| json!({ "pkg": format!("id:{to}") }))
                    .collect();
                json!({ "id": format!("id:{name}"), "deps": deps })
            })
            .collect();
        json!({ "packages": packages, "resolve": { "nodes": nodes } })
    }

    /// Edges the layer rule allows, used as the base that every mutant changes.
    const SOUND: [(&str, &str); 13] = [
        ("ethm-cli", "ethm-daemon"),
        ("ethm-daemon", "ethm-query"),
        ("ethm-query", "ethm-providers"),
        ("ethm-query", "ethm-views"),
        ("ethm-daemon", "serde_json"),
        ("ethm-views", "revm"),
        ("ethm-views", "ethm-state"),
        ("ethm-state", "ethm-core"),
        ("ethm-state", "ethm-providers"),
        ("ethm-providers", "ureq"),
        ("ethm-core", "ethm-eip8317"),
        ("ethm-core", "alloy-primitives"),
        ("ethm-wasm", "ethm-core"),
    ];

    fn layer_violations_with(extra: &[(&str, &str)]) -> Vec<String> {
        layer_violations(&metadata(&[&SOUND[..], extra].concat()))
    }

    #[test]
    fn sound_layers_pass() {
        assert_eq!(layer_violations_with(&[]), Vec::<String>::new());
    }

    #[test]
    fn a_dependency_on_a_higher_layer_is_caught() {
        assert_eq!(
            layer_violations_with(&[("ethm-state", "ethm-views")]),
            ["ethm-state depends on ethm-views, which is not below it"]
        );
    }

    #[test]
    fn an_answer_asking_the_daemon_is_caught() {
        assert_eq!(
            layer_violations_with(&[("ethm-query", "ethm-daemon")]),
            ["ethm-query depends on ethm-daemon, which is not below it"]
        );
        assert_eq!(
            layer_violations_with(&[("ethm-registry", "ethm-query")]),
            ["ethm-registry depends on ethm-query, which is not below it"]
        );
    }

    #[test]
    fn the_bottom_crate_depending_on_the_core_is_caught() {
        assert_eq!(
            layer_violations_with(&[("ethm-eip8317", "ethm-core")]),
            ["ethm-eip8317 depends on ethm-core, which is not below it"]
        );
    }

    /// The layer rule alone lets the first two pass: they are below.
    #[test]
    fn what_is_told_linking_a_kernel_crate_is_caught() {
        for kernel in ["ethm-core", "ethm-eip8317", "ethm-registry"] {
            assert_eq!(
                layer_violations_with(&[("ethm-providers", kernel)]),
                [format!(
                    "ethm-providers depends on {kernel}, and what is told must link no kernel crate"
                )]
            );
        }
    }

    /// `adapter` is in no layer, so only a walk from the provider sees it.
    #[test]
    fn what_is_told_reaching_a_kernel_crate_through_another_is_caught() {
        assert_eq!(
            layer_violations_with(&[
                ("ethm-providers", "adapter"),
                ("adapter", "adapter-core"),
                ("adapter-core", "adapter"),
                ("adapter-core", "ethm-core"),
            ]),
            [
                "ethm-providers links ethm-core through adapter-core, and what is told must link no kernel crate"
            ]
        );
    }

    /// Cargo resolves no optional dependency whose feature is off. Its package
    /// still declares it.
    #[test]
    fn an_optional_dependency_that_is_off_is_caught() {
        for (from, link) in [
            ("ethm-providers", "depends on ethm-core"),
            ("ureq", "links ethm-core through ureq"),
        ] {
            let mut graph = metadata(&SOUND);
            let packages = graph["packages"].as_array_mut().unwrap();
            let package = packages.iter_mut().find(|it| it["name"] == from).unwrap();
            package["dependencies"] =
                json!([{ "name": "ethm-core", "rename": "checks", "optional": true }]);
            assert_eq!(
                layer_violations(&graph),
                [format!(
                    "ethm-providers {link}, and what is told must link no kernel crate"
                )]
            );
        }
    }

    #[test]
    fn the_core_asking_a_provider_is_caught() {
        assert_eq!(
            layer_violations_with(&[("ethm-core", "ethm-providers")]),
            ["ethm-core depends on ethm-providers, which is not below it"]
        );
    }

    #[test]
    fn wasm_binding_a_stateful_crate_is_caught() {
        assert_eq!(
            layer_violations_with(&[("ethm-wasm", "ethm-state")]),
            ["ethm-wasm depends on ethm-state, it binds only [\"ethm-core\", \"ethm-eip8317\"]"]
        );
    }

    #[test]
    fn a_reference_decoder_anywhere_in_the_graph_is_caught() {
        assert_eq!(
            layer_violations_with(&[("ethm-registry", "evm-storage")]),
            ["evm-storage is in the dependency graph, it is a reference only"]
        );
    }

    /// Lines as `cargo tree --prefix none` prints them.
    const PURE_TREE: &str = "\
ethm-core v0.0.0 (/work/ethm/crates/ethm-core)
alloy-primitives v1.8.1
alloy-rlp-derive v0.3.17 (proc-macro)
serde v1.0.228 (*)
";

    #[test]
    fn a_pure_tree_passes() {
        assert_eq!(
            purity_violations("ethm-core", PURE_TREE),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_runtime_in_the_core_is_caught() {
        let tree = format!("{PURE_TREE}tokio v1.55.1\n");
        assert_eq!(
            purity_violations("ethm-core", &tree),
            ["ethm-core links tokio, which a pure crate must not"]
        );
    }

    #[test]
    fn an_evm_crate_and_a_network_client_are_caught() {
        let tree = format!("{PURE_TREE}revm-interpreter v37.0.0\nalloy-transport-http v2.10.0\n");
        assert_eq!(
            purity_violations("ethm-wasm", &tree),
            [
                "ethm-wasm links alloy-transport-http, which a pure crate must not",
                "ethm-wasm links revm-interpreter, which a pure crate must not"
            ]
        );
    }

    #[test]
    fn a_crate_that_only_shares_a_prefix_with_revm_passes() {
        let tree = format!("{PURE_TREE}revmc v0.1.0\n");
        assert_eq!(purity_violations("ethm-core", &tree), Vec::<String>::new());
    }

    #[test]
    fn a_job_in_the_binary_that_reads_is_caught() {
        assert_eq!(job_violations(PURE_TREE), Vec::<String>::new());
        assert_eq!(
            job_violations(&format!("{PURE_TREE}parquet v60.3.0\n")),
            ["ethm-cli links parquet, which only the jobs of ethm-registry need"]
        );
    }

    #[test]
    fn agents_md_one_byte_over_the_limit_is_caught() {
        assert_eq!(agents_md_violation(8192), None);
        assert_eq!(
            agents_md_violation(8193).as_deref(),
            Some("AGENTS.md is 8193 bytes, the limit is 8192")
        );
    }
}
