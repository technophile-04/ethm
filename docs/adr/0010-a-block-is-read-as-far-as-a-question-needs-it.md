# A block is read as far as a question needs it

A question about one contract used to fetch and search whole blocks, one request after another. Most of that work was for other contracts. This decision says what may be left out, and why the answer is still the same one.

**A block has two tiers.** `Listed` is the header and its Change List. The header commits to the list, so the two prove what the block did not touch, and nothing else is fetched for a block that did nothing to the contract asked about. `Block` adds the transactions and the receipts. It is read when a write has to be named, and when the header's log filter does not rule out a log of the contract. A header that commits to no list proves nothing about one, so there the whole block is always read.

**A search can stop early for some accounts.** `prepare_for` runs the same stages as `prepare`, and stops when the writes of the accounts in scope have a place. No stage takes a place back, so each of them has the place that the whole search gives it. The scope is the accounts asked about and every account with a layout, because a write of one can take a name away from another. The result is an `AccountFacts` and never a Stream: it has no header and no encoding. Format 1 does not change.

**A backend can be asked for several things at once.** `StateBackend::fetch_batch` takes a list and gives one answer for each. It has a default that asks one by one, so a recording and a test double need nothing. `State` checks each answer as if it had come alone. The live node puts them into JSON-RPC batches, and asks one by one from then on when a node refuses those.

**What is known has one owner.** A value can be proven at the head before the blocks that lead there are read, or after. `Known` joins the two in either order. So the state some blocks back is asked for only when a block since then wrote it.

**A checkpoint is kept with its committee.** ADR 0007 keeps the final block of the last run. Its hash alone was no use once the beacon node had dropped the committee of that block. The committee is on disk now too, and it is checked against the hash like one that was just fetched. When a node does not have the committee of a checkpoint, a checkpoint service is asked for a newer one. When there is none at all, that is remembered for some seconds, because one question asks for the head many times.

## Considered Options

- **A stream for one account.** It would need its own format and its own hash, and somebody could take it for the block's.
- **Trying fewer keys for one account.** The stages share limits between accounts, so that could give a write another place than the whole search does.
- **Asking the node which blocks touched a contract**, with `eth_getLogs`. Nothing checks what it leaves out.
- **An async runtime for the requests.** ADR 0007 still holds. One batch replaces most of what would have run at the same time.

## Consequences

- `transactions` is null in `tail --json` for a block that did nothing to the contracts asked about.
- A question that needs no old state is answered by a node that keeps none, where it ended in "not available" before.
- Source is asked for by address before the code hash is proven. It is used only when the bytecode in it hashes to the code that is proven to be there.
- Three stored mutants hold these rules: `scope-without-the-other-accounts-of-a-layout`, `state-proven-before-its-block` and `trial-starts-where-the-last-ended`.
