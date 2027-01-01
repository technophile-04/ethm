# Layouts: where names come from

A name needs a layout: a file that says which slot holds which variable. `ethm` finds the code that ran, looks up its verified source by code hash, and takes the compiler's own layout. A source counts only when it is for that code hash, whatever its name says.

| `layout` line of a card | What it means |
| --- | --- |
| the compiler's own for this code | The source is an exact match. Names earn `build`. |
| from public getters | No compiler described this code, so its own read functions were run here to see which slot each returns. Names earn `getter`. |
| anything else | The names print as `name?` and earn nothing. |

## Read the deployed layout

`source --layout` has it for the code that a node says runs. `--verify` checks that code against the header first, and so does a recording that holds nothing but proofs, as this one.

```console
$ ethm source 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d --layout --max-chars 700
hoodi 0xd5cb…fe1d @c1 runs 0x33be…ac66 @c2 at block 4,317,230 · code 0x4931…15bb · EtnaSignalService · exact match · checked · not final
slot, byte offset, name, type · --json gives the EIP-8317 file
  slot 0 +0  _initialized  t_uint8
  slot 0 +1  _initializing  t_bool
  slot 1 +0  __gap$1  t_array(t_uint256)50_storage
  slot 51 +0  _owner  t_address
  slot 52 +0  __gap$52  t_array(t_uint256)49_storage
  slot 101 +0  _pendingOwner  t_address
  slot 102 +0  __gap$102  t_array(t_uint256)49_storage
  slot 151 +0  __gapFromOldAddressResolver  t_array(t_uint256)50_storage
… not shown: 7 variables · add --all to list them
```

Getters name a mapping, a number or an address that a function returns as it is stored. What a function computes, such as `balanceOf` of stETH, is never a name of a slot: ask `why` for it. A proxy that keeps its implementation in a place of its own, as Aragon's do, is described by its own functions alone.

With `--json` this is an EIP-8317 Layout File that other tools can read.

## Check a slot constant

`--check-slot <slot>=<name>` compares what you believe with the deployed layout. It takes decimal or `0x`, and repeats. A mismatch exits 4 and says what is at the slot:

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

## Bring your own

`--layout <file>` on `show`, `tail`, `diff` and `inspect` adds an EIP-8317 file and tries it first. Repeat it for the parts of one contract, such as a proxy's own slots and those of its implementation. A file whose `context` has `codeHashes` is for every contract that runs that code. Evidence is read from `<name>.envelope.json` beside it. A file with no evidence still places values, and its names print as `name?`.

```console
$ ethm diff fixtures/blocks/mainnet-26743249-reth.json --tx 0 --layout fixtures/layouts/eip-8317/example-usdc-v2-2.json
mainnet block 26,743,249 tx 0 · 3 writes · named 0 (0%) located 3 (100%) dark 0 (0%) · UNVERIFIED: this pre-fork header commits to no Change List
0xa0b8…eb48  3 writes
  tx 0  allowed[0x9aae…fc51][0x55fe…44b8]?  → 1.157e77  hash
  tx 0  balanceAndBlacklistStates[0x55fe…44b8].balance?  → 45,965,654,751,453  hash
  tx 0  balanceAndBlacklistStates[0x55fe…44b8].blacklisted?  → false  hash
  tx 0  balanceAndBlacklistStates[0x9aae…fc51].balance?  → 0  hash
  tx 0  balanceAndBlacklistStates[0x9aae…fc51].blacklisted?  → false  hash
logs  1 Transfer matched their writes
```
