"""Ethereum byte strings and the commitments in a recorded execution header."""

from collections import defaultdict

from sha3 import keccak_256


def digest(data):
    return keccak_256(data).digest()


def raw(s):
    return bytes.fromhex(s.removeprefix("0x"))


def number(s):
    return s if isinstance(s, int) else int(s, 0)


def uint(b):
    if b.startswith(b"\0") or len(b) > 32:
        raise ValueError("noncanonical integer")
    return int.from_bytes(b, "big")


def minimal(n):
    return n.to_bytes((n.bit_length() + 7) // 8, "big")


def rlp(x):
    if isinstance(x, (tuple, list)):
        base, data = 192, b"".join(map(rlp, x))
    else:
        base = 128
        data = (
            minimal(x)
            if isinstance(x, int)
            else x.encode()
            if isinstance(x, str)
            else x
        )
        if len(data) == 1 and data[0] < 128:
            return data
    if len(data) < 56:
        return bytes([base + len(data)]) + data
    length = minimal(len(data))
    return bytes([base + 55 + len(length)]) + length + data


def decode(data):
    def item(i, limit):
        if i >= limit:
            raise ValueError("missing RLP prefix")
        prefix = data[i]
        if prefix < 128:
            return data[i : i + 1], i + 1
        i += 1
        size = prefix - (192 if prefix >= 192 else 128)
        if size > 55:
            width = size - 55
            if i + width > limit:
                raise ValueError("missing RLP length")
            size = uint(data[i : i + width])
            if size < 56:
                raise ValueError("noncanonical RLP length")
            i += width
        end = i + size
        if end > limit:
            raise ValueError("truncated RLP")
        if prefix < 192:
            if size == 1 and data[i] < 128:
                raise ValueError("noncanonical RLP byte")
            return data[i:end], end
        items = []
        while i < end:
            child, i = item(i, end)
            items.append(child)
        return items, end

    result, end = item(0, len(data))
    if end != len(data):
        raise ValueError("trailing RLP bytes")
    return result


def check(data, expected, error):
    if digest(data) != expected:
        raise ValueError(error)


def header(data, expected):
    check(data, expected, "header_hash")
    fields = decode(data)
    if len(fields) not in (21, 22, 23):
        raise ValueError("expected a post-Prague header")
    return fields


def change_bytes(accounts):
    def changes(rows, key):
        return [
            (
                number(c.get("index", c.get("blockAccessIndex"))),
                raw(c.get("code", c.get(key)))
                if key == "newCode"
                else number(c.get("value", c.get(key))),
            )
            for c in rows
        ]

    return rlp(
        [
            (
                raw(a["address"]),
                [
                    (
                        number(s.get("slot", s.get("key"))),
                        changes(s.get("changes", s.get("slotChanges")), "postValue"),
                    )
                    for s in a["storageChanges"]
                ],
                list(map(number, a["storageReads"])),
                changes(a["balanceChanges"], "postBalance"),
                changes(a["nonceChanges"], "postNonce"),
                changes(a["codeChanges"], "newCode"),
            )
            for a in accounts
        ]
    )


def change_list(data, fields):
    if len(fields) > 21:
        check(data, fields[21], "change_list_hash")

    def unique(items):
        seen = set()
        for item in items:
            if item[0] in seen:
                raise ValueError("duplicate Change List entry")
            seen.add(item[0])
            yield item

    def rows(items, code=False):
        changes = []
        for i, value in unique(items):
            index = uint(i)
            if index > 0xFFFFFFFF:
                raise ValueError("block access index exceeds 32 bits")
            changes.append((index, value if code else uint(value)))
        # Both Fact construction and naming need the preceding write. Only
        # order the decoded changes, leaving the committed bytes untouched.
        return sorted(changes)

    return [
        (
            a,
            [(uint(slot), rows(values)) for slot, values in unique(writes)],
            list(map(uint, reads)),
            rows(balances),
            rows(nonces),
            rows(codes, True),
        )
        for a, writes, reads, balances, nonces, codes in unique(decode(data))
    ]


def transaction(t):
    kind = number(t["type"])
    if kind not in range(5):
        raise ValueError("unsupported transaction type")
    fields = [number(t["chainId"])] if kind else []
    fields.append(number(t["nonce"]))
    if kind < 2:
        fields.append(number(t["gasPrice"]))
    else:
        fields.extend([number(t["maxPriorityFeePerGas"]), number(t["maxFeePerGas"])])
    fields.extend(
        [number(t["gas"]), raw(t["to"] or ""), number(t["value"]), raw(t["input"])]
    )
    if kind:
        fields.append(
            [
                (raw(a["address"]), list(map(raw, a["storageKeys"])))
                for a in t["accessList"]
            ]
        )
    if kind == 3:
        fields.extend(
            [number(t["maxFeePerBlobGas"]), list(map(raw, t["blobVersionedHashes"]))]
        )
    if kind == 4:
        fields.append(
            [
                (
                    number(a["chainId"]),
                    raw(a["address"]),
                    number(a["nonce"]),
                    number(a.get("yParity", a.get("v"))),
                    number(a["r"]),
                    number(a["s"]),
                )
                for a in t["authorizationList"]
            ]
        )
    fields.extend(
        [
            number(t.get("yParity", t["v"]) if kind else t["v"]),
            number(t["r"]),
            number(t["s"]),
        ]
    )
    return minimal(kind) + rlp(fields)


def logs(receipt):
    return [
        (raw(l["address"]), list(map(raw, l["topics"])), raw(l["data"]))
        for l in receipt["logs"]
    ]


def receipt(r):
    return minimal(number(r["type"])) + rlp(
        [
            number(r["status"]),
            number(r["cumulativeGasUsed"]),
            raw(r["logsBloom"]),
            logs(r),
        ]
    )


def trie_root(items):
    # Keys are RLP indices, so no key is a prefix of another.
    def ref(group):
        child = node(group)
        data = rlp(child)
        return child if len(data) < 32 else digest(data)

    def node(group):
        first = min(group)
        if len(group) == 1:
            return [raw(("3" if len(first) % 2 else "20") + first), group[first]]
        last = max(group)
        n = next(i for i, (a, b) in enumerate(zip(first, last)) if a != b)
        if n:
            return [
                raw(("1" if n % 2 else "00") + first[:n]),
                ref({k[n:]: v for k, v in group.items()}),
            ]
        children = defaultdict(dict)
        for k, v in group.items():
            children[int(k[0], 16)][k[1:]] = v
        return [ref(children[i]) if i in children else b"" for i in range(16)] + [b""]

    return digest(
        rlp(node({rlp(i).hex(): v for i, v in enumerate(items)}) if items else b"")
    )


def check_trie(items, fields, kind):
    if trie_root(items) != fields[4 if kind == "transactions" else 5]:
        raise ValueError(kind + "_root")
