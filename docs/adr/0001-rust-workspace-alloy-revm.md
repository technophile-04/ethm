# A Rust workspace on alloy and revm

ethm is one Cargo workspace built on `alloy` and `revm`. One language has to serve a native CLI with a warm daemon, a library and a WASM module that a wallet embeds, and these two crate families are actively maintained and already ship the EIP-7928 types and hash. Existing storage decoders are design references and never dependencies.

## Considered Options

- **Build on an existing decoder** such as `balq` or `evm-storage`. They find mapping keys by re-running a transaction or by guessing from touched accounts, while the core here is a pure function with no EVM in it. Depending on them would also tie the format to their release pace.
- **TypeScript.** It reaches the browser, and it cannot give a `no_std` core, a single native binary or the `revm` inspector that Views need.

## Consequences

- Layers are fixed: `ethm-cli`, `ethm-daemon`, `ethm-registry`, `ethm-views`, `ethm-state`, `ethm-providers`, `ethm-core`, `ethm-eip8317`. A crate depends only on crates after it in that list, and `ethm-wasm` binds the last two. `ethm-providers` depends on none of them ([ADR 0014](0014-a-default-answer-is-told-and-types-keep-it-apart-from-proven-state.md)).
- `cargo xtask guardrails` fails the build when a crate breaks the layer rule or when `balq`, `skim` or `evm-storage` enters the dependency graph.
