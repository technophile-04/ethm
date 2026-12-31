"""Adapt recorded inputs without changing what the block committed to."""

import json

from wire import header, number, raw, rlp, uint


def read(path):
    return json.loads(path.read_bytes())


def recording(path):
    d = read(path)
    if "block_hash" not in d:
        d["block_hash"] = path.stem
        network = read(path.parents[1] / "recording.json")["network"]
        d.update(
            network=network,
            chain_id={"hoodi": 560048, "sepolia": 11155111, "mainnet": 1}[network],
        )
    h = header(raw(d["header_rlp"]), raw(d["block_hash"]))
    d["block_number"] = uint(h[8])
    return d


def local_blocks(directory):
    changes = read(directory / "bals.json")
    fields = [
        "parentHash",
        "sha3Uncles",
        "miner",
        "stateRoot",
        "transactionsRoot",
        "receiptsRoot",
        "logsBloom",
        "difficulty",
        "number",
        "gasLimit",
        "gasUsed",
        "timestamp",
        "extraData",
        "mixHash",
        "nonce",
        "baseFeePerGas",
        "withdrawalsRoot",
        "blobGasUsed",
        "excessBlobGas",
        "parentBeaconBlockRoot",
        "requestsHash",
    ]
    for n, h, receipts in read(directory / "rc.json"):
        values = [
            number(h[key]) if i in (7, 8, 9, 10, 11, 15, 17, 18) else raw(h[key])
            for i, key in enumerate(fields)
        ]
        yield {
            "chain_id": 1,
            "network": "mainnet",
            "block_hash": h["hash"],
            "block_number": int(n),
            "header_rlp": "0x" + rlp(values).hex(),
            "header": h,
            "transactions": h.pop("transactions"),
            "receipts": receipts,
            "change_list": changes[n],
        }
