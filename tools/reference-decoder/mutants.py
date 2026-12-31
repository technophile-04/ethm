"""Reject the recorded inputs for the recorded reasons, with positive controls."""

from pathlib import Path

from decoder import stream
from paths import word
from recordings import read
from search import Block
from wire import (
    change_bytes,
    change_list,
    check,
    check_trie,
    decode,
    digest,
    header,
    number,
    raw,
    receipt,
    rlp,
    transaction,
    uint,
)


def corrupt(data, m):
    data = bytearray(data)
    data[m["offset"]] ^= m["xor"]
    return bytes(data)


def reject(reason, fn, *args):
    try:
        fn(*args)
    except ValueError as e:
        if str(e) == reason:
            return
        raise
    raise AssertionError(f"expected rejection: {reason}")


def proof(root, key, nodes):
    path = digest(key).hex()
    for data in nodes:
        check(data, root, "proof")
        node = decode(data)
        if len(node) == 17:
            if not path:
                return node[16]
            root = node[int(path[0], 16)]
            path = path[1:]
        else:
            prefix, value = node
            nibbles = prefix.hex()[1 if prefix[0] & 16 else 2 :]
            if not path.startswith(nibbles):
                return b""
            path = path[len(nibbles) :]
            if prefix[0] & 32:
                return b"" if path else value
            root = value
        if not root:
            return b""
    raise ValueError("incomplete proof")


def proof_mutant(d, m):
    fields = header(raw(d["header_rlp"]), raw(d["block_hash"]))
    p = d["proof"]
    root, key, nodes = fields[3], raw(p["address"]), list(map(raw, p["accountProof"]))
    account = decode(proof(root, key, nodes))
    if account[2] != raw(p["storageHash"]):
        raise ValueError("storage root")
    if m["input"] == "storage_proof":
        item = p["storageProof"][0]
        root, key, nodes = (
            account[2],
            word(number(item["key"])),
            list(map(raw, item["proof"])),
        )
        if proof(root, key, nodes) != rlp(number(item["value"])):
            raise ValueError("storage value")
    nodes[m["node"]] = corrupt(nodes[m["node"]], m)
    reject(m["caught_as"], proof, root, key, nodes)


def counts(data):
    h, facts = decode(data)
    total = sum(not f[5][0] for f in facts)
    if uint(h[9][0]) != total:
        raise ValueError("stream_counts")


def wrong_chain(mainnet):
    # Changing the caller's chain id leaves both trie roots intact. A legacy
    # transaction's RPC chainId can also be changed without changing its v.
    yield dict(mainnet, chain_id=mainnet["chain_id"] + 1)
    txs = list(mainnet["transactions"])
    i = next(
        i for i, t in enumerate(txs) if number(t["type"]) == 0 and number(t["v"]) >= 35
    )
    txs[i] = dict(txs[i], chainId=hex(mainnet["chain_id"] + 1))
    yield dict(mainnet, transactions=txs)


def verify(fixtures, streams):
    for d in wrong_chain(read(fixtures / "blocks/mainnet-26743249-reth.json")):
        reject("transaction chain id", Block, d)
    mutants = fixtures / "mutants"
    for file in sorted(mutants.glob("*.json")):
        m = read(file)
        kind, reason = m["input"], m["caught_as"]
        if kind in ("account_proof", "storage_proof"):
            proof_mutant(read(fixtures / "proofs" / m["proof"]), m)
            continue
        d = read(fixtures / "blocks" / m["block"])
        data = raw(d["header_rlp"])
        block_hash = raw(d["block_hash"])
        fields = header(data, block_hash)
        if kind == "header":
            reject(reason, header, corrupt(data, m), block_hash)
        elif kind == "change_list":
            reject(
                reason, change_list, corrupt(change_bytes(d["change_list"]), m), fields
            )
        elif kind in ("transaction", "receipt"):
            items = list(
                map(transaction if kind == "transaction" else receipt, d[kind + "s"])
            )
            items[m["item"]] = corrupt(items[m["item"]], m)
            reject(reason, check_trie, items, fields, kind + "s")
        elif kind == "stream":
            data = streams[m["block"]]
            counts(data)
            h, facts = decode(data)
            dark = [j for j, f in enumerate(facts) if not f[5][0] and not f[5][2]]
            del facts[dark[m["drop_dark"]]]
            reject(reason, counts, rlp([h, facts]))
        else:
            raise ValueError(f"unknown mutant {file}")
    for file in (mutants / "cli").glob("*.json"):
        m = read(file)
        d = read(fixtures / "blocks" / m["block"])
        obj = d
        *prefix, last = m["pointer"].strip("/").split("/")
        for k in prefix:
            obj = obj[int(k) if isinstance(obj, list) else k]
        if obj[last] != m["from"]:
            raise ValueError("stale mutant")
        obj[last] = m["to"]
        fields = header(raw(d["header_rlp"]), raw(d["block_hash"]))
        reject("change_list_hash", change_list, change_bytes(d["change_list"]), fields)


if __name__ == "__main__":
    fixtures = Path(__file__).resolve().parents[2] / "fixtures"
    verify(
        fixtures,
        {p.name: stream(read(p)) for p in (fixtures / "blocks").glob("*.json")},
    )
