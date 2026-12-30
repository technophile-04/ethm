# A stateless core, and trust decided by the data

`ethm-eip8317` and `ethm-core` are `no_std`, hold no state and never touch a network, a clock or the EVM. State reaches them only as inputs that the `verify` functions have checked, behind one backend seam in `ethm-state`. The same decoder therefore runs in a CLI, in a browser wallet and in a second implementation's test.

There is no mainnet mode. For every block, the grade comes from what the bytes prove: a Change List that hashes to the commitment in a checked header is `chain`, and a list that no header commits to is unverified. The per-network fork time has one use, which is to turn a missing commitment after the fork into an error so a node cannot hide it.

## Considered Options

- **A built-in node.** Syncing peers and keeping a state trie is a different product, and a partial node can plug in under the backend seam later.
- **A mainnet mode switched by date.** A delayed fork would need a release, and a header that already carries the commitment would be ignored until the date.

## Consequences

- The `chain` grade is carried by the inputs, in types whose fields are private. A `ChangeList` is graded `chain` only by `verify::change_list`, and a `BlockInput` only by `BlockInput::new`, which takes parts that each passed their own check against one header and reads the grade off that header. No caller can build either by hand, so `decode` never grades a value `chain` that a header does not commit to.
- That guarantee is about what goes into `decode`, and it ends at its output. A `Fact` is plain data with public fields, and `FactStream::decode` only reads canonical bytes back into Facts: it refuses a malformed, reordered or miscounted stream, and it proves nothing about the grades inside. Those are what the writer of the bytes claimed. A reader that needs a grade to hold runs `decode` on a block it checked itself and compares the stream hash, which is why the same inputs always give the same bytes.
- Mainnet needs no deploy on fork day. The first block whose header carries the commitment is checked like any block on a test network.
- CI builds both crates for a bare-metal target, and `cargo xtask guardrails` fails when either links an async runtime, an EVM or a network client.
