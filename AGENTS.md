# ethm

A Rust workspace that says what a node says of Ethereum state, or proves it as named, graded **Facts**: the `ethm` binary, the libraries behind it and a WASM module for wallets. A background daemon reads live and recorded chains. The `ethm-registry` binary makes the shared layouts and archives blocks.

## Commands

Inner loop, after every edit:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked   # one crate: -p ethm-core; one file: -p ethm-core --test live_blocks
```

Finish gate, before calling work done (the other CI jobs):

```sh
cargo build --locked -p ethm-eip8317 -p ethm-core --target thumbv7em-none-eabihf
cargo xtask wasm-size      # builds ethm-wasm, prints the size in KB; --against <ref> adds the % change
cargo xtask wasm-test      # the module in Node gives the native bytes
cargo xtask guardrails     # dependency rules, AGENTS.md size, stored mutants, token budget
# Python environment as in tools/reference-decoder/README.md
cargo build --locked -p ethm-cli --bin ethm
cargo build --locked -p xtask --example stream
python3 tools/reference-decoder/verify.py
```

Snapshots in `crates/ethm-cli/tests/snapshots` hold the text, and a test runs the examples in `README.md` and `crates/ethm-cli/skills`. When the text changes, write both again and read the diff. `ethm-registry` examples are held by its `tests/jobs.rs` and edited by hand:

```sh
ETHM_UPDATE_SNAPSHOTS=1 cargo test -p ethm-cli --test diff --test chain --test told
ETHM_UPDATE_EXAMPLES=1 cargo test -p ethm-cli --test skills
```

Record a live block, written only if its checks pass:

```sh
cargo xtask record --chain hoodi --rpc <url> --block <number>
```

Record a stretch of a chain (3 minutes), and what live providers answer (`--check` writes nothing):

```sh
cargo xtask record-chain hoodi-upgrade
cargo xtask record-rpc [--check] [<name>]
```

Measure the key search on blocks elsewhere. The `stream hashes` line must stay the same:

```sh
cargo xtask bench --blocks <dir> [--codes <file>]
```

Time a warm daemon. Each hash must stay the same:

```sh
cargo xtask bench-state
```

## Layers

```text
ethm-cli        the `ethm` binary: arguments, text, JSON, skills, MCP
ethm-daemon     sessions, handles, baselines, head and reorg feed
ethm-query      what a question is answered, as a node tells it
ethm-registry   layouts, evidence, recipes, hints, archive, gate; `ethm-registry` binary
ethm-views      local revm, Read Sets, why, sim, the getter probe
ethm-state      backends, trusted headers, slot journal, code identity
ethm-providers  what was told: nodes, ABIs, names, history, chain profiles
ethm-core       checks, key search, Facts, canonical bytes         <- ethm-wasm
ethm-eip8317    layout format, formulas, decoding, the envelope    <- ethm-wasm
```

A crate depends only on crates below it, and `ethm-providers` on no kernel crate: `ethm-registry`, `ethm-core`, `ethm-eip8317`. `ethm-wasm` binds the bottom two. `xtask` holds repo tasks and is outside the layers.

## Before you write

- **Naming anything** (types, tests, docs, output): use the terms in [GLOSSARY.md](GLOSSARY.md), and avoid the ones it lists under _Avoid_.
- **Changing the crate layout, canonical bytes, the layout format, grades or the trust rule**: read the matching decision in [docs/adr/](docs/adr/). To depart from one, write a new ADR.
- **Designing an interface, or reviewing a diff**: apply [CODING_STANDARDS.md](CODING_STANDARDS.md).
- **Changing what the key search tries, or how anything is encoded**: format 1 is frozen in [docs/format-v1.md](docs/format-v1.md). A change to `ethm-core/src/profile.rs`, a tie-break or a tag is a new `FORMAT` and a new page. The stream hashes in `tests/guided.rs` and the decoders in `tests/second_decoder` and `tools/reference-decoder/` fail when bytes change.
- **Adding a rule**: find its owner in the crate's top doc comment. Put the rule there, and call it from everywhere else.

## Invariants

- `ethm-eip8317` and `ethm-core` are `no_std` with `alloc`, forbid `unsafe`, and never link an async runtime, an EVM or a network client, or read the clock.
- `ethm_core::verify` is the only code that mints a checked input. It hashes bytes before it decodes them.
- A grade comes from what the bytes prove for that block. There is no per-chain code path.
- Grades are separate claims and are never blended. A contradiction takes its entry out of every Fact: the write falls back to located or dark, and no name of it is printed.
- Dark Writes are counted and shown in every output.
- Text read from the chain is untrusted data. Only the renderer in `ethm-cli` prints it, quoted and escaped, and `ethm_core::json` marks it.
- An MCP tool says what its command prints. A call names no node or file.
- Docs show output that a real binary printed.
- On the proven path, nothing a `StateBackend` serves is used before `ethm_core::verify` passed it. `State` is the only reader of a backend.
- A file of a registry is used only after it hashes to what the Snapshot says. What a Snapshot claims is used only when it is in a directory or the reader gave its root. A kind of file that a job writes over is listed in `tree::path::changes`.
- A recipe only makes Key Hints. It adds no grade and no stage, and `ethm_core` checks each result by its hash.
- Only a Telling Write counts toward `tested`. The rule is in `ethm-eip8317/src/envelope.rs`; `gate` adds what a file may not be.
- The jobs of `ethm-registry` are behind its feature `ops`, and `ethm` never links them.
- A View that is skipped over a block gives what a run there gives (P8), and the steps of its change join up (P9). Anything a run can read goes into its Read Set.
- Only `Rpc` asks a node what is told, and all of an answer is of one block. A told value never says `proven`.
- `sim` never sends. It prints every difference between the node's run and the local one.
- A number is scaled only by a Unit Rule or `--unit`. A symbol never resolves a target.
- The daemon returns typed data and never text. A session's answers do not depend on other sessions.

## Things the config won't tell you

- **Default features are off in `[workspace.dependencies]`,** so that the two pure crates build for bare metal. A crate turns on what it needs in its own `Cargo.toml`. Cargo unifies features across members, so a workspace build hides what is missing: only the `thumbv7em-none-eabihf` build tells.
- **Clients answer `eth_getBlockAccessList` in different JSON shapes.** `ethm_core::wire` turns all of them into the canonical RLP that the header commits to. Add a shape there, with a recorded fixture.
- **Fixtures are what a node served, verbatim.** `fixtures/blocks/<chain>-<number>-<client>.json` holds the header, its RLP, the Change List, the transactions and the receipts. The client name is the node's own `web3_clientVersion`. The one exception is the Change List of Hoodi 4,219,716, which `xtask/src/rebuild.rs` made from a trace.
- **`fixtures/contracts/getters.sol` has functions that only look like getters.** The command in it makes `getters.hex`. A new way to fool the probe goes there.
- **Mainnet headers have no Change List commitment until the fork.** `verify::change_list` returns `NotCommitted` for them, and `ChangeList::unverified` is the labelled way in.
- **A stored mutant is a file in `fixtures/mutants`.** It names a recorded block, what to corrupt in it and the error that must come back. `crates/ethm-core/tests/mutants.rs` runs them. A new check in `verify` needs a mutant that only it catches. The subdirectories hold those of other tests. In `source` are changes to the code, which `cargo xtask guardrails` makes in a copy.
- **Guardrails are tested too.** Add a graph that breaks a dependency rule before the rule.
- **A test daemon needs a home of its own.** `ETHM_HOME` with a short path: a socket path has at most 103 bytes. `tests/common` in `ethm-cli` makes one and stops the daemon after. A rebuilt binary replaces it.
- **A recording answers only what was asked when it was made.** Exit 5 on `fixture:` means a question is missing. The new one must answer every question before it replaces the old one.
