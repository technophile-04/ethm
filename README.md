# ethm

Reads live Ethereum state as named, graded facts.

`ethm` is a working codename. The project is early: it reads contracts, blocks and transactions on mainnet, Sepolia and Hoodi, follows the chain, runs a contract's own read functions on checked state, and proves what it prints.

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

## Read a contract

```sh
export ETHM_NETWORK=hoodi   # or sepolia, or mainnet, which is the default
ethm show <address>
ethm tail <address> --follow
```

Nothing has to be set up. The first command starts a process in the background that keeps connections, checked data and your place, and stops after an hour with nothing to do. It reads a public node, and takes no block from it on trust: a light client follows the sync committee's signatures, and every value is checked against a header they signed. What a header does not commit to is printed as `UNVERIFIED`.

The examples from here on run on a recorded stretch of Hoodi, so you get the same text: `export ETHM_NETWORK=hoodi ETHM_RPC_HOODI=fixture:fixtures/chains/hoodi-upgrade`.

**What is this?** The contract was upgraded one block ago, so that comes first. The values are read with the layout of the code it runs now:

```console
$ ethm show 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d
hoodi 0xd5cb…fe1d @c1 EtnaSignalService at block 4,317,230 · checked · not final
!! block 4,317,229 tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437 @c3
code    erc1967 → 0x33be…ac66  0x4931…15bb · proxy ERC1967Proxy 0x6932…dab2
source  EtnaSignalService · exact match · 0.8.30+commit.73712a01
layout  0x5d56…d843 · the compiler's own for this code
recent  last 4 blocks: 1 write · named 0 (0%) located 1 (100%) dark 0 (0%)
values
  _initialized  1  chain build
  _initializing  false  chain build
  _owner  0x3734…bf83  chain build
  _pendingOwner  0x0000…0000  chain build
  __reentry  0  chain build
  __paused  1  chain build
```

**What happened?** Each write is named by the code that ran at that exact transaction:

```console
$ ethm tail 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d --from 4317225
hoodi blocks 4,317,225..4,317,230 · 0xd5cb…fe1d @c1 EtnaSignalService · 5 writes · named 3 (60%) located 2 (40%) dark 0 (0%) · checked · not final
block 4,317,225 · 4 writes · named 3 (75%) located 1 (25%) dark 0 (0%)
!! tx 0 @tx2  runs 0x98cb…1437 @c3, before no code
  @w1  tx 0  _initialized  0 → 1  chain build
  @w2  tx 0  _owner  0x0000…0000 → 0x3734…bf83  chain build
  @w3  tx 0  __paused  0 → 1  chain build
  @w4  tx 0  erc1967.implementation  0 → 0x98cb…1437  chain hash
block 4,317,229 · 1 write · named 0 (0%) located 1 (100%) dark 0 (0%)
!! tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437
  @w5  tx 41  erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
```

**Why should I believe it?** Every `@` is a handle for the next command. `inspect` prints whole hashes and each step from a key to the slot:

```console
$ ethm show 0x07a7e371178afbdd6ad7af680ab388a7602e0485b65537326dc59f8aeffd201a
hoodi block 4,317,229 tx 40 @tx3 · 2 writes · named 2 (100%) located 0 (0%) dark 0 (0%) · checked · not final
0x22a1…df1c @c4  EEZ  2 writes
  @w6  tx 40  verificationByRollup[1].lastVerifiedBlock  4,317,222 → 4,317,229  chain hash build
  @w7  tx 40  rollups[1].root  0x9ca1…5169 → 0xde61…f13d  chain hash build
$ ethm inspect @w6
@w6 · hoodi block 4,317,229 0x8e84bacaef2e03f4c2af550d9d534585c7f31cb32de5a11e234850826a25d377 · checked · not final
fact_id     0xc4b9b0edfeb93cd55e537e4a50dfd317132bfa255e1fe8b722f553e3519dfb81
account     0x22a1a2e27197503ed8ac96e2650f9250883adf1c @c4
written by  tx 40 0x07a7e371178afbdd6ad7af680ab388a7602e0485b65537326dc59f8aeffd201a @tx3
grades      chain hash build
old         0x000000000000000000000000000000000000000000000000000000000041e026
new         0x000000000000000000000000000000000000000000000000000000000041e02d
slot        0xa15bc60c955c405d20d9149c709e2460f1c2d9a497496a7f46004d1772c3054c
value       verificationByRollup[1].lastVerifiedBlock = 4,317,229 · bits 0-63
value       verificationByRollup[1].entryQueueIndex = 0 · bits 64-127
value       verificationByRollup[1].entryQueueLength = 0 · bits 128-191
value       verificationByRollup[1].staticEntryQueueIndex = 0 · bits 192-255
layout      0xb985374e35ee5ee334731e212cfacc376796fef0a89f8e709c7e1e265c7fd689
place       slot 3[1]
  start       slot 3 = 0x0000000000000000000000000000000000000000000000000000000000000003
  keccak256   0x0000000000000000000000000000000000000000000000000000000000000001
            . 0x0000000000000000000000000000000000000000000000000000000000000003
            = 0xa15bc60c955c405d20d9149c709e2460f1c2d9a497496a7f46004d1772c3054c
  that is the slot written, so the place is proven
keys        found in this block's calldata, logs or values, which the header commits to
code        0xb129fcd380a45e6ed216af1d6f91fea79a9f38ae23a4d952e5dee584807665c7
runs        0xb38b7608e12885b757356e4dc3ed304479f195f0 @c5, found by erc1967
its code    0x9aea893d2a63b11d916cc7105610071d54d78aa1bf6fc8a0c1837f685f292828
evidence    build: source from sourcify, exact match for code 0x9aea893d2a63b11d916cc7105610071d54d78aa1bf6fc8a0c1837f685f292828
```

**Why did it move?** `why` runs one of the contract's own functions here, on checked state, and records everything it reads. When the answer moves, the writes that moved it are known. A write leads on to the transaction behind it:

```console
$ ethm why 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d impl --block 4317229
hoodi 0xd5cb…fe1d @c1 EtnaSignalService at block 4,317,229 · checked · not final
impl() @v1  0x33be…ac66  view chain · reads 1 slot in 2 accounts
block 4,317,229
  tx 41 @tx1  0x98cb…1437 → 0x33be…ac66
    @w5 erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
$ ethm why @w5
hoodi block 4,317,229 tx 41 @tx1 · checked · not final
write @w5 0xd5cb…fe1d @c1 EtnaSignalService
  erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
from   0x3734…bf83 @c6, who signed it
calls  0xd5cb…fe1d EtnaSignalService upgradeTo(newImplementation 0x33be…ac66)
logs   log 0 Upgraded matched
```

A function that reads the clock moves with no write at all, and `why` says so. `ethm skills get views` has examples of both.

**Is the layout in my repo the one that is deployed?** A slot constant in a script or a test is a guess about the chain. This checks it, and exits 4 when it is wrong:

```console
$ ethm show 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d --check-slot 0=_owner --max-chars 250
hoodi 0xd5cb…fe1d @c1 EtnaSignalService at block 4,317,230 · checked · not final
!! slot 0 is not _owner: the deployed layout has _initialized and 1 more there, and _owner is at slot 51
!! block 4,317,229 tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437 @c3
code    erc1967 → 0x33be…ac66  0x4931…15bb · proxy ERC1967Proxy 0x6932…dab2
source  EtnaSignalService · exact match · 0.8.30+commit.73712a01
layout  0x5d56…d843 · the compiler's own for this code
recent  last 4 blocks: 1 write · named 0 (0%) located 1 (100%) dark 0 (0%)
values
… not shown: 6 values · add --all to list them
error: 0xd5cb…fe1d: slot 0 is not _owner: the deployed layout has _initialized and 1 more there, and _owner is at slot 51
hint: the contract runs another layout than the one you read; `ethm source <contract> --layout` has the deployed one
```

| Command | Question |
| --- | --- |
| `ethm show <target>` | What is this? An address, an ENS name, a transaction, a block or a handle |
| `ethm tail [<contract>...]` | What happened since my last look? `--follow` keeps printing |
| `ethm diff <contract> <after>..<to>` | What is different between two blocks? |
| `ethm why <contract> <function> [args...]` | What does the contract itself say, and what moved that? Also takes a View or a write by its handle |
| `ethm inspect <handle>` | What proves this line? |
| `ethm source <contract>` | What code runs here? `--file`, `--abi`, `--layout` |
| `ethm skills get core` | What an agent should read first |
| `ethm daemon status` | Which networks, sessions and nodes are in use, and how headers are trusted |

`--delta` prints only what changed since this session's last look, `--session <name>` keeps agents apart, and `--json` prints one typed object that is never cut.

| Setting | Effect |
| --- | --- |
| `--rpc`, `ETHM_RPC_<NETWORK>` | Your own node, or `fixture:<directory>` for a recorded chain |
| `--bal-rpc`, `ETHM_BAL_RPC_<NETWORK>` | Another node for Change Lists, when the first does not serve them |
| `--beacon`, `ETHM_BEACON_<NETWORK>` | The light client's beacon node, or `none`. Headers are then unverified, and nothing gets `chain`. A node that does not answer has the same effect, and the answer says so. A head that fails a check is an error |
| `--checkpoint` | The beacon block root to start the light client from, in place of a checkpoint service |
| `--idle-timeout`, `ETHM_IDLE_TIMEOUT_MS` | How long the background process stays with nothing to do. 0 is for ever |
| `ETHM_HOME` | One directory for the socket, the cache and the sessions, in place of the XDG ones |

ENS names are resolved by the node, and the answer says so: that is the one thing here nobody checks.

## Read a recorded block

`ethm diff` also takes one recorded block and answers what it changed. It checks the header against the block hash, then the Change List, the transactions and the receipts against the header, and only then decodes. Here is Sepolia block 12,443,005 with two Layout Files whose source is an exact match on Sourcify:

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

Exit codes: 0 success, 1 a bug, 2 usage, 3 `--strict` failed, 4 a check failed (a header or who signed it, a Change List, a proof, a layout the chain contradicts, or `--check-slot`), 5 not available (a node, the data, or the daemon itself), 6 a handle that expired or that a reorg dropped.

A layout entry that a write or a live value shows wrong is taken out of the answer: its writes print as a place and a raw value, and no name or value read through it is shown. With `--json`, a failure is `"ok": false` with an `"error"` object on stdout. A failed `--strict` keeps `"data"` beside the error, and a failed check has none.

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

### Recording a chain

`fixtures/chains/<name>/recording.json` lists questions. `cargo xtask record-chain <name>` asks them of a live node and keeps every byte that was served, so the same questions have the same answers later with no network. The new recording has to answer all of them before it takes the place of the old one:

```sh
cargo xtask record-chain hoodi-upgrade
```

## Crates

A crate depends only on crates below it. `ethm-wasm` binds the bottom two.

| Crate | Owns | State |
| --- | --- | --- |
| `ethm-cli` | The `ethm` binary: arguments, text, JSON, skills, MCP | `show`, `tail`, `diff`, `why`, `inspect`, `source`, `skills`, `daemon`. No MCP yet |
| `ethm-daemon` | Sessions, handles, baselines, the head and reorg feed | All of it, on a Unix socket |
| `ethm-registry` | The store for layouts, envelopes, hints and rules | Layouts from verified source. The store is next |
| `ethm-views` | Local runs of read functions, Read Sets, attribution | All of it, and layouts made from getters, which no command uses yet |
| `ethm-state` | Backends, trusted headers, the slot journal, code identity | A live and a recorded backend, a light client, six proxy patterns |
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

`cargo xtask guardrails` checks what a compiler cannot: the layer rule, that the pure crates link no async runtime, EVM or network client, that every stored mutant in `fixtures/mutants` is still caught, that every example in this file and in the embedded skills is what the binary prints today, and that default answers stay under 400 tokens by a real tokenizer. A stored mutant is an input, or a line of the source, with one thing wrong that a check must refuse: a flipped byte in a header, a Change List, a transaction, a receipt or a proof node, a stream that lost a Dark Write, a Layout File with a member moved inside its slot, an example with one digit changed, a text cap raised until the answers leave the token budget, or a Read Set that forgets the block time.

## Fixtures

`fixtures/blocks` holds live blocks exactly as a node served them: the header, the Change List, the transactions and the receipts.

| Fixture | Client | Change List |
| --- | --- | --- |
| `hoodi-4318120-geth.json` | Geth 1.17.12 | Matches the header commitment |
| `hoodi-4318120-nethermind.json` | Nethermind 2.3.0 | Matches the same commitment from a different JSON shape |
| `sepolia-12443005-geth.json` | Geth 1.17.12 | Matches the header commitment |
| `mainnet-26743249-reth.json` | reth 2.12.1 | Unverified: the header has no commitment yet |

`fixtures/chains` holds stretches of live chains that `--rpc fixture:<directory>` reads: a Hoodi proxy from its creation to an upgrade in the middle of a block, seven whole Hoodi blocks in which a token balance moves, a beacon proxy and a Safe on Sepolia, an ENS name on mainnet, and four mainnet tokens from before compilers gave storage layouts. `fixtures/light-client` holds what a Hoodi beacon node served to a light client.

`fixtures/proofs` holds two `eth_getProof` answers with their headers: an account with two of its slots, and an account that does not exist.

`fixtures/layouts/eip-8317` holds the example files of EIP-8317 verbatim. `fixtures/layouts/sourcify` holds the compiler's layout of two Sepolia contracts whose source is an exact match on Sourcify, converted to EIP-8317. The `.envelope.json` beside a Layout File is its evidence.

## Design

- [docs/format-v1.md](docs/format-v1.md) is the frozen Stream format: the search profile and the canonical bytes.
- [docs/adr/](docs/adr/) records the decisions that are hard to reverse, each with what was turned down.
- [CODING_STANDARDS.md](CODING_STANDARDS.md) holds the judgement calls for authors and reviewers.
- [AGENTS.md](AGENTS.md) is the working guide for coding agents.

## License

[MIT](LICENSE)
