# ethm

Reads live Ethereum state as named, graded facts.

`ethm` is a working codename. The project is early: `ethm diff` reads a recorded block today, checks it against its header and prints what changed. Live networks, sessions and Views are being built on top.

## The problem

An Ethereum node holds bytecode and raw storage slots. Block 4,318,120 on Hoodi wrote this, among other things:

```text
account 0x0000f90827f1c53a10cb7a02335b175320002935
slot    0x5b6
value   0xdec3177563237f18a489d6dc4f300d1e754910209aaf379b2051cf91b8dac737
```

Every byte of that can be checked against the block header. None of it says what changed. You have to already know that this account is the [EIP-2935](https://eips.ethereum.org/EIPS/eip-2935) history contract, that it keeps block hashes in a ring of 8,191 slots, and that slot `0x5b6` is where block 4,318,119 lands, to read the value as the parent block's hash.

For most contracts that knowledge lives off chain, in an explorer or a source repository. There it has names, and the reader cannot check that those names belong to the code that is running.

## The approach

Since [EIP-7928](https://eips.ethereum.org/EIPS/eip-7928), every block header commits to a **Change List**: every account the block touched and every storage slot it wrote, with the new values. `ethm` starts from that list and adds only what a reader can recheck.

- **Where a slot sits.** A mapping entry lives at `keccak256(key, position)`. Most keys already appear in the block's own logs and calldata, so a claimed key is confirmed with one hash and needs no trust in whoever supplied it.
- **What it is called.** Storage layouts are [EIP-8317](https://eips.ethereum.org/EIPS/eip-8317) files matched by code hash. Each entry carries its own evidence and is scored against live writes.
- **What it means.** A variable name is not always the meaning: a token's stored number can be shares and not a balance. The contract's own read functions run locally on checked state, with everything they read recorded, so a changed value can be traced to the writes that moved it.

Every line of output says what backs it. A write that nothing explains is counted and shown as a **Dark Write**, never dropped. [GLOSSARY.md](GLOSSARY.md) defines the terms.

## What works today

`ethm diff` takes one recorded block and answers what it changed. It checks the header against the block hash, then the Change List, the transactions and the receipts against the header, and only then decodes. Here is Sepolia block 12,443,005 with two Layout Files whose source is an exact match on Sourcify:

```console
$ ethm diff fixtures/blocks/sepolia-12443005-geth.json --layout fixtures/layouts/sourcify/sepolia-bonding-curve.json --layout fixtures/layouts/sourcify/sepolia-kenomic-test-dollar.json
sepolia block 12,443,005 · 686 writes · named 441 (64%) located 168 (24%) dark 77 (11%) · checked
tx 11  0xfbe4…d41e  code changed  chain
tx 12  0x7371…1349  code changed  chain
dark  0xdafb…422e  27 writes  chain dark
dark  0x7371…1349  5 writes  chain dark
dark  0xfbe4…d41e  5 writes  chain dark
dark  0xa73a…54ad  4 writes  chain dark
0x1193…4c81  278 writes
  tx 48  _creatorFeeAccrued[0x2b14…eb8b]  → 10,368,944  chain hash build
  tx 48  _protocolFeeAccrued[0x4eef…9d61]  → 1,627,456,821,957  chain hash build
  tx 48  _state[0x2b14…eb8b].buybackEngine  → 0x309a…466b  chain hash build
  tx 48  _state[0x2b14…eb8b].preGraduationReferenceBlock  → 12,443,005  chain hash build
logs  126 Transfer matched their writes
… not shown: 438 named, 168 located, 36 dark in 23 contracts · add --all to list them
```

Each line ends with what backs it:

- `chain`: the value is in a Change List the header commits to.
- `hash`: the place was found by hashing a key the block shows, and the hash is the slot.
- `build`: the name comes from source that compiles to the code at that address.
- `dark`: nothing places the write. It is counted in the first line and the last, and never dropped.

A `logs` line counts standard events (`Transfer`, `Approval`, the ERC-1967 upgrade events, and the protocol's own ETH transfer logs) that were checked against the writes of their transaction.

Mainnet headers do not carry the commitment until the fork activates there. The same code then says so, and no line gets `chain`:

```console
$ ethm diff fixtures/blocks/mainnet-26743249-reth.json --tx 0 --layout fixtures/layouts/eip-8317/example-usdc-v2-2.json
mainnet block 26,743,249 tx 0 · 3 writes · named 0 (0%) located 3 (100%) dark 0 (0%) · UNVERIFIED: this pre-fork header commits to no Change List, so no value has the chain grade
0xa0b8…eb48  3 writes
  tx 0  allowed[0x9aae…fc51][0x55fe…44b8]?  → 1.157e77  hash
  tx 0  balanceAndBlacklistStates[0x55fe…44b8].balance?  → 45,965,654,751,453  hash
  tx 0  balanceAndBlacklistStates[0x55fe…44b8].blacklisted?  → false  hash
  tx 0  balanceAndBlacklistStates[0x9aae…fc51].balance?  → 0  hash
  tx 0  balanceAndBlacklistStates[0x9aae…fc51].blacklisted?  → false  hash
logs  1 Transfer matched their writes
```

The `?` after a name means a layout placed the value and nothing has proven the name yet: Sourcify holds only a partial match for USDC's implementation, and only an exact match earns `build`.

There is no network switch behind this. Trust is decided per block by what the bytes prove.

| Flag | Effect |
| --- | --- |
| `--tx <index or hash>` | Only one transaction |
| `--layout <file>` | Add an [EIP-8317](https://eips.ethereum.org/EIPS/eip-8317) Layout File. Its evidence is read from `<name>.envelope.json` beside it. Repeatable. |
| `--json` | One typed object with every Fact, never cut. Decoded integers are decimal strings; addresses, hashes, slots and raw words are `0x` hex. |
| `--max-chars <n>`, `--all` | The text cap (default 1,000 characters, under 400 tokens), or no cap |
| `--strict[=dark\|unnamed\|unverified]` | Exit 3 when the scope has a Dark Write (`dark`, the default), any write without a proven name, dark or located (`unnamed`), or a value the header does not commit to (`unverified`). Each policy checks only its own question. |

Exit codes: 0 success, 2 usage, 3 `--strict` failed, 4 a check failed (header, Change List, transactions, receipts, or a layout the block contradicts), 5 not found.

A layout entry that a write of the block shows wrong is taken out of the answer: its writes print as a place and a raw value, and no name or value read through it is shown. With `--json`, a failure is `"ok": false` with an `"error"` object on stdout. A failed `--strict` keeps `"data"` beside the error, and a failed check has none.

### Finding places without a layout

A write takes the place its account's own layout leads to, and else the one a hint gives. Failing both, the key search places it by hashing keys the block itself shows. On twelve mainnet blocks (12,913 storage writes) with no layout, 72.1% of writes get a place behind a checked hash, 21.4% sit at a fixed slot, and 6.6% get no place. With no layout and no hint, the twelve blocks take 1.9 s on one thread of an Apple M4 Pro and 0.33 s on all twelve cores. `cargo xtask bench` repeats the measurement.

The bounds of the search are counts, never time, so the same block gives the same bytes on every machine. [docs/format-v1.md](docs/format-v1.md) lists every bound, tie-break and byte, so a second decoder can be written from that page and give the same Stream hash.

### Recording a block

The fixture recorder runs the same checks on a live block before it writes anything:

```console
$ cargo xtask record --network hoodi --rpc https://ethereum-hoodi-rpc.publicnode.com --block 4318120
fixtures/blocks/hoodi-4318120-geth.json: 15.1 KB from Geth/v1.17.12-stable-d3ba1c85/linux-amd64/go1.25.14
header hashes to 0xd139c9879666af01079a2228d07816d7b28096b0d90118b1cb65fe7c784468d7
change list matches the header commitment 0xf544692fbbf8c9d1fc4c45696d0090a9bb49cefb3cb5dbec2ae9ce95a1df884b
```

It accepts the JSON that Geth, Nethermind and reth each serve for `eth_getBlockAccessList`, which differ in field names and zero padding, and reduces them to the bytes the header commits to. With `--prove <address> --slot <slot>` it records an `eth_getProof` answer and checks it against the state root.

## Crates

A crate depends only on crates below it. `ethm-wasm` binds the bottom two.

| Crate | Owns | State |
| --- | --- | --- |
| `ethm-cli` | The `ethm` binary: arguments, text, JSON, skills, MCP | `ethm diff` on a recorded block |
| `ethm-daemon` | Sessions, handles, baselines, the head and reorg feed | Scaffold |
| `ethm-registry` | The store for layouts, envelopes, hints and rules | Scaffold |
| `ethm-views` | Local runs of read functions, Read Sets, attribution | Scaffold |
| `ethm-state` | Backends, the slot journal, code identity | Scaffold |
| `ethm-core` | Input checks, key search, Facts, canonical bytes | Checks, key search (profile 1), Facts, canonical bytes, log cross-check |
| `ethm-eip8317` | The layout format, slot formulas, decoding, the envelope | Parse, locate, decode, compose, envelope |
| `ethm-wasm` | Browser bindings for the two crates above it | Change List check |

`ethm-core` and `ethm-eip8317` are `no_std`, hold no state and never touch a network, a clock or the EVM, so the same decoder runs in a terminal and in a wallet.

## Build and check

Rust 1.95 is pinned in `rust-toolchain.toml`, with both cross targets.

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --locked -p ethm-eip8317 -p ethm-core --target thumbv7em-none-eabihf
cargo xtask wasm-size
cargo xtask guardrails
```

`cargo xtask guardrails` checks what a compiler cannot: the layer rule, that the pure crates link no async runtime, EVM or network client, that every stored mutant in `fixtures/mutants` is still caught, and that the default text of `ethm diff` stays under 400 tokens by a real tokenizer. A stored mutant is a recorded input with one thing wrong that a check must refuse: a flipped byte in a header, a Change List, a transaction, a receipt or a proof node, a stream that lost a Dark Write, a Layout File with a member moved inside its slot, or a text cap raised until the answers leave the token budget.

## Fixtures

`fixtures/blocks` holds live blocks exactly as a node served them: the header, the Change List, the transactions and the receipts.

| Fixture | Client | Change List |
| --- | --- | --- |
| `hoodi-4318120-geth.json` | Geth 1.17.12 | Matches the header commitment |
| `hoodi-4318120-nethermind.json` | Nethermind 2.3.0 | Matches the same commitment from a different JSON shape |
| `sepolia-12443005-geth.json` | Geth 1.17.12 | Matches the header commitment |
| `mainnet-26743249-reth.json` | reth 2.12.1 | Unverified: the header has no commitment yet |

`fixtures/proofs` holds two `eth_getProof` answers with their headers: an account with two of its slots, and an account that does not exist.

`fixtures/layouts/eip-8317` holds the example files of EIP-8317 verbatim. `fixtures/layouts/sourcify` holds the compiler's layout of two Sepolia contracts whose source is an exact match on Sourcify, converted to EIP-8317. The `.envelope.json` beside a Layout File is its evidence.

## Design

- [docs/format-v1.md](docs/format-v1.md) is the frozen Stream format: the search profile and the canonical bytes.
- [docs/adr/](docs/adr/) records the decisions that are hard to reverse, each with what was turned down.
- [CODING_STANDARDS.md](CODING_STANDARDS.md) holds the judgement calls for authors and reviewers.
- [AGENTS.md](AGENTS.md) is the working guide for coding agents.

## License

[MIT](LICENSE)
