# A contract nothing describes is asked for its own getters

USDT and WETH are the contracts people try first, and both are from before compilers gave storage layouts. A card of them had no name at all until somebody ran `ethm-registry probe` and published a registry. Two decisions follow from trying `ethm` on mainnet with no setup.

**`ethm` runs the getter probe itself.** When a reader names a contract, and neither a given file, a registry nor the compiler describes the code it runs, its public read functions are run on checked state by the rule of ADR 0008. One that returns a slot as it is stored gives that slot its name, with the grade `getter`. What a function computes stays a View, so `balanceOf` of stETH names nothing. The functions tried are those of `rules/getters.txt` and of the verified ABI whose selectors are in the code, and no more than 24.

- It is only done for a contract somebody asked about. The other accounts of a block still have names only from a registry.
- It is run at the block that was asked about, or at the newest one when nodes may not have that state any more. An account that runs other code there is not asked.
- The answer is kept in the daemon by account and code hash, and apart for the time before an ABI was found. One that a node left holes in is used and not kept, so the next question fills them. One in which a call failed is used at other blocks for a minute: a paused contract can say more later, and many have a function that always fails.
- `probe` and the reader share one list of functions and one rule, in `getters.rs`. So `ethm-registry` needs `ethm-views` without its feature `ops` too, which the layers allow. No job is linked into `ethm`.

**Old state has a time limit.** A node can undo a hundred blocks to prove old state, and a public one took 1 to 29 seconds for each proof. A command needs several, one after another, so `--block finalized` was silent for up to 111 seconds. What happens now depends on how far the state is behind the head:

| Blocks behind | A node that is slow | A node that refuses |
| --- | --- | --- |
| 0 to 8 | is waited for | is wrong: every node has this state |
| 9 to 40 | is waited for | `TooOld` |
| over 40 | `TooOld` after 0.8 seconds for the network's default node, or 10 for one that the reader chose | `TooOld` |

`TooOld` is exit 5 with the node to add. It is remembered for 10 seconds, so one command asks once. The time is that of one request, from when it is sent: a node that has all state is asked for more than it takes at one time, and the last requests are not late because of the first.

The 40 blocks are the 32 that a `tail` reads, the state before them, and some for the blocks that come meanwhile. The default node of mainnet answered there in 0.2 to 12 seconds, by which machine was asked, so a short limit would fail a `tail` or a `diff --last 20` at random. A `tail` reads its first block alone, which finds the getters, and then up to six at a time: one after another, 32 such blocks took more than 280 seconds, and at the same time 45 to 117. It refuses state from more than about 128 blocks ago at once.

The limit decides whether there is an answer, and never what it says.

## Considered Options

- **Publishing a registry with the common tokens.** It has to be hosted, and vouched for by a root that a new reader does not have yet.
- **A built-in list of layouts for them.** It would be a per-contract rule in the binary, and it says nothing about the next token.
- **Waiting, with a note on stderr.** An agent does not see it, and its own time limit ends the call with no answer.
- **Following Aragon's proxies, for stETH.** `AppProxyUpgradeable` asks its kernel which code to run, with a call, and the kernel looks in a mapping of its own. No fixed slot of the proxy names the code, so a rule would have to trust a chain of calls. It is described by its own getters alone.
- **Naming the slots of the EIP-4788 and EIP-2935 contracts.** Their slots are positions in a ring and no hash of a key: `(number - 1) % 8191` for EIP-2935, and `timestamp % 8191` and that plus 8191 for EIP-4788. A recipe only makes Key Hints that a hash confirms (ADR 0011), so naming them would need a grade of its own. Their writes stay dark and are counted, and `--strict` fails on a whole block because of them. Name the contracts you care about when a script uses `--strict`.

## Consequences

- The first card of such a contract takes a second or more longer, and those after it do not.
- A recording holds what the getters read at its block.
- Two parallel requests can add to one file of the cache. The store takes a lock for that.
