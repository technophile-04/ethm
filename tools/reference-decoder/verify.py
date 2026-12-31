"""Compare the complete canonical bytes, then check the public CLI hash."""

import argparse
import json
import os
import subprocess
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory

import mutants
from decoder import stream
from paths import hashed, hint_path, position, word
from recordings import local_blocks, read, recording
from wire import check, decode, digest, header, raw, uint

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "fixtures"
BUILD = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "debug"


def require(condition, what):
    if not condition:
        raise AssertionError(what)


def compare(label, d, cli_layouts=None, *, contradiction=False):
    data = json.dumps(d).encode()
    reference = stream(d)
    production = subprocess.check_output([BUILD / "examples/stream"], input=data)
    h = "0x" + digest(reference).hex()
    if production != reference:
        offset = next(
            (i for i, (a, b) in enumerate(zip(reference, production)) if a != b),
            min(len(reference), len(production)),
        )
        raise AssertionError(
            f"{label}: first mismatch at byte {offset}, Python {h}, Rust 0x{digest(production).hex()}"
        )
    if cli_layouts is not None:
        with TemporaryDirectory() as directory:
            path = Path(directory) / "block.json"
            path.write_bytes(data)
            args = [BUILD / "ethm", "diff", path, "--json"]
            for layout in cli_layouts:
                args.extend(["--layout", layout])
            run = subprocess.run(
                args,
                check=False,
                env={**os.environ, "ETHM_HOME": directory},
                stdout=subprocess.PIPE,
            )
            if contradiction:
                require(
                    run.returncode == 4
                    and json.loads(run.stdout)["error"]["code"]
                    == "layout_contradiction",
                    "CLI accepted a contradicted layout",
                )
            else:
                run.check_returncode()
                require(
                    h == json.loads(run.stdout)["data"]["stream_hash"],
                    f"{label}: CLI hash mismatch",
                )
    print(label, h, flush=True)
    return reference


def prestate(path, d):
    parent = header(raw(d["header_rlp"]), raw(d["block_hash"]))[0]
    directory = path.parents[1]
    code = []
    prior = []
    for p in sorted((directory / "proofs").glob("0x" + parent.hex() + "-*.json")):
        proof = read(p)
        a = proof["address"]
        file = directory / "code" / (proof["codeHash"] + ".hex")
        if file.exists():
            data = raw(file.read_text().strip())
            check(data, raw(proof["codeHash"]), "code_hash")
            code.append([a, "0x" + data.hex()])
        for item in proof["storageProof"]:
            prior.append([a, item["key"], item["value"]])
    return dict(d, code=code, prior=prior)


def assignment(path):
    file = read(path)
    envelope = read(path.with_suffix(".envelope.json"))
    return [file["context"]["deployments"][0]["address"], 0, [[file, envelope]]]


def storage(data):
    return [f[5] for f in decode(data)[1] if not f[5][0]]


def assisted(mainnet, sepolia, hoodi):
    layouts = FIXTURES / "layouts"
    usdc = layouts / "eip-8317/example-usdc-v2-2.json"
    curve = layouts / "sourcify/sepolia-bonding-curve.json"
    dollar = layouts / "sourcify/sepolia-kenomic-test-dollar.json"
    shifted = FIXTURES / "mutants/layouts/sepolia-bonding-curve-shifted-offset.json"
    for block, files in [
        (mainnet, [usdc]),
        (sepolia, [curve, dollar]),
        (sepolia, [shifted]),
    ]:
        data = compare(
            " + ".join(f.stem for f in files),
            dict(block, layouts=list(map(assignment, files))),
            files,
            contradiction=shifted in files,
        )
        values = [v for k in storage(data) if k[4] for v in k[4][0][4]]
        require(values, "Layout File named no values")
        if shifted in files:
            require(
                all(v[0][0] != b"_state" for v in values), "contradicted name survived"
            )
        if curve in files:
            require(
                any(v[0][0] == b"_state" for v in values), "missing positive control"
            )

    joined = assignment(dollar)
    joined[2].insert(0, [read(layouts / "eip-8317/example-erc1967-proxy.json"), None])
    compare("proxy and implementation", dict(sepolia, layouts=[joined]))

    enriched = assignment(dollar)
    enriched[2][0][1]["entries"] = {
        "_balances": {
            "live": {
                "writes": 20,
                "blocks": 5,
                "contradictions": 0,
                "last_block": 12443005,
            },
            "getter": {
                "kind": "identity",
                "selector": "0x70a08231",
                "probed_at": 12443005,
            },
        }
    }
    data = compare("getter and tested", dict(sepolia, layouts=[enriched]))
    require(
        any(
            k[4] and [uint(tag[0]) for tag in k[4][0][1]] == [2, 3, 4]
            for k in storage(data)
        ),
        "missing grades",
    )

    # A real mapping write, with a checked hint even though the stages can place it.
    key = word(0x15C7)
    slot = hashed(key + word(160))
    hint = [hex(slot), [[0, "0xa0"], [[0, "0x" + key.hex(), [0], [0]]]]]
    # Unused hints are still committed by the hint root.
    extra = [
        [[0, "0x4"], [[1], [2, "0x4"]]],
        [[2, "test.path"], [[0, "0x7478", [2], [1]]]],
        [[3, "test.path"], [[0, "0x7478", [1], [0]]]],
    ]
    hints = [hint] + [[hex(position(hint_path(p))), p] for p in extra]
    data = compare("supplied key", dict(hoodi, hints=hints))
    require(
        any(uint(k[1]) == slot and uint(k[3][0]) == 2 for k in storage(data)),
        "hint did not win",
    )
    mutants.reject("invalid Key Hint", stream, dict(hoodi, hints=[["0x1", *hint[1:]]]))

    # A controlled extra write on an uncommitted list exercises the successful
    # code stage. Keep the recorded header, transactions and receipts intact.
    d = deepcopy(mainnet)
    a = assignment(usdc)[0].lower()
    account = next(x for x in d["change_list"] if x["address"] == a)
    constant = digest(b"reference decoder test mapping")
    s = hashed(word(9) + constant)
    account["storageChanges"].append(
        {"key": hex(s), "changes": [{"index": "0x1", "value": "0x1"}]}
    )
    account["storageChanges"].sort(key=lambda item: int(item["key"], 16))

    def path_of(data):
        return next(k[2] for k in storage(data) if uint(k[1]) == s)

    require(
        not path_of(compare("extra unverified write", d)),
        "profile already placed the write",
    )
    data = compare("PUSH32", dict(d, code=[[a, "0x7f" + constant.hex()]]))
    require(path_of(data), "code failed to place the write")
    layout = read(dollar)
    layout["storage"] = [
        dict(layout["storage"][0], slot=str(int.from_bytes(constant, "big")))
    ]
    data = compare("layout-guided mapping", dict(d, layouts=[[a, 0, [[layout, None]]]]))
    require(path_of(data), "layout failed to place the write")
    # The same path can be supplied as a hint. Step 0 still wins.
    hint = [hex(s), [[0, "0x" + constant.hex()], [[0, "0x" + word(9).hex(), [0], [0]]]]]
    both = compare(
        "layout before hint", dict(d, layouts=[[a, 0, [[layout, None]]]], hints=[hint])
    )
    require(storage(both) == storage(data), "a hint replaced the layout path")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--blocks",
        type=Path,
        help="also compare a directory with bals.json and rc.json",
    )
    args = parser.parse_args()
    streams = {}
    blocks = {}
    for path in sorted((FIXTURES / "blocks").glob("*.json")):
        d = recording(path)
        blocks[d["network"]] = d
        streams[path.name] = compare(path.stem, d, [])
    mutants.verify(FIXTURES, streams)
    for path in sorted((FIXTURES / "chains").glob("*/blocks/*.json")):
        d = recording(path)
        if "change_list" not in d:
            require(set(read(path)) == {"header_rlp"}, f"{path}: incomplete recording")
            print(path.parents[1].name, d["block_number"], "header only")
            continue
        label = f"{path.parents[1].name} {d['block_number']}"
        compare(label, d, [])
        supplied = prestate(path, d)
        if supplied["code"] or supplied["prior"]:
            compare(label + " with prior state", supplied)
    assisted(**blocks)
    if args.blocks:
        for d in local_blocks(args.blocks):
            compare(str(d["block_number"]), d, [])


if __name__ == "__main__":
    main()
