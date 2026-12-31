"""Profile 1. A stage can only read places remembered before it started."""

from collections import defaultdict
from itertools import chain

from paths import (
    FIXED,
    MOD,
    NAMES,
    ROOTS,
    SPAN,
    fixed,
    hashed,
    offset,
    position,
    rank,
    word,
)
from wire import (
    change_bytes,
    change_list,
    check_trie,
    digest,
    header,
    logs,
    number,
    raw,
    receipt,
    transaction,
    uint,
)


def distinct(seq):
    return list(dict.fromkeys(seq))


def words(data, count):
    return [data[i : i + 32] for i in range(0, min(len(data) - 31, 32 * count), 32)]


def constants(code):
    result = []
    i = 0
    while i < len(code) and len(result) < 16:
        op = code[i]
        i += 1
        if 96 <= op <= 127:
            size = op - 95
            if size == 32 and i + 32 <= len(code):
                n = int.from_bytes(code[i : i + 32], "big")
                if n >= 1 << 128 and n.bit_count() < 192 and n not in result:
                    result.append(n)
            i += size
    return result


class Keys:
    def __init__(self, block, i, tx, events):
        calldata = raw(tx["input"])
        args = calldata[4:]
        writers = block.writers[i]
        named = list(block.nonces[i])
        if tx["to"]:
            named.append(raw(tx["to"]).rjust(32, b"\0"))
        data = []
        own_topics = []
        own = []
        seeds = {}
        hashes = []
        texts = []
        for a, topics, payload in events:
            named.extend([a.rjust(32, b"\0"), *topics[1:]])
            chunk = words(payload, 16)
            data.extend(chunk)
            if a in writers:
                own_topics.extend(topics[1:])
                own.extend(chunk)
                for key in topics[1:] + chunk:
                    n = int.from_bytes(key, "big", signed=True)
                    if 256 <= abs(n) <= 8388607 and (len(seeds) < 4 or n in seeds):
                        seeds.setdefault(n, set()).add(a)
            if len(payload) > 32:
                hashes.append(digest(payload))
            hashes.extend(
                digest(payload[j : j + 64])
                for j in range(0, min(512, len(payload) - 63), 64)
            )
        named = distinct(named)
        data = distinct(data + words(args, 64))
        packed = calldata[:4096]
        # Search by position, including unaligned and overlapping addresses.
        shown = data + [
            packed[j : j + 20].rjust(32, b"\0")
            for j in range(len(packed) - 19)
            if packed[j : j + 20] in block.accounts
        ]
        shown.extend(block.changed[i])
        shown.extend(block.values[i][:32])
        shown.extend([*block.clock, word(i - 1)])
        parts = []
        for key in data:
            n = int.from_bytes(key, "big")
            if n >> 160:
                parts.extend(
                    [
                        word(n >> 96),
                        word(n % (1 << 160)),
                        word(n >> 128),
                        word(n % (1 << 128)),
                    ]
                )
            parts.extend(word(n >> k) for k in (8, 64) if n >> k)
        for payload in [e[2] for e in events] + [args]:
            for j, w in enumerate(words(payload, 64)):
                size = int.from_bytes(w, "big")
                start = (j + 1) * 32
                if 1 <= size <= 256 and start + size <= len(payload):
                    texts.append(payload[start : start + size])
        self.texts = distinct(texts)[:4]
        if len(args) > 32:
            hashes.append(digest(args))
        hashes.extend(
            digest(args[j : j + 64]) for j in range(0, min(512, len(args) - 63), 32)
        )
        hashes.extend(map(digest, self.texts))
        topics = distinct(named[:2] + own_topics)
        self.seeds = seeds
        named_set = set(named)
        self.classes = {
            "Named": named,
            "Shown": [k for k in distinct(shown) if k not in named_set],
            "Parts": distinct(parts),
            "Hashes": distinct(hashes),
            "OwnTopics": topics,
            "Own": distinct(topics + own + [a.rjust(32, b"\0") for a in writers]),
            "Clock": block.clock,
            "Untied": block.untied,
            "Accounts": block.account_words,
        }

    def keys(self, spec):
        out = []
        for part in spec.split():
            name, _, limit = part.partition(":")
            n = int(limit) if limit else None
            if name == "Small":
                out.extend(map(word, range(n)))
            elif name == "Near":
                out.extend(
                    word((s + d) % MOD) for s in self.seeds for d in range(-n, n + 1)
                )
            else:
                out.extend(self.classes[name][:n])
        return distinct(out)


class Block:
    def __init__(self, d):
        h = header(raw(d["header_rlp"]), raw(d["block_hash"]))
        self.coord = [d["chain_id"], uint(h[8]), raw(d["block_hash"])]
        self.clock = [word(uint(h[n])) for n in (8, 11)]
        data = change_bytes(d["change_list"])
        self.changes = change_list(data, h)
        self.change_hash = digest(data)
        self.grade = [int(len(h) <= 21)]
        txs, receipts = d["transactions"], d["receipts"]
        for tx in txs:
            chain_id = tx.get("chainId")
            if chain_id is not None and number(chain_id) != d["chain_id"]:
                raise ValueError("transaction chain id")
            # Protected legacy transactions encode the id in v even if
            # the client omits the separate chainId field.
            v = number(tx["v"]) if number(tx["type"]) == 0 else 0
            if v >= 35 and (v - 35) // 2 != d["chain_id"]:
                raise ValueError("transaction chain id")
        check_trie(list(map(transaction, txs)), h, "transactions")
        check_trie(list(map(receipt, receipts)), h, "receipts")
        if len(txs) != len(receipts):
            raise ValueError("receipt count")
        self.events = {i: logs(r) for i, r in enumerate(receipts, 1)}
        self.accounts = set()
        self.untied = []
        self.touched = defaultdict(set)
        self.writes = defaultdict(set)
        self.targets = defaultdict(set)
        self.writers = defaultdict(list)
        self.values = defaultdict(list)
        self.nonces = defaultdict(list)
        self.changed = defaultdict(list)
        for a, slots, reads, balances, nonces, codes in self.changes:
            self.accounts.add(a)
            addr = a.rjust(32, b"\0")
            if not (slots or balances or nonces or codes):
                self.untied.append(addr)
            self.touched[a].update(reads)
            for i, _ in nonces:
                self.nonces[i].append(addr)
            changed = {i for i, _ in balances + codes}
            for s, rows in slots:
                self.touched[a].add(s)
                for i, v in rows:
                    self.writes[i, a].add(s)
                    self.values[i].append(word(v))
                    changed.add(i)
                    if s >= FIXED:
                        self.targets[a, s].add(i)
                        if a not in self.writers[i]:
                            self.writers[i].append(a)
            for i in changed:
                self.changed[i].append(addr)
        self.untied.sort()
        self.account_words = [a.rjust(32, b"\0") for a in sorted(self.accounts)]
        self.keys = {i: Keys(self, i, t, self.events[i]) for i, t in enumerate(txs, 1)}


# Start, followed by one key list per mapping level.
STAGES = [
    ("Roots",),
    ("0:64",),
    ("0:16+", "Named:512 Small:256"),
    ("16:320", "Named:512 Small:16"),
    ("0:32+", "Shown:512"),
    ("0:16", "Parts:512 Hashes:256"),
    ("0:64", "Text"),
    ("Inside:24",),
    ("Inside:8", "Own:32 Clock Small:16"),
    ("0:16+", "Own:12", "Own:12 Clock"),
    ("0:16", "Near:64"),
    ("Inside:6", "Near:128"),
    ("0:4", "Named:6", "Named:6", "Named:6"),
    ("0:16", "Own:32", "Own:32 Clock"),
    ("0:8", "Near:256"),
    ("0:6", "OwnTopics:8", "Parts:512 Shown:512"),
    ("0:12", "Named:24", "Named:24"),
    ("0:12", "OwnTopics:5", "Untied:512"),
    ("0:32", "Named:512 Shown:512 Small:16"),
    ("0:64", "Text"),
    ("Inside:8", "Own:16 Small:16"),
    ("0:32", "OwnTopics:8", "OwnTopics:8"),
]
CODE = [
    ("Code:4", "Named:512 Shown:512 Small:16"),
    ("Code:4", "Own:12", "Own:12 Clock"),
    ("Code:4",),
    STAGES[7],
    STAGES[8],
]


def search(block, code):
    # A hit reaching a touched slot must share its 24-bit bucket or the preceding one.
    buckets = defaultdict(list)
    for a, slots in block.touched.items():
        for s in slots:
            if s >= FIXED:
                for b in (s >> 24, (s >> 24) - 1):
                    buckets[b].append((a, s))
    placed = {}
    places = {}
    all_tx = set(block.keys)

    def run(stage, start, *specs):
        order = int(18 <= stage < 22)
        active = defaultdict(set)
        for (a, s), indices in block.targets.items():
            if (a, s) not in placed:
                active[a].update(indices & all_tx)
        running = all_tx if stage < 3 else set().union(*active.values())
        hits = []

        def record(h, path, txs, owners):
            touched = [(a, s) for a, s in buckets.get(h >> 24, ()) if h <= s < h + SPAN]
            if touched:
                hits.append((-h, rank(path), path, txs, touched, owners))

        def starts():
            if start == "Roots":
                for root in ROOTS:
                    yield (root, []), running, None
                return
            source, limit = start.rstrip("+").split(":")
            n = int(limit)
            if source == "Code":
                for a in active:
                    for k in constants(code.get(a, b"")):
                        for j in range(n):
                            yield fixed((k + j) % MOD), active[a], {a}
            elif source == "Inside":
                counts = defaultdict(int)
                for h, (path, txs, owners) in sorted(places.items()):
                    active_owners = owners & active.keys()
                    if not active_owners:
                        continue
                    use = txs
                    if specs:
                        if (
                            next((s[3][0] for s in path[1] if s[0] == 0), order)
                            != order
                        ):
                            continue
                        use = set()
                        for i in txs & running:
                            if counts[i] >= 64 or not any(
                                i in active[a] for a in active_owners
                            ):
                                continue
                            if specs[0].startswith("Near") and not any(
                                owners & emitters
                                for emitters in block.keys[i].seeds.values()
                            ):
                                continue
                            counts[i] += 1
                            use.add(i)
                    if use:
                        for j in range(n):
                            yield offset(path, j), use, owners
            else:
                for j in range(int(source), n):
                    yield fixed(j), running, None
                if start.endswith("+"):
                    for path in NAMES:
                        yield path, running, None

        def mapping(p, path, levels, txs, owners):
            for key in levels[0]:
                h = hashed(p + key if order else key + p)
                if len(levels) == 1 and h >> 24 not in buckets:
                    continue
                next_path = path[0], path[1] + [(0, key, [0], [order])]
                if len(levels) == 1:
                    record(h, next_path, txs, owners)
                else:
                    mapping(word(h), next_path, levels[1:], txs, owners)

        levels = (
            {i: [block.keys[i].keys(s) for s in specs] for i in running}
            if specs and specs != ("Text",)
            else {}
        )
        for path, txs, owners in starts():
            p = position(path)
            if start == "Roots":
                record(p, path, txs, owners)
            elif not specs:
                record(hashed(word(p)), (path[0], path[1] + [(1,)]), txs, owners)
            elif specs == ("Text",):
                for i in txs:
                    for key in block.keys[i].texts:
                        step = (0, key, [1 + order], [order])
                        next_path = path[0], path[1] + [step]
                        record(position(next_path), next_path, {i}, owners)
            elif stage == 2:
                keys = set(chain.from_iterable(levels[i][0] for i in txs)) or set(
                    map(word, range(256))
                )
                for key in keys:
                    h = hashed(key + word(p))
                    if h >> 24 in buckets:
                        record(
                            h,
                            (path[0], path[1] + [(0, key, [0], [0])]),
                            {i for i in txs if key in levels[i][0]},
                            owners,
                        )
            else:
                for i in txs:
                    mapping(word(p), path, levels[i], {i}, owners)
        for neg, _, path, txs, touched, allowed in sorted(
            hits, key=lambda hit: hit[:2]
        ):
            _, seen, owners = places.setdefault(-neg, (path, set(), set()))
            seen.update(txs)
            for a, s in touched:
                # Later Inside stages can start from any account in reach.
                owners.add(a)
                if allowed is not None and a not in allowed:
                    continue
                target = (a, s)
                if target in block.targets and (
                    stage < 3 or txs & block.targets[target]
                ):
                    placed.setdefault(target, offset(path, s + neg))

    for stage, rule in enumerate(STAGES + (CODE if code else [])):
        if len(placed) == len(block.targets):
            break
        run(stage, *rule)
    return placed
