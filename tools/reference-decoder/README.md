# Independent Format 1 decoder

This Python implementation reads a recorded block and produces the canonical RLP Stream described in [Format 1](../../docs/format-v1.md). It has its own RLP codec, ordered trie builder, key search, layout walk, evidence grading and log checks. Only Keccak and RFC 8785 JSON use packages. The decoder runs offline and needs no Rust build.

## Decode one block

Run from the repository root with Python 3.10 or later. The Keccak extension may need a C compiler and Python development headers.

```sh
python3 -m venv /tmp/ethm-reference
source /tmp/ethm-reference/bin/activate
python -m pip install -r tools/reference-decoder/requirements.txt
python tools/reference-decoder/decoder.py fixtures/blocks/hoodi-4318120-geth.json
python tools/reference-decoder/decoder.py fixtures/blocks/hoodi-4318120-nethermind.json --rlp > /tmp/hoodi.rlp
```

Both recordings give `0x4243519c0b353e0ce8445455bc0732fa64b9de4cabb6ca27be0a845b2e2709e5`. The default output is Ethereum Keccak-256 of exactly the bytes written by `--rlp`.

The input is a [block recording](../../fixtures/blocks) with `chain_id`, `block_hash`, `header_rlp`, `change_list`, `transactions` and `receipts`. This is a fixture reader for the execution headers and transaction types in this corpus. The recording supplies the trusted hash. A missing Change List commitment yields the unverified grade. There is no network lookup, fork schedule or independent check of consensus.

Optional JSON fields supply additional inputs. Each is an array of rows. Use `0x` hex for bytes, addresses, slots and words.

| Field | One row |
| --- | --- |
| `prior` | `[account, slot, value]` |
| `code` | `[account, runtime_bytecode]` |
| `hints` | `[slot, [root, steps]]` with the tags in [Canonical bytes](../../docs/format-v1.md#canonical-bytes) |
| `layouts` | `[account, from_index, [[file, envelope], ...]]` with each JSON object inline and `null` for missing evidence |

For example, this Key Hint places a write in the Hoodi recording above. The key is a full word even though the root slot is an integer.

```json
{
  "hints": [
    [
      "0xec9a481626ab5643aa04d3041b47f1dae4586df73fdcd4d89036c7d0b514db41",
      [[0, "0xa0"], [[0, "0x00000000000000000000000000000000000000000000000000000000000015c7", [0], [0]]]]
    ]
  ]
}
```

Use valid Layout Files and envelopes. The reader checks the layout id and recomputes the Slot Paths. It assumes the caller has selected the right code and assignments for each account. It does not validate the entire EIP-8317 file schema or establish the evidence itself.

## Compare with Rust

In the same environment, run the CI check.

```sh
cargo build --locked -p ethm-cli --bin ethm
cargo build --locked -p xtask --example stream
python tools/reference-decoder/verify.py
```

For a local mainnet corpus, add `--blocks /path/to/directory`. The directory should hold `bals.json` (Change Lists keyed by decimal block number) and `rc.json` (rows of block number, full block and receipts). The suite reconstructs each header and checks it against its recorded hash. No files in that directory are changed or copied into the repository.

[verify.py](verify.py) runs the Python decoder first. A [test adapter](../../xtask/examples/stream.rs) passes the same inputs to the public Rust decoder and writes the raw Stream on stdout. The test compares every byte and reports the first differing offset and both hashes on failure. It also compares the hash from `ethm diff --json` for the inputs the CLI accepts. The CLI has no flags for raw RLP, prior values, code, hints or joined Layout Parts.

- Every complete block in the standalone and chain recordings gets a bare comparison. Header-only files get a hash check. They cannot produce Streams.
- The chain cases also use code and prior values from recorded parent state. The suite checks each supplied code hash. It treats prior values as caller inputs.
- Layout cases exercise real packed fields, bit ranges, multiple assignments, a proxy joined to an implementation, and an envelope augmented in memory to exercise the getter and tested thresholds. The shifted-offset mutant must lose the contradicted entry across the block. The CLI must reject it.
- Controlled Change Lists check duplicate accounts, slots and indices, the 32-bit index limit and preceding values for reversed changes. The two decoders must reject the same malformed inputs. Other cases check a second account reading a code hit, joined scalar names, replacement assignments and the location of a Vyper bytes length before 0.2.13.
- Another case adds one write to a mainnet Change List without a commitment. It must stay dark until a code constant or layout places it. A hint cannot displace the layout. The original recordings stay intact.
- [mutants.py](mutants.py) checks corrupt headers, Change Lists, transactions, receipts, proof nodes and a dropped Dark Write. Run `cargo xtask guardrails` for the complete set, including the source, text and budget mutants that exercise other parts of the product.

A match establishes agreement on the inputs exercised. For a new edge case, add a recording or a controlled input and require the specific behavior as well as byte equality.
