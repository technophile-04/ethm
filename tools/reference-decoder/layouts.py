"""Layout walks, typed values and the block-wide contradiction pass."""

from collections import defaultdict
from copy import deepcopy

import rfc8785

from paths import (
    MOD,
    ROLES,
    SPAN,
    fixed,
    hashed,
    located,
    offset,
    position,
    rank,
    word,
)
from wire import digest, number, raw


def identity(document):
    return digest(rfc8785.dumps(document))


def envelope_digest(evidence):
    if not evidence:
        return b""
    # Hash the evidence record after resolving its defaults. Only hex fields
    # change case. Labels and source strings must survive byte for byte.
    normalized = deepcopy(evidence)
    for field in ("layout", "code_hash"):
        normalized[field] = normalized[field].lower()
    for field in ("build", "live"):
        if normalized.get(field) is None:
            normalized.pop(field, None)
    if "build" in normalized:
        build = normalized["build"]
        build.setdefault("hand_written", [])
        build["twins"] = [t.lower() for t in build.get("twins", [])]
    for entry in normalized.setdefault("entries", {}).values():
        if entry.get("getter") is None:
            entry.pop("getter", None)
        else:
            getter = entry["getter"]
            getter["selector"] = getter["selector"].lower()
        entry["live"] = {
            "writes": 0,
            "blocks": 0,
            "contradictions": 0,
            "last_block": None,
            **(entry.get("live") or {}),
        }
    contradictions = normalized.setdefault("contradictions", [])
    for record in contradictions:
        record["account"] = record["account"].lower()
        for field in ("slot", "mask"):
            record[field] = hex(number(record[field]))
    if normalized.get("status") != "superseded":
        normalized["status"] = "contradicted" if contradictions else "active"
    return identity(normalized)


def base(entry):
    derivation = entry.get("baseSlotDerivation")
    if not derivation or derivation["scheme"] == "custom":
        if "slot" not in entry:
            raise ValueError("layout entry requires an explicit slot")
        return fixed(number(entry["slot"]))
    scheme = derivation["scheme"]
    if scheme == "erc1967":
        return (1, ROLES.index(derivation["role"])), []
    return ({"erc7201": 2, "keccak256": 3}[scheme], derivation["namespaceId"]), []


def kind(t):
    return ["uint", "int", "address", "bool", "bytes", "string", "length"].index(
        t["decodeAs"]
    )


def width(t):
    return int(t["numberOfBytes"])


def accepts(t, key):
    n = int.from_bytes(key, "big")
    bits = width(t) * 8
    if kind(t) == 1:
        return (
            -(1 << (bits - 1))
            <= int.from_bytes(key, "big", signed=True)
            < 1 << (bits - 1)
        )
    if kind(t) == 3:
        return n < 2
    if kind(t) == 4:
        return not n % (1 << (256 - bits))
    return n < 1 << bits


def whole(t):
    size = 1 << (8 * width(t))
    if kind(t) == 1:
        return [word(n % MOD) for n in range(-size // 2, size // 2)]
    if kind(t) == 3:
        return [word(0), word(1)]
    if kind(t) == 4:
        return [word(n << (256 - width(t) * 8)) for n in range(size)]
    return [word(n) for n in range(size)]


class Layout:
    def __init__(self, parts):
        self.types = {}
        self.entries = []
        self.evidence = {}
        ids = []
        seen = []
        scalars = set()
        for index, (file, evidence) in enumerate(parts):
            file_id = identity(file)
            ids.append(file_id)
            if evidence and raw(evidence["layout"]) != file_id:
                raise ValueError("wrong Layout File for envelope")
            self.evidence[file_id] = evidence or {}
            compiler = file["compiler"]
            vyper = compiler["language"].lower() == "vyper"
            version = compiler.get("version", "").removeprefix("v")
            legacy = vyper and tuple(map(int, version.split("."))) < (0, 2, 13)
            # Type identifiers are local to one file. Include its ordinal in
            # references so lexicographic order still gives the plan order.
            for name, t in deepcopy(file["types"]).items():
                t.update(vyper=vyper, legacy=legacy)
                for field in ("key", "value"):
                    if field in t:
                        t[field] = (index, t[field])
                for m in t.get("members", []) + t.get("bitranges", []):
                    m["type"] = (index, m["type"])
                self.types[index, name] = t
            for entry in file["storage"]:
                t = self.types[index, entry["type"]]
                if t["encoding"] == "inplace":
                    # File-local identifiers and labels can differ between
                    # the proxy and the implementation.
                    scalar = (
                        position(base(entry)),
                        entry.get("offset", 0),
                        vyper,
                        width(t),
                        kind(t),
                        tuple(t.get("enumValues", [])),
                    )
                    if scalar in scalars:
                        continue
                    scalars.add(scalar)
                else:
                    if entry in seen:
                        continue
                    seen.append(entry)
                self.entries.append(
                    dict(entry, type=(index, entry["type"]), source=file_id)
                )
        self.id = ids[0] if len(ids) == 1 else digest(b"".join(ids))
        self.envelope = b"".join(envelope_digest(self.evidence[i]) for i in sorted(ids))
        self.roots = defaultdict(list)
        self.levels = defaultdict(list)
        self.visits = 0
        for e in self.entries:
            for name, delta in self.walk(e["type"], 0, 0):
                if sum(map(len, self.roots.values())) >= 1024:
                    break
                self.roots[name].append(offset(base(e), delta))
        self.visits = 0
        for name, t in sorted(self.types.items()):
            if not self.behind_hash(t):
                continue
            if t["encoding"] == "mapping":
                levels = self.walk(t["value"], 0, 0)
            else:
                levels = self.children(t, 0, 0)
            for child, delta in levels:
                self.levels[name].append((child, delta))
                if len(self.levels[name]) == 1024:
                    break

    def behind_hash(self, t):
        enc = t["encoding"]
        if enc == "mapping":
            return True
        if t["legacy"]:
            return enc in ("inplace_struct", "inplace_array", "bytes")
        return not t["vyper"] and enc in ("dynamic_array", "bytes")

    def stride(self, t):
        if t["legacy"]:
            return 1, 1
        return (width(t) + 31) // 32, 1 if t["vyper"] else max(1, 32 // width(t))

    def array_length(self, t):
        if t["encoding"] == "inplace_array":
            return t["length"]
        if not t["vyper"]:
            return MOD
        stride, _ = self.stride(self.types[t["value"]])
        return (width(t) // 32 - 1) // stride

    def children(self, t, delta, depth):
        for member in t.get("members", []):
            yield from self.walk(
                member["type"], delta + number(member["slot"]), depth + 1
            )
        if t["encoding"] in ("inplace_array", "dynamic_array"):
            stride, pack = self.stride(self.types[t["value"]])
            start = int(t["vyper"] and t["encoding"] == "dynamic_array")
            for i in range(min(16, self.array_length(t))):
                yield from self.walk(
                    t["value"], delta + start + i // pack * stride, depth + 1
                )

    def walk(self, name, delta, depth):
        if depth > 8 or self.visits >= 8192:
            return
        self.visits += 1
        t = self.types[name]
        if self.behind_hash(t):
            yield name, delta
        else:
            yield from self.children(t, delta, depth)

    def grades(self, source, labels):
        build = self.evidence[source].get("build") or {}
        entry = self.evidence[source].get("entries", {}).get(".".join(labels), {})
        live = entry.get("live") or {}
        grades = set()
        if build.get("match") == "exact" and labels[0] not in build.get(
            "hand_written", []
        ):
            grades.add(2)
        if (entry.get("getter") or {}).get("kind") == "identity":
            grades.add(3)
        if (
            live.get("writes", 0) >= 20
            and live.get("blocks", 0) >= 5
            and not live.get("contradictions")
        ):
            grades.add(4)
        return grades

    def fields(self, path):
        # A path's offsets are folded into its root or its last hash.
        root, steps = path

        def descend(name, distance, steps, labels, low, indices, kinds):
            t = self.types[name]
            enc = t["encoding"]
            if distance < 0:
                return
            if enc == "mapping":
                if distance or not steps or steps[0][0] != 0:
                    return
                _, key, [encoding], [order] = steps[0]
                kt = self.types[t["key"]]
                text = kt["encoding"] == "bytes"
                if (
                    order != t["vyper"]
                    or encoding != (1 + order if text else 0)
                    or (not text and not accepts(kt, key))
                ):
                    return
                distance, steps = split(steps[1:])
                yield from descend(
                    t["value"],
                    distance,
                    steps,
                    labels,
                    0,
                    indices,
                    kinds + [[kind(kt)]],
                )
                return
            # Legacy Vyper hashes the entire bytes region, including its head.
            if t["legacy"] and enc == "bytes":
                if distance or not steps or steps[0][0] != 1:
                    return
                distance, steps = split(steps[1:])
                if not steps:
                    value = {"decodeAs": "bytes" if distance else "length"}
                    yield labels, 0, 256, value, indices, kinds
                return
            if enc in ("dynamic_array", "bytes") and not distance and not steps:
                yield (
                    labels,
                    0,
                    256,
                    t if enc == "bytes" and not t["vyper"] else {"decodeAs": "length"},
                    indices,
                    kinds,
                )
                return
            if self.behind_hash(t):
                if distance or not steps or steps[0][0] != 1:
                    return
                distance, steps = split(steps[1:])
            elif enc in ("bytes", "dynamic_array"):
                # Modern Vyper reserves a bounded region including the length.
                if distance == 0 or distance * 32 >= width(t):
                    return
                distance -= 1
            if "members" in t:
                for m in t["members"]:
                    yield from descend(
                        m["type"],
                        distance - number(m["slot"]),
                        steps,
                        labels + [m["label"]],
                        8 * m.get("offset", 0),
                        indices,
                        kinds,
                    )
            elif enc in ("inplace_array", "dynamic_array"):
                item = self.types[t["value"]]
                stride, pack = self.stride(item)
                first = distance // stride * pack
                for j in range(min(pack, self.array_length(t) - first)):
                    yield from descend(
                        t["value"],
                        distance % stride,
                        steps,
                        labels,
                        j * width(item) * 8,
                        indices + [first + j],
                        kinds,
                    )
            elif enc == "bytes" and not steps:
                yield labels, 0, 256, {"decodeAs": "bytes"}, indices, kinds
            elif not distance and not steps:
                if enc == "bitfield":
                    for field in t["bitranges"]:
                        hi, lo = (
                            field["bits"] if "bits" in field else (field["bit"],) * 2
                        )
                        yield (
                            labels + [field["label"]],
                            low + lo,
                            hi - lo + 1,
                            self.types[field["type"]],
                            indices,
                            kinds,
                        )
                else:
                    bits = width(t) * 8
                    if t["vyper"] and kind(t) == 4:
                        low = 256 - bits
                    yield labels, low, bits, t, indices, kinds

        for e in self.entries:
            start = base(e)
            if root[0] and root != start[0]:
                continue
            delta, rest = split(steps)
            distance = position((root, [])) + delta - position(start)
            for item in descend(
                e["type"], distance, rest, [e["label"]], 8 * e.get("offset", 0), [], []
            ):
                yield (*item, e["source"], self.types[e["type"]]["vyper"])

    def naming(self, path, new, old):
        fields = sorted(self.fields(path), key=lambda f: f[1])
        if not fields:
            return None
        changed = (old or 0) ^ new
        covered = overlap = 0
        values = []
        grades = {2, 3, 4}
        entries = set()
        for labels, low, bits, t, _, _, source, vyper in fields:
            entries.add((source, labels[0]))
            mask = (
                MOD - 1
                if vyper and t.get("encoding") == "inplace"
                else ((1 << bits) - 1) << low
            )
            overlap |= mask & covered
            covered |= mask
            grades &= self.grades(source, labels)
            tag, data, valid = read_value(t, low, bits, new, vyper)
            before = []
            if old is not None:
                previous, content, _ = read_value(t, low, bits, old, vyper)
                if previous == tag:
                    before = [content]
            enum = t.get("enumValues", [])
            n = int.from_bytes(data, "big")
            values.append(
                [
                    labels,
                    [tag],
                    low,
                    bits,
                    data,
                    before,
                    [] if old is None else [bool(changed & mask)],
                    valid,
                    [enum[n]] if tag == 0 and valid and n < len(enum) else [],
                ]
            )
        _, _, _, _, indices, kinds, first, _ = fields[0]
        return (
            [
                first,
                [[g] for g in sorted(grades)],
                kinds,
                indices,
                values,
            ],
            changed & (~covered | overlap),
            entries,
        )


def split(steps):
    if steps and steps[0][0] == 2:
        return steps[0][1], steps[1:]
    return 0, steps


def read_value(t, low, bits, value, vyper):
    tag = kind(t)
    n = value >> low & ((1 << bits) - 1)
    data = n.to_bytes((bits + 7) // 8, "big")
    valid = tag != 3 or n < 2
    if vyper and t.get("encoding") == "inplace":
        padded = n << low
        if tag == 1 and n & (1 << (bits - 1)):
            padded |= MOD - (1 << bits)
        valid = valid and value == padded
    if t.get("encoding") == "bytes":
        if n & 1:
            if n >> 1 >= 32:
                return 6, word(n >> 1), True
            return tag, data, False
        length = data[-1] // 2
        if length > 31 or any(data[length:-1]):
            return tag, data, False
        data = data[:length]
    if tag == 5:
        try:
            data.decode()
        except UnicodeDecodeError:
            valid = False
    return tag, data, valid


FIRST = "Named:512 Shown:512 Parts:512 Hashes:256 Near:512 Clock Small:256 Accounts"
INNER = "Own:24 Named:24 Near:64 Clock Small:16"


def guide(layout, block, account):
    targets = {s for a, s in block.targets if a == account}
    txs = tuple(i for i in block.keys if account in block.writers[i])
    if not targets:
        return {}
    buckets = defaultdict(list)
    for slot in targets:
        for b in (slot >> 24, (slot >> 24) - 1):
            buckets[b].append(slot)
    remaining = 4194304
    hits = {}

    def candidates(t, indices, depth):
        # Each result carries two sets of transactions. Descend with the
        # first set on a hit, and with the second even without a hit.
        if width(t) == 1 and kind(t) != 2:
            return [(key, indices, indices) for key in sorted(whole(t))]
        inner = defaultdict(set)
        for i in indices:
            for k in block.keys[i].keys(INNER):
                inner[k].add(i)
        if depth == 1 and width(t) == 2 and kind(t) != 2:
            return [
                (k, indices, tuple(sorted(inner.get(k, ())))) for k in sorted(whole(t))
            ]
        shown = defaultdict(set)
        common = set(block.clock + list(map(word, range(256 if depth == 1 else 16))))
        if depth == 1:
            common.update(block.account_words)
        for k in common:
            shown[k].update(indices)
        for k, txs in inner.items():
            shown[k].update(txs)
        if depth == 1:
            for i in indices:
                for k in block.keys[i].keys(FIRST):
                    shown[k].add(i)
        return [
            (k, tuple(sorted(shown[k])), tuple(sorted(inner.get(k, ()))))
            for k in sorted(shown, key=lambda k: (k in common, k))
            if accepts(t, k)
        ]

    def follow(name, starts, indices, depth):
        nonlocal remaining
        if depth > 4 or not remaining:
            return
        t = layout.types[name]
        order = int(t["vyper"])
        key_type = layout.types[t["key"]] if t["encoding"] == "mapping" else None

        def batches():
            if not key_type:
                yield [(None, indices, indices)]
            elif key_type["encoding"] == "bytes":
                for i in indices:
                    for text in block.keys[i].texts:
                        yield [(text, (i,), (i,))]
            else:
                yield candidates(key_type, indices, depth)

        for keys in batches():
            if not keys:
                continue
            groups = [defaultdict(list), defaultdict(list)]
            stop = False
            for path in starts:
                if len(keys) > remaining:
                    stop = True
                    break
                remaining -= len(keys)
                p = word(position(path))
                for k, shown, inner in keys:
                    if k is None:
                        h, step = hashed(p), (1,)
                    else:
                        enc = 1 + order if key_type["encoding"] == "bytes" else 0
                        key = digest(k) if enc == 2 else k
                        h = hashed(p + key if order else key + p)
                        step = (0, k, [enc], [order])
                    next_path = path[0], path[1] + [step]
                    reached = False
                    for s in buckets.get(h >> 24, ()):
                        if h <= s < h + SPAN:
                            reached = True
                            candidate = offset(next_path, s - h)
                            if next(layout.fields(candidate), None) is not None:
                                item = (-h, rank(candidate), candidate)
                                if s not in hits or item[:2] < hits[s][:2]:
                                    hits[s] = item
                    if (
                        depth < 4
                        and layout.levels[name]
                        and (reached or inner or k is None)
                    ):
                        groups[int(not reached)][shown if reached else inner].append(
                            next_path
                        )
            if stop:
                remaining = 0
                return
            for group in groups:
                for ix, paths in sorted(group.items()):
                    for child, delta in layout.levels[name]:
                        follow(child, [offset(p, delta) for p in paths], ix, depth + 1)

    for name, starts in sorted(layout.roots.items()):
        follow(name, starts, txs, 1)
    return {s: item[2] for s, item in hits.items()}


def decorate(block, assignments, paths, supplied, prior):
    roots = []
    layouts = defaultdict(list)
    bad = set()
    effective = {(raw(a), index): parts for a, index, parts in assignments}
    for (a, index), parts in effective.items():
        layout = Layout(parts)
        layouts[a].append((index, layout))
        roots.append((a, index, layout.id, layout.envelope))
        for source, evidence in layout.evidence.items():
            for contradiction in evidence.get("contradictions", []):
                bad.add((source, contradiction["entry"].split(".")[0]))
    for a, items in layouts.items():
        items.sort(key=lambda pair: pair[0])
        guided = {}
        for _, layout in items:
            for s, path in guide(layout, block, a).items():
                guided.setdefault((a, s), path)
        paths.update(guided)
        supplied.difference_update(guided)

    names = {}
    sources = {}
    for a, slots, *_ in block.changes:
        if a not in layouts:
            continue
        for s, rows in slots:
            old = prior.get((a, s))
            for i, new in rows:
                layout = next(
                    (l for start, l in reversed(layouts[a]) if start <= i), None
                )
                path = paths.get((a, s))
                result = layout.naming(path, new, old) if layout and path else None
                if layout and not result:
                    path = fixed(s)
                    result = layout.naming(path, new, old)
                    if result:
                        first = result[0][-1][0][0][0]
                        entry = next(e for e in layout.entries if e["label"] == first)
                        base_path = base(entry)
                        path = offset(base_path, s - position(base_path))
                old = new
                if not result:
                    continue
                naming, unexplained, entries = result
                sources[a, s, i] = entries
                if unexplained or not all(v[7] for v in naming[-1]):
                    bad.update(entries)
                origin = (
                    2
                    if (a, s) in supplied and path == paths[a, s]
                    else int(any(step[0] == 0 for step in path[1]))
                )
                names[a, s, i] = (path, origin, naming, unexplained)
    for key, (path, origin, naming, _) in list(names.items()):
        if sources[key] & bad:
            del names[key]
            if located(path):
                paths.setdefault(key[:2], path)
    return roots, names
