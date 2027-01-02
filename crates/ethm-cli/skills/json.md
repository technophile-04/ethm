# JSON, exit codes and events

`--json` prints one object. It is never cut, whatever `--max-chars` says. What a node says has the first of these forms, and what is proven has the second. In both:

- `ok` is false when there is an `error` with a `code`, a `message` and a `hint`. A failed `--strict` keeps `data` beside the error. A failed check (exit 4) has no `data`.
- Decoded integers are decimal strings. Addresses, hashes, slots and raw words are `0x` hex.
- Text that came from the chain has `"untrusted": true` beside it, and is cut at 64 characters. Where it was cut, `bytes` has all of a string.
- `refs` holds the handles. In a block with more than 200 writes only the first 200 get one.

## What a node says: every command but `inspect`

- `chain` (an `id` over 2^53 - 1 is a string), `at` (block, hash, time, whether it is final) and `verb` say what was asked, and `trust` what stands behind it: `values` is `rpc`, `proven` or `simulated`, `basis` is the word for the state that a simulation ran on, `names` is the weakest source of a name or null, `archives` has the other nodes that were asked for what this one does not keep, each with whether it `answered`, and `notes` say what the answer goes without.
- `data.kind` is `contract`, `wallet`, `block`, `transaction`, `event`, `calls`, `logs`, `tail`, `diff`, `simulation`, `why` or `source`.
- `show` on several chains has `chains`, with one such object for each, and `ok` is false when one of them failed.
- A `transaction` with `lacks_receipt` is in its block, and the node has no receipt of it: `succeeded` is null. `authorizations` has who signed to run whose code (EIP-7702), and `delegate` the code that the called wallet runs. `storage` of a wallet that runs code, or of a contract, has the `root` and `is_empty`, and is null when the node gives no proof.
- `count` in `logs` is of all that were found, whatever `--top` shows. They are in `events`, in `groups`, or in `net`, by token with `gained` and `lost`. `blocks` has the ones that were read, and `asked_from` where you wanted to start when that was too much. `stopped` says why, when it was the node.
- `blocks` in `tail` leaves out those in which nothing happened, and `range` has all that were read. `is_reorg` says that blocks you saw were undone.
- `changed` in `diff` has each function that returns something else, and `is_compared` is false when the node no longer has the old state. `writes` in both is what the Change Lists say, or null when nobody served them: `blocks` with the count of each in `tail`, and `writes`, `places` and the `named` ones in `diff`. `is_proven` says whether a trusted head commits to them.
- An amount is `{"raw", "decimals", "scaled", "token", "symbol", "untrusted": true}`. It is there only where a rule or `--unit` says of which token a number is, and the number itself is beside it in `value`. `token` is null for the coin of the chain, and `symbol` for one that nobody described.
- `sim` has `transactions`, each with how it `ended`, its `outputs`, `events` and, when it reverted, the `path` of calls down to that. `moved` has what each account gains and loses, and `approvals` who may take what of whom. `writes` is null when only the node ran it, and else has the class of each. `compared.result` is `agree`, `differ` with the `differences`, `only_node` or `only_here` with a `reason`. `stopped` says why one cannot be sent, with what its sender `has` and `needs`.
- `why` has the `moves` of a View by block, and in `gaps` the blocks that the node did not answer for. For a transaction it prints the `transaction` with a `replay`.
- `ended` of a call is `returned`, `reverted` or `no_answer`. A revert is an answer.
- `next` has commands that go on from here, and `left_out` what was cut, or null.

## What is proven

`inspect` prints this form, and so do `show`, `tail` and `diff` with `--writes`, `source` with `--verify`, and `why` of a write or on a chain with Change Lists. `call`, `sim` and `logs` keep the first one when they are proven, and so does `inspect` of an event. A later version prints all of it in the first form.

- `grades` lists what is proven about a write or a value: `value` is `chain` or `unverified`, and `name` holds any of `build`, `getter` and `tested`.
- `checks` holds each standard event against its writes, and `check_counts` has how many ended which way.
- `trust.problem` is there when no newer head could be trusted, and says why.
- With `--delta`, `since` is where your last look was: `block` is null on the first one, and `reorged` says that its block was undone.
- `ens` has the ENS name that you asked by, with `"checked": false`: a node alone said whose address it is. It is an object for one contract, a list with each `address` in `tail` and in the `view` of `why`, and null or empty without a name. `--strict` exits 3 for it.
- `transactions` of a block in `tail --writes` is null when the block did nothing to the contracts you named.

```console
$ ethm inspect @w900 --json
{"error":{"code":"usage","hint":"ethm <command> --help","message":"no handle @w900 in this session: show, call, sim, logs, tail, diff and why print the ones there are"},"ok":false}
```

## Views

`why` for a View has its value in `answer`, all it read in `reads`, and in `moves` each block that moved it. A step of a move has a `cause`: `writes`, with the `idx`, the `transaction` and the `fact_ids` of its `facts`; `clock`; or `fork`, when the rules of the EVM changed. `idx` is the block access index: 0 is before the first transaction, and transaction `n` is `n + 1`. A move whose `steps` is null did happen, and nothing says why.

## Exit codes

| Code | Meaning | What to do |
| --- | --- | --- |
| 0 | The answer is complete | |
| 1 | A bug in `ethm` | Read the message |
| 2 | The question is wrong | Read the hint |
| 3 | `--strict` failed | The data is printed. Decide. |
| 4 | A check failed, a layout is contradicted, a slot has another name, or the head is not signed as it must be | Do not use the value |
| 5 | The node does not have it or was not reached, or the daemon did not start | Read the hint: another `--rpc`, or a newer block |
| 6 | The handle is gone: `ref_expired`, `ref_reorged` | Run `tail`, use the new handle |

## Following the chain

`ethm tail --follow --json` prints one object per line and flushes after each. It ends without an error when the pipe is closed. Each object is an answer as above, about the blocks that came since the one before. With `--writes` each has a `type` instead:

| `type` | When |
| --- | --- |
| `block` | A new block, with its counts by class, and in `ens` the names you asked by |
| `upgrade` | A contract you follow runs other code from here on |
| `write` | A write, with its handle in `ref` |
| `reorg` | Blocks after `ancestor` were undone. Drop what you took from them. |
| `skipped` | Blocks since your last look that were too many to print |
| `problem` | The head has a problem, or `null`: it has none any more |
| `error` | The node failed for a moment and the command goes on, or the last line before it ends. A block that fails a check, or shows a layout wrong, is not printed: `error` comes in its place and the exit code is 4. |
