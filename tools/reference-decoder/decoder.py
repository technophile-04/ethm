"""Produce canonical Format 1 bytes, without calling ethm."""

import argparse
import json
import sys
from pathlib import Path

from events import checks
from paths import hint_path, located, position
from search import Block, search
from wire import digest, number, raw, rlp


def optional(x):
    return [] if x is None else [x]


def stream(d):
    block = Block(d)
    prior = {(raw(a), number(s)): number(v) for a, s, v in d.get("prior", [])}
    code = {raw(a): raw(c) for a, c in d.get("code", [])}
    hints = {}
    for slot, value in d.get("hints", []):
        s = number(slot)
        path = hint_path(value)
        if position(path) != s or s in hints:
            raise ValueError("invalid Key Hint")
        hints[s] = path
    paths = search(block, code)
    supplied = set()
    for a, s in block.targets:
        if s in hints:
            paths[a, s] = hints[s]
            supplied.add((a, s))
    layouts = []
    names = {}
    if d.get("layouts"):
        from layouts import decorate

        layouts, names = decorate(block, d["layouts"], paths, supplied, prior)
    final_paths = {}
    facts = []
    counts = [0, 0, 0, 0]
    for a, slots, _, balances, nonces, codes in block.changes:
        for tag, rows in enumerate((balances, nonces, codes), 1):
            old = None
            for i, new in rows:
                if tag == 3:
                    new = int.from_bytes(digest(new), "big")
                facts.append(
                    [block.coord + [i], a, new, optional(old), block.grade, [tag]]
                )
                if tag != 3:
                    old = new
        for s, rows in slots:
            old = prior.get((a, s))
            for i, new in rows:
                path = paths.get((a, s))
                origin = (
                    2
                    if (a, s) in supplied
                    else int(bool(path and any(st[0] == 0 for st in path[1])))
                )
                path, origin, naming, unexplained = names.get(
                    (a, s, i), (path, origin, None, (old or 0) ^ new)
                )
                final_paths[i, a, s] = path
                kind = [0, s, optional(path), [origin], optional(naming), unexplained]
                facts.append(
                    [block.coord + [i], a, new, optional(old), block.grade, kind]
                )
                counts[0] += 1
                counts[
                    1
                    if naming and naming[1] and not unexplained
                    else 2
                    if located(path)
                    else 3
                ] += 1
                old = new
    facts.sort(key=lambda f: (f[0][3], f[1], f[5][:2]))
    priors = [
        sorted((a, s, v) for (a, s), v in prior.items()),
        sorted((a, digest(c)) for a, c in code.items()),
    ]
    roots = [digest(rlp(x)) for x in [sorted(layouts), sorted(hints.items()), priors]]
    return rlp(
        [
            [
                1,
                *block.coord,
                block.grade,
                block.change_hash,
                *roots,
                counts,
                checks(block, final_paths),
            ],
            facts,
        ]
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("file", type=Path)
    parser.add_argument(
        "--rlp", action="store_true", help="write raw bytes instead of the hash"
    )
    args = parser.parse_args()
    try:
        data = stream(json.loads(args.file.read_bytes()))
    except (ValueError, KeyError, TypeError, IndexError, OverflowError) as error:
        parser.error(str(error))
    if args.rlp:
        sys.stdout.buffer.write(data)
    else:
        print("0x" + digest(data).hex())
