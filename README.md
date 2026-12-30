# ethm

Reads live Ethereum state as named, graded facts.

`ethm` is a working codename. The project is early: the header and Change List checks run on live blocks today, and everything above them is being built.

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

`ethm-core` checks a block from the bottom up: the header against a trusted block hash, then the Change List against the commitment in that header. It accepts the JSON that Geth, Nethermind and reth each serve for `eth_getBlockAccessList`, which differ in field names and zero padding, and reduces them to the bytes the header commits to.

The fixture recorder runs those checks on a live block before it writes anything:

```console
$ cargo xtask record --network hoodi --rpc https://ethereum-hoodi-rpc.publicnode.com --block 4318120
fixtures/blocks/hoodi-4318120-geth.json: 15.1 KB from Geth/v1.17.12-stable-d3ba1c85/linux-amd64/go1.25.14
header hashes to 0xd139c9879666af01079a2228d07816d7b28096b0d90118b1cb65fe7c784468d7
change list matches the header commitment 0xf544692fbbf8c9d1fc4c45696d0090a9bb49cefb3cb5dbec2ae9ce95a1df884b
```

Mainnet headers do not carry the commitment until the fork activates there, so the same code labels a mainnet Change List as unverified:

```console
$ cargo xtask record --network mainnet --rpc https://ethereum-rpc.publicnode.com --block 26743249
fixtures/blocks/mainnet-26743249-reth.json: 384.7 KB from reth/v2.12.1-749867f/x86_64-unknown-linux-gnu
header hashes to 0x14cd411e8c3289139e3984e9e141a54230b888a7efb6d64e37440ded874ab78f
the header has no commitment, the change list is unverified
```

There is no network switch behind this. Trust is decided per block by what the bytes prove.

## Crates

A crate depends only on crates below it. `ethm-wasm` binds the bottom two.

| Crate | Owns | State |
| --- | --- | --- |
| `ethm-cli` | The `ethm` binary: arguments, text, JSON, skills, MCP | Scaffold |
| `ethm-daemon` | Sessions, handles, baselines, the head and reorg feed | Scaffold |
| `ethm-registry` | The store for layouts, envelopes, hints and rules | Scaffold |
| `ethm-views` | Local runs of read functions, Read Sets, attribution | Scaffold |
| `ethm-state` | Backends, the slot journal, code identity | Scaffold |
| `ethm-core` | Input checks, key search, Facts, canonical bytes | Header and Change List checks |
| `ethm-eip8317` | The layout format, slot formulas, decoding, the envelope | Scaffold |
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

`cargo xtask guardrails` checks what a compiler cannot: the layer rule, that the pure crates link no async runtime, EVM or network client, and that every stored mutant in `fixtures/mutants` is still caught. A stored mutant is one flipped byte in a recorded block that verification must refuse.

## Fixtures

`fixtures/blocks` holds live blocks exactly as a node served them: the header, the Change List, the transactions and the receipts.

| Fixture | Client | Change List |
| --- | --- | --- |
| `hoodi-4318120-geth.json` | Geth 1.17.12 | Matches the header commitment |
| `hoodi-4318120-nethermind.json` | Nethermind 2.3.0 | Matches the same commitment from a different JSON shape |
| `sepolia-12443005-geth.json` | Geth 1.17.12 | Matches the header commitment |
| `mainnet-26743249-reth.json` | reth 2.12.1 | Unverified: the header has no commitment yet |

## Design

- [docs/adr/](docs/adr/) records the decisions that are hard to reverse, each with what was turned down.
- [CODING_STANDARDS.md](CODING_STANDARDS.md) holds the judgement calls for authors and reviewers.
- [AGENTS.md](AGENTS.md) is the working guide for coding agents.

## License

[MIT](LICENSE)
