# A recipe is data that makes Key Hints

Some writes get no place from the block alone, though everything their slot is hashed from is in it. A position of a Uniswap pool is under `keccak256(owner, tickLower, tickUpper)`, packed. A Solady token keeps a balance under twelve bytes of seed. The profile does not try these, and format 1 is frozen. So a **Recipe** says it: a small JSON file in the registry with which words of a transaction or a log to take, how to pack them, and what to hash. `ethm_core::Recipes` runs them for the writes that have no place, and gives Key Hints.

**A recipe is no new kind of claim.** What it makes goes through `KeyHint::new` like any other hint: each step is hashed again, and a result that is not a written slot is dropped. So a wrong recipe costs time and names nothing. It is used from a registry nobody vouches for as well. The place is marked `(hint)` and gives `hash`, and never more.

**Format 1 does not change.** Hints were an input of the format from the start. With no recipe the bytes are those of before, and a Stream made with some says so in its hint root. A reader of a Stream needs the hints and not the recipes.

**A recipe holds no code.** It has a fixed set of operations and bounds on the work: for one recipe, for all of them in a block, and for how many a registry has. A file from a stranger cannot keep a reader busy.

**Recipes are under the root.** They are the files in `recipes/`, and a Snapshot has a tree for them. The build has 32. `snapshot` puts them there when the directory does not exist, and an empty directory means none.

**A question about one contract gives the places of the block.** The search for a few accounts can stop early, see [ADR 0010](0010-a-block-is-read-as-far-as-a-question-needs-it.md). When a write of theirs is left over, every stage has run, and then the recipes and the hints are tried for all writes of the block that are left. The bound on the work is one for the block, so to try them for some accounts alone could find more than the block does. When no write of theirs is left over, nothing is looked for.

**What a recipe cannot reach, a trace can.** Some keys are only in memory: a hash of a struct that a contract builds, or an id it reads from another slot. `collect-hints` runs the transactions of a block again on a node with `debug_traceTransaction` and takes the inputs of each `keccak256`. The node is not believed: the paths are put together and hashed here. What is left goes to `hints/`, where a Snapshot covers it. A node that does not trace gives exit 5 and says what is needed.

**A step from a hash is short.** A hint can say `+ n` after a hash. With any `n` each slot is some distance from each hash, so such a path would prove nothing. `n` must be under 2^32, forward or back, or the hint is refused.

**That bound narrows format 1.** Before it, a decoder took a supplied hint with any `n`. It is added to format 1 in place and is no format 2, because no release is out and no archive is published: nobody has a Stream that it makes invalid. It is about supplied hints alone, so no Stream without them changes by a byte. After the first release a change like this one is a new format number.

## Considered Options

- **More stages in the profile.** That is a new format for each protocol, and every decoder has to follow.
- **Recipes as code, in Rust or WASM.** A new protocol then waits for a release, or a registry can run a program on the reader's machine.
- **Only traces.** Each reader then depends on a node that traces, and most public ones do not. Recipes place four to seven in ten of the writes that have no place, without one.
- **The node's own list of preimages.** `keccak256PreimageTracer` is not in every client, and public nodes refuse it.

## Consequences

- On 12 blocks of mainnet with 12,913 writes, the share with a place goes from 93.9% with code to 98.3% with recipes and 99.6% with traces. The recipes were written with these blocks at hand. On 12 other blocks with 10,198 writes, read without code, they go from 93.8% to 96.2%. The second number is the one to expect of a new block.
- A block takes about 0.2 seconds more on one thread.
- A recipe is for a pattern and not for an address, so a fork of a protocol needs no new one.
- A trace is as large as the transactions of the block, and one transaction can take a node a minute. The job is for an archive, and a reader never waits for it.
