# A simulation compares the node with a local run

This amends [ADR 0008](0008-a-view-is-one-call-and-its-causes-are-runs-at-real-points.md), by which nothing here ran a transaction. That is still so for a **View**. `sim` answers another question: what a transaction would do, before somebody signs it.

**Two runs, and each says what it knows best.** The node runs the transactions with `eth_simulateV1`. It has the rules of its own chain, and it says how each ends, what it emits and which ETH moves. The local EVM runs the same transactions on the same block. It says what a node leaves out: every storage slot that is written, what was hashed on the way to it, and the calls down to the one that reverted. Both get the same block, the same clock and the same gas, and `sim` never signs or sends anything.

**The two are compared, and every difference is printed.** They have to agree on whether each transaction succeeds, on the bytes it returns or reverts with, on its events and on what the accounts gain and lose. Each of these that differs is a line that starts with `!!` and has both sides. With `--strict` the answer is refused with exit 3. One of the two is wrong then, and there is no rule that says which. So both are printed, and none of it is smoothed over. All of these are compared, whatever the others came to: that one run reverts does not hide what else is different.

A node can say one move of ETH twice, in the logs of its EVM and in its trace. The two are one move only when sender, receiver and amount are the same. Otherwise both count, and the sums differ.

Gas is not compared. Clients count what is free in their own ways, and a difference there would be on every answer and mean nothing.

**Writes get their names in the way that writes of a block do.** The slots that changed become a **Change List** that no header commits to, and what was hashed becomes its **Key Hints**. The kernel decodes both as for any other block, so a **Slot Path** is checked by its hash and a write that nothing explains is a **Dark Write**. The card counts the writes that have a proven name and those that do not, and `inspect` has the class of each, its slot with every step to it, and the block, the node and the source of each name. There is no second decoder. Its **Facts** never have the grade `chain`, because the block does not exist.

**Where there is only one run, the answer says so.**

| Case | What runs |
| --- | --- |
| Mainnet, Sepolia, Hoodi or a local chain | Both. |
| Another chain, such as Base | The node alone. Its rules for fees and system contracts are not in the local EVM, so there are no storage writes, and a line says that. |
| A node without `eth_simulateV1` | The local EVM alone, on a chain with Ethereum's rules. |
| Neither | Exit 5. |

**With `--verify` the local run is the one that is shown.** It starts from state that was proven, and the badge says `simulated on proven state`. Otherwise it says `simulated on rpc state`. The node's run is still compared with it. Nothing else that a node says goes into that answer: the price of gas comes from the checked header, and an amount of a token is printed as the whole number it is, because its decimals are only told. The word stays `simulated` in both cases, since a transaction that was never sent is not a fact of a chain ([ADR 0015](0015-the-trust-badge-is-two-claims-and-the-weakest-value-word-wins.md)). `--strict` takes the first and turns down the second. An ENS name anywhere in the question makes it the second as well: which address it stands for is what a node says. A handle keeps the names that it came from, so asking again by `@s1` or `@v1` does not change that.

**A transaction that reverted is explained by the same run.** `show` and `why` run it again on the state before its block. That is not the state it saw: the transactions before it in the block are missing. So the answer says which state it was, and when the run succeeds there, it says that and that no reason is known.

**An override is an assumption, and the answer says how many it has.** A balance, a slot or code can be set for the run. So can what a getter returns, if it is a getter by the test of [ADR 0013](0013-a-contract-nothing-describes-is-asked-for-its-own-getters.md). A function that computes its result has no slot to set, and the question is refused with exit 2 and a word about `slot:`. A contract that is given other code loses its layout, its ABI and its decimals for that question: they were known of the code that it no longer runs.

## Considered Options

- **The node alone.** It is one request. It says nothing about storage, so an approval that a contract hides from its events would not be seen, and nobody would check the node.
- **The local EVM alone.** It would be one engine to explain. It is wrong on chains with other rules, and a mistake of ours would look like a fact.
- **`debug_traceCall` for the writes and the calls.** Most public nodes refuse it.
- **A service that simulates.** It needs a key, and it sees what somebody is about to sign.
- **Showing one run and leaving a difference to a flag.** Whoever needs to know would be the one who did not ask.

## Consequences

- A simulation is about one block. The next one can be different, and the answer names the block that it ran on.
- What a contract writes to its storage only while the transaction runs, and puts back, is not a write in the answer.
- Approvals are what the events say: the last one of each owner and spender. What a later transfer in the same bundle uses up is not taken off.
- A new fork needs a new version of the EVM before the two runs agree again. The `!!` lines say so on the first day.
