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
from layouts import identity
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
    # With a free offset at the end, any path would reach any slot.
    far = [hint[1][0], [*hint[1][1], [2, hex(1 << 32)]]]
    far = [hex((slot + (1 << 32)) % (1 << 256)), far]
    mutants.reject("invalid hint offset", stream, dict(hoodi, hints=[far]))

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


def sample(mainnet, types, entries, writes, *, vyper=False, evidence=None):
    # Replace only the uncommitted Change List. The first receipt has a
    # Transfer, which also tests the effect of fixed paths on the log check.
    address = mainnet["receipts"][0]["logs"][0]["address"]
    account = {
        "address": address,
        "storageReads": [],
        "balanceChanges": [],
        "codeChanges": [],
        "nonceChanges": [],
        "storageChanges": [
            {"key": hex(slot), "changes": [{"index": "0x1", "value": hex(value)}]}
            for slot, value in sorted(writes.items())
        ],
    }
    layout = {
        "compiler": {"language": "Vyper", "version": "0.4.0"}
        if vyper
        else {"language": "Solidity", "version": "0.8.26"},
        "context": {"deployments": [{"chainId": 1, "address": address}]},
        "types": types,
        "storage": [
            {"slot": str(slot), "label": name, "type": name}
            for slot, name in entries.items()
        ],
    }
    if evidence is not None:
        evidence = {
            "envelope": 1,
            "layout": "0x" + identity(layout).hex().upper(),
            "code_hash": "0x" + "aB" * 32,
            "part": "account",
            "status": "active",
            **evidence,
        }
    return dict(
        mainnet, change_list=[account], layouts=[[address, 0, [[layout, evidence]]]]
    )


def field(label, size, encoding="inplace", **attributes):
    return {
        "label": label,
        "numberOfBytes": str(size),
        "encoding": encoding,
        **attributes,
    }


def layout_cases(mainnet):
    u = field("uint128", 16, decodeAs="uint")
    types = {
        "u": u,
        "packed": field("uint128[3]", 64, "inplace_array", value="u", length=3),
        "dynamic": field("uint128[]", 32, "dynamic_array", value="u"),
        "map": field("mapping(uint128 => uint128)", 32, "mapping", key="u", value="u"),
        "maps": field("map[2]", 64, "inplace_array", length=2, value="map"),
    }
    # The mapping inside the second array element starts beyond Low(16,320).
    slots = {
        3: 1 + (2 << 128),
        4: 3,
        5: 4,
        hashed(word(5)) + 1: 7 + (9 << 128),
        hashed(word(7) + word(702)): 27,
    }
    data = compare(
        "fixed, packed and dynamic arrays",
        sample(mainnet, types, {3: "packed", 5: "dynamic", 701: "maps"}, slots),
    )
    require(all(k[4] for k in storage(data)), "missed an array element")

    state = field("enum State", 1, decodeAs="uint", enumValues=["Off", "On"])
    data = compare("enum", sample(mainnet, {"state": state}, {3: "state"}, {3: 1}))
    require(storage(data)[0][4][0][4][0][-1] == [b"On"], "missing enum name")

    types = {
        name: field(name, 32, "bytes", decodeAs=name) for name in ("string", "bytes")
    }
    chunk = int.from_bytes(b"x" * 32, "big")
    data = compare(
        "long string and bytes",
        sample(
            mainnet,
            types,
            {3: "string", 4: "bytes"},
            {
                3: 65,
                4: 129,
                hashed(word(3)): chunk,
                hashed(word(4)): chunk,
                hashed(word(4)) + 1: chunk,
            },
        ),
    )
    require(
        all(k[4] and not k[4][0][3] for k in storage(data)),
        "data slot gained an array index",
    )

    types = {
        "signed": field("int16", 2, decodeAs="int"),
        "prefix": field("bytes4", 4, decodeAs="bytes"),
        "text": field("String[32]", 64, "bytes", decodeAs="string"),
        "payload": field("Bytes[32]", 64, "bytes", decodeAs="bytes"),
        "items": field("DynArray[uint128, 2]", 96, "dynamic_array", value="u"),
        "u": u,
    }
    d = sample(
        mainnet,
        types,
        {1: "signed", 2: "prefix", 3: "text", 5: "payload", 7: "items", 10: "u"},
        {
            1: (1 << 256) - 2,
            2: 0xABCDEF12 << 224,
            3: 32,
            4: chunk,
            5: 32,
            6: chunk,
            7: 2,
            8: 5,
            9: 6,
            10: 8,
        },
        vyper=True,
    )
    d["layouts"][0][2][0][0]["compiler"]["version"] = "v0.4.0"
    # The only changed bits are in the sign extension.
    d["prior"] = [[d["change_list"][0]["address"], "0x1", "0xfffe"]]
    data = compare("Vyper in-place values and DynArray", d)
    require(
        all(k[4] for k in storage(data)), "valid Vyper value contradicted its layout"
    )
    head = hashed(word(3))
    d = sample(
        mainnet,
        {"b": field("Bytes[32]", 32, "bytes", decodeAs="bytes")},
        {3: "b"},
        {3: 1, head: 32, head + 1: chunk},
        vyper=True,
    )
    d["layouts"][0][2][0][0]["compiler"]["version"] = "0.2.12"
    data = compare("legacy Vyper bytes length after dereference", d)
    tags = {uint(k[1]): uint(k[4][0][4][0][1][0]) for k in storage(data) if k[4]}
    require(tags == {head: 6, head + 1: 4}, "misplaced Vyper length or data")
    invalid = sample(
        mainnet, types, {1: "signed", 2: "prefix"}, {1: 0xFFFE, 2: 1}, vyper=True
    )
    data = compare("invalid Vyper padding", invalid)
    require(not any(k[4] for k in storage(data)), "invalid padding survived")

    d = sample(mainnet, {"u": u}, {3: "u"}, {3: 1})
    d["layouts"][0][2][0][0]["storage"][0]["baseSlotDerivation"] = {"scheme": "custom"}
    data = compare("custom fixed slot and unanswered Transfer", d)
    checks = decode(data)[0][-1]
    require(
        any(uint(c[0]) == 1 and uint(c[4][0]) == 1 for c in checks),
        "missing log_without_write",
    )

    # Before the assignment, the very same slot has no path at index 1.
    d["change_list"][0]["storageChanges"][0]["changes"].append(
        {"index": "0x2", "value": "0x2"}
    )
    d["layouts"][0][1] = 2
    data = compare("assignment between two writes", d)
    require(
        all(uint(c[0]) != 1 for c in decode(data)[0][-1]),
        "fixed path applied before its assignment",
    )


def envelope_cases(mainnet):
    getter = {"kind": "identity", "selector": "0x70A08231", "probed_at": 77}
    live = {"writes": 20, "blocks": 5, "contradictions": 0}
    contradiction = {
        "kind": "unexplained_bits",
        "entry": "u",
        "block": 99,
        "idx": 1,
        "account": "0x" + "aB" * 20,
        "slot": "0x03",
        "mask": "0x0ABC",
    }
    for label, evidence in [
        ("getter without live", {"entries": {"u": {"getter": getter}}}),
        ("live without last_block", {"entries": {"u": {"live": live}}}),
        ("null build", {"build": None}),
        (
            "null optional records",
            {"live": None, "entries": {"u": {"live": None, "getter": None}}},
        ),
        (
            "mixed-case twin",
            {
                "build": {
                    "source": "sourcify",
                    "match": "exact",
                    "twins": ["0x" + "aB" * 32],
                }
            },
        ),
        (
            "active contradiction with padded quantities",
            {"contradictions": [contradiction]},
        ),
        (
            "superseded with contradiction",
            {"status": "superseded", "contradictions": [contradiction]},
        ),
    ]:
        d = sample(
            mainnet,
            {"u": field("uint128", 16, decodeAs="uint")},
            {3: "u"},
            {3: 1},
            evidence=evidence,
        )
        compare(label, d)


def untied_case(mainnet):
    # Only the lowest 512 untied addresses are tried. Put the lowest last.
    first = mainnet["receipts"][0]["logs"][0]
    slot = hashed(word(1000) + digest(raw(first["topics"][1]) + word(11)))
    d = sample(mainnet, {}, {}, {slot: 1})
    del d["layouts"]
    d["change_list"].extend(
        dict(d["change_list"][0], address=f"0x{i:040x}", storageChanges=[])
        for i in range(1512, 999, -1)
    )
    data = compare("untied addresses in reverse order", d)
    require(storage(data)[0][2], "lowest untied address was skipped")


def rust_reject(bad, reason):
    result = subprocess.run(
        [BUILD / "examples/stream"],
        input=json.dumps(bad).encode(),
        capture_output=True,
        check=False,
    )
    require(
        result.returncode != 0
        and not result.stdout
        and reason.lower().replace(b" ", b"")
        in result.stderr.lower().replace(b" ", b""),
        f"expected Rust rejection containing {reason!r}, got {result.stderr!r}",
    )


def change_cases(mainnet):
    u = field("uint128", 16, decodeAs="uint")
    d = sample(mainnet, {"u": u}, {3: "u"}, {3: 1})
    accounts = d["change_list"]
    a = accounts[0]
    slots = a["storageChanges"]
    writes = slots[0]["changes"]
    a["balanceChanges"].append(dict(writes[0]))
    a["nonceChanges"].append(dict(writes[0]))
    a["codeChanges"].append({"index": "0x1", "code": "0x60"})
    changes = [writes, a["balanceChanges"], a["nonceChanges"], a["codeChanges"]]

    for rows in [accounts, slots, *changes]:
        rows.append(rows[0])
        mutants.reject("duplicate Change List entry", stream, d)
        rust_reject(d, b"given twice")
        rows.pop()
    for rows in changes:
        rows.insert(0, dict(rows[0], index="0x100000000"))
        mutants.reject("block access index exceeds 32 bits", stream, d)
        rust_reject(d, b"Overflow")
        rows[0]["index"] = "0xffffffff"
        if "value" in rows[0]:
            rows[0]["value"] = "0x2"

    data = compare("reverse changes through the last 32-bit index", d)
    later = [f for f in decode(data)[1] if uint(f[0][3]) == 0xFFFFFFFF]
    require([f[3] for f in later] == [[b"\x01"]] * 3 + [[]], "wrong preceding change")
    value = storage(data)[-1][4][0][4][0]
    require(value[5] == [word(1)[16:]], "wrong preceding named value")


def inside_case(mainnet):
    constant = digest(b"decoder test")
    place = hashed(word(7) + constant)
    derived = hashed(word(place))
    d = sample(mainnet, {}, {}, {place: 1})
    del d["layouts"]
    owner = d["change_list"][0]
    d["code"] = [[owner["address"], "0x7f" + constant.hex()]]
    reader = dict(
        owner,
        address="0x" + "11" * 20,
        storageReads=[hex(place)],
        storageChanges=[
            {"key": hex(derived), "changes": [{"index": "0x1", "value": "0x3"}]}
        ],
    )
    d["change_list"].insert(0, reader)
    data = compare("Inside from another account's code hit", d)
    require(all(k[2] for k in storage(data)), "reader lost the derived path")
    reader["storageReads"] = []
    data = compare("Inside without the read", d)
    require(
        not next(k[2] for k in storage(data) if uint(k[1]) == derived),
        "unrelated account got a path",
    )


def joined_cases(mainnet):
    u = field("uint128", 16, decodeAs="uint")
    d = sample(mainnet, {"u": u}, {3: "u"}, {3: 1})
    second = sample(mainnet, {"alias": u}, {3: "alias"}, {3: 1})["layouts"][0]
    d["layouts"].append(second)
    data = compare("replace assignment at the same index", d)
    require(storage(data)[0][4][0][4][0][0] == [b"alias"], "first assignment survived")
    d["layouts"].pop()
    d["layouts"][0][2].extend(second[2])
    data = compare("joined scalar under a different label", d)
    require(
        storage(data)[0][4][0][4][0][0] == [b"u"], "restatement replaced first label"
    )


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
    for bad in mutants.wrong_chain(blocks["mainnet"]):
        rust_reject(bad, b"ChainId")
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
    change_cases(blocks["mainnet"])
    inside_case(blocks["mainnet"])
    joined_cases(blocks["mainnet"])
    layout_cases(blocks["mainnet"])
    envelope_cases(blocks["mainnet"])
    untied_case(blocks["mainnet"])
    if args.blocks:
        for d in local_blocks(args.blocks):
            compare(str(d["block_number"]), d, [])


if __name__ == "__main__":
    main()
