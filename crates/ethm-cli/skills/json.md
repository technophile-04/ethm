# JSON, exit codes and events

`--json` prints one object. It is never cut, whatever `--max-chars` says. `show` and `call` have the first of these forms, and what is proven has the second. In both:

- `ok` is false when there is an `error` with a `code`, a `message` and a `hint`. A failed `--strict` keeps `data` beside the error. A failed check (exit 4) has no `data`.
- Decoded integers are decimal strings. Addresses, hashes, slots and raw words are `0x` hex.
- Text that came from the chain has `"untrusted": true` beside it, and is cut at 64 characters. Where it was cut, `bytes` has all of a string.
- `refs` holds the handles. In a block with more than 200 writes only the first 200 get one.

## What a node says: `show` and `call`

- `chain` (an `id` over 2^53 - 1 is a string), `at` (block, hash, time, whether it is final) and `verb` say what was asked, and `trust` what stands behind it: `values` is `rpc`, `names` is the weakest source of a name or null, and `notes` say what the answer goes without.
- `data.kind` is `contract`, `wallet`, `block`, `transaction` or `calls`.
- An amount is `{"raw", "decimals", "scaled", "token", "symbol", "untrusted": true}`. It is there only where a rule or `--unit` says of which token a number is, and the number itself is beside it in `value`. `token` is null for the coin of the chain, and `symbol` for one that nobody described.
- `ended` of a call is `returned`, `reverted` or `no_answer`. A revert is an answer.
- `next` has commands that go on from here, and `left_out` what was cut, or null.

## What is proven

The other commands print this form, and so does `show` with `--writes` or `--check-slot`, or where `--verify` could prove it. A later version prints it in the first form too.

- `grades` lists what is proven about a write or a value: `value` is `chain` or `unverified`, and `name` holds any of `build`, `getter` and `tested`.
- `checks` holds each standard event against its writes, and `check_counts` has how many ended which way.
- `trust.problem` is there when no newer head could be trusted, and says why.
- With `--delta`, `since` is where your last look was: `block` is null on the first one, and `reorged` says that its block was undone.
- `transactions` of a block in `tail` is null when the block did nothing to the contracts you named.

```console
$ ethm inspect @w900 --json
{"error":{"code":"usage","hint":"ethm <command> --help","message":"no handle @w900 in this session: show, call, tail, diff and why print the ones there are"},"ok":false}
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

`ethm tail --follow --json` prints one object per line, each with a `type`, and flushes after every block. It ends without an error when the reader closes the pipe.

| `type` | When |
| --- | --- |
| `block` | A new block, with its counts by class |
| `upgrade` | A contract you follow runs other code from here on |
| `write` | A write, with its handle in `ref` |
| `reorg` | Blocks after `ancestor` were undone. Drop what you took from them. |
| `skipped` | Blocks since your last look that were too many to print |
| `problem` | The head has a problem, or `null`: it has none any more |
| `error` | The node failed for a moment and the command goes on, or the last line before it ends. A block that fails a check, or shows a layout wrong, is not printed: `error` comes in its place and the exit code is 4. |
