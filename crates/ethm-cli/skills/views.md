# Views: what a contract says of itself, and why that moved

A stored number is not always the meaning. A token can keep shares and compute the balance, a price can come from three contracts, a reward can grow with the clock. A View asks the contract's own function. `ethm` runs it here, on state checked against the block header, and writes down everything it read. So when the answer moves, `why` knows which writes moved it.

The examples run on a recorded stretch of Hoodi: `ETHM_NETWORK=hoodi ETHM_RPC_HOODI=fixture:fixtures/chains/hoodi-views`.

## Two kinds of answer

On a chain whose headers commit to Change Lists, as Hoodi here, `why` runs the function on checked state and names the writes. On any other chain it says what a node says: the blocks of `--last 10` that moved the answer, with the events beside each. An event beside a move is not called its cause. `--verify` asks for the first kind, and `call --verify` proves one value with no history.

A transaction that reverted has a reason too: `why <tx>` has the calls down to the one that failed.

## Ask

`ethm why <contract> <function> [args...]`. A name is enough when the source is verified. Otherwise give the signature as `cast` takes it, in quotes: `'balanceOf(address)(uint256)'`. An argument can be a handle such as `@c1`, an ENS name or a label.

```console
$ ethm why 0x79a6e25e15181f8593b6f0c77e63665429d39312 balanceOf 0x1b4b1811f172ef5c313228a1046f0264bc361c8c --block 4320590
hoodi 0x79a6…9312 @c1 ERC20Token at block 4,320,590 · checked
balanceOf(0x1b4b…1c8c) @v1  546,616,679,280,768  view chain · reads 1 slot in 1 account
block 4,320,590
  tx 6 @tx1  478,581,622,435,859 → 546,616,679,280,768
    @w1 _balances[0x1b4b…1c8c]  478,581,622,435,859 → 546,616,679,280,768  chain hash build
```

The answer names the block, then the value with what it read, then what moved it in that block.

- `view chain`: the function ran here, and the header vouches for every slot, balance, code and block field it read.
- `view`: it ran here, and something it read is not vouched for.

## Ask again

`@v1` is that View from now on. `why @v1` says what moved it since this session last saw it. Blocks that wrote to nothing it reads are skipped, which changes no answer.

```console
$ ethm why @v1
hoodi 0x79a6…9312 @c1 ERC20Token at block 4,320,596 · checked · not final
balanceOf(0x1b4b…1c8c) @v1  136,035,798,765,384  view chain · reads 1 slot in 1 account
block 4,320,594
  tx 1 @tx2  546,616,679,280,768 → 68,035,056,844,909
    @w2 _balances[0x1b4b…1c8c]  546,616,679,280,768 → 68,035,056,844,909  chain hash build
block 4,320,596
  tx 8 @tx3  68,035,056,844,909 → 136,035,798,765,384
    @w3 _balances[0x1b4b…1c8c]  68,035,056,844,909 → 136,035,798,765,384  chain hash build
```

The steps join up: each starts where the one before ended, and each is the function's real answer at that point. No transaction is run again.

## Ask about a write

```console
$ ethm why @w2
hoodi block 4,320,594 tx 1 @tx2 · checked · not final
write @w2 0x79a6…9312 @c1 ERC20Token
  _balances[0x1b4b…1c8c]  546,616,679,280,768 → 68,035,056,844,909  chain hash build
from   0xad09…79ae @c2, who signed it
calls  0x1b4b…1c8c @c3 function 0x0982d5b0, which no verified ABI names, with 324 bytes
logs   log 0 Transfer matched
```

It says who sent the transaction, what they called, and whether the standard event for that slot agrees with it.

## When the clock moves it

A function that reads the block time moves in every block, with no write at all. That is a step of its own, `clock`, and it comes before the writes of the block:

```console
$ ethm why 0xca11bde05977b3631167028862be2a173976ca11 'getCurrentBlockTimestamp()(uint256)' --block 4320590
hoodi 0xca11…ca11 @c4 at block 4,320,590 · checked
getCurrentBlockTimestamp() @v2  1,798,667,268  view chain · reads 0 slots in 1 account, block time
block 4,320,590
  clock  1,798,667,256 → 1,798,667,268  block time
$ ethm why @v2
hoodi 0xca11…ca11 @c4 at block 4,320,596 · checked · not final
getCurrentBlockTimestamp() @v2  1,798,667,340  view chain · reads 0 slots in 1 account, block time
blocks 4,320,591..4,320,596  only the clock moved it
  clock  1,798,667,268 → 1,798,667,340
```

## When nothing says why

- `nothing here says why`: the value did change and no block that could be read explains it. The `note` line says what was missing. It names no cause, because it would be a guess.
- `reverts with …`: the function refused. That is an answer, and it is followed like any other.
- `!! reorg`: the block of the last look was undone. The View starts over from the last block that both chains have.
<!-- full -->

## What a View is

The contract, the calldata, the zero address as the caller, no value and 50 million gas. Code can read its caller, so a function that answers only its owner answers nobody here.

`--all` lists every slot it read. `--json` has the whole Read Set, both values of each step in full, and the `fact_ids` behind it.

## Names from getters

`show` asks a token for `decimals()` and `symbol()` and prints them on the `token` line, as what the contract calls itself. Anybody can call a token anything.

A public function names a slot only when it returns that slot unchanged, whatever the slot holds and however the other slots it reads are changed. That earns the `getter` grade. A function that computes its answer stays a View: on mainnet block 26,745,932 stETH's `balanceOf` read 8 slots in 4 accounts, and no one of them is the balance.
