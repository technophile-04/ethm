# JSON, exit codes and events

`--json` prints one object. It is never cut, whatever `--max-chars` says.

- `ok` is false when there is an `error` with a `code`, a `message` and a `hint`. A failed `--strict` keeps `data` beside the error.
- Decoded integers are decimal strings. Addresses, hashes, slots and raw words are `0x` hex.
- Text that came from the chain has `"untrusted": true` beside it.

```console
$ ethm inspect @w900 --json
{"error":{"code":"usage","hint":"ethm <command> --help","message":"no handle @w900 in this session: show, tail and diff print the ones there are"},"ok":false}
```

## Exit codes

| Code | Meaning | What to do |
| --- | --- | --- |
| 0 | The answer is complete | |
| 1 | A bug, or the daemon did not start | Read the message |
| 2 | The question is wrong | Read the hint |
| 3 | `--strict` failed | The data is printed. Decide. |
| 4 | A check failed, a layout is contradicted, or a slot has another name | Do not use the value |
| 5 | The node does not have it, or was not reached | Another `--rpc`, or a newer block |
| 6 | The handle is gone: `ref_expired`, `ref_reorged` | Run `tail`, use the new handle |

## Following the chain

`ethm tail --follow --json` prints one object per line, each with a `type`, and flushes after every block. It ends without an error when the reader closes the pipe.

| `type` | When |
| --- | --- |
| `block` | A new block, with its counts by class |
| `upgrade` | A contract you follow runs other code from here on |
| `write` | A write, with its handle in `ref` |
| `contradiction` | A write shows a layout wrong |
| `reorg` | Blocks after `ancestor` were undone. Drop what you took from them. |
| `skipped` | Blocks since your last look that were too many to print |
| `error` | The node failed for a moment and the command goes on, or the last line before it ends |
