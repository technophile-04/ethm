# Grades: what each word proves

A grade is one claim about one line. Claims are listed side by side and never added up to a score, because a reader may need one and not another.

| Word | The claim | What it does not say |
| --- | --- | --- |
| `chain` | The header commits to this value, in its change list or through its state root | That the name or the place is right |
| `hash` | The slot is the hash of a key the block itself shows | That the key means what its position suggests |
| `build` | The name comes from source that compiles to the code at the address | That the source is honest or safe |
| `getter` | A public function of that name returns this slot | What the function is for |
| `tested` | The type explained at least 20 writes in 5 blocks that could have shown it wrong | That the name is right |
| `view` | A function of the contract ran here and gave this. With `chain`: the header vouches for all it read | That the function does what its name says |
| `dark` | Nothing explains this write | That it is suspicious |

Three words describe a write as a whole. A **named** write has a place and a proven name. A **located** write has a place only. A **dark** write has neither. The first line always counts all three, whatever was cut.

A contract you ask about gets names from its verified source. A whole block, or a `tail` with no contract, has names only from a registry of layouts: `ETHM_REGISTRY=<directory or URL>`. Names from a URL have a grade only with `ETHM_REGISTRY_ROOT=<hash>`, a root you got from someone you trust.

## What stands behind the header

- `checked`: a sync committee signed for the header, and the header commits to the bytes that were read.
- `UNVERIFIED`: either nobody vouches for the header (`--beacon none`), or it is from before the fork and commits to no change list. No write gets `chain` then.
- `not final`: the block can still be undone.
- `note  head: …`: no newer head could be trusted, and why. A head that was served and fails its check is no note: that is exit 4.

```console
$ ethm show 4317229 --beacon none --max-chars 400
hoodi block 4,317,229 · 6 writes · named 0 (0%) located 3 (50%) dark 3 (50%) · UNVERIFIED: nothing vouches for this header, so no value has the chain grade · not final
logs  1 Upgraded matched their writes
… not shown: 3 located, 3 dark in 2 contracts · add --all to list them
```

## Make a script fail on what it cannot accept

`--strict` exits 3 when the scope has a dark write, `--strict=unnamed` when any write has no proven name, `--strict=unverified` when a value has no `chain`, or when a block with no writes at all is not `checked`. The answer is printed all the same.

```console
$ ethm tail 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d --from 4317229 --strict=unnamed
hoodi blocks 4,317,229..4,317,230 · 0xd5cb…fe1d @c1 EtnaSignalService · 1 write · named 0 (0%) located 1 (100%) dark 0 (0%) · checked · not final
block 4,317,229 · 1 write · named 0 (0%) located 1 (100%) dark 0 (0%)
!! tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437 @c3
  @w1  tx 41  erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
error: writes in scope with no proven name: 1 (0 dark, 1 located)
hint: the answer is complete; drop --strict to accept it
```
<!-- full -->

## Which code a grade is about

A proxy runs other code than its own, and an upgrade can happen in the middle of a block. Names come from the code that ran at that exact point: writes before an upgrade are named by the old layout, and writes after it by the new one. `inspect` prints the code hash that was used.

```console
$ ethm tail 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d --from 4317225 --max-chars 700
hoodi blocks 4,317,225..4,317,230 · 0xd5cb…fe1d @c1 EtnaSignalService · 5 writes · named 3 (60%) located 2 (40%) dark 0 (0%) · checked · not final
block 4,317,225 · 4 writes · named 3 (75%) located 1 (25%) dark 0 (0%)
!! tx 0 @tx2  runs 0x98cb…1437 @c3, before no code
  @w2  tx 0  _initialized  0 → 1  chain build
  @w3  tx 0  __paused  0 → 1  chain build
block 4,317,229 · 1 write · named 0 (0%) located 1 (100%) dark 0 (0%)
!! tx 41 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437
… not shown: 1 named, 2 located · add --all to list them
```

## The hash steps behind `hash`

`inspect` prints them, so that you can compute them again. Here a mapping's key is in the calldata, and the slot is its hash:

```console
$ ethm show 0x07a7e371178afbdd6ad7af680ab388a7602e0485b65537326dc59f8aeffd201a
hoodi block 4,317,229 tx 40 @tx3 · 2 writes · named 2 (100%) located 0 (0%) dark 0 (0%) · checked · not final
0x22a1…df1c @c4  EEZ  2 writes
  @w4  tx 40  verificationByRollup[1].lastVerifiedBlock  4,317,222 → 4,317,229  chain hash build
  @w5  tx 40  rollups[1].root  0x9ca1…5169 → 0xde61…f13d  chain hash build
$ ethm inspect @w4
@w4 · hoodi block 4,317,229 0x8e84bacaef2e03f4c2af550d9d534585c7f31cb32de5a11e234850826a25d377 · checked · not final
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

## When the chain contradicts a layout

A value that cannot be of its type, or a slot a layout says is empty, takes that entry out of the answer: its writes go back to located or dark, a `!!` line says why, and the exit code is 4.
