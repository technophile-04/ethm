# The backend seam is blocking, and headers are trusted through a light client

Amended by [ADR 0016](0016-a-chain-is-data.md): a chain is a profile and not a variant of a type.

Amended with [ADR 0018](0018-access-hint-chooses-what-to-prove-first.md): a backend can say what it expects a run to read, and the live adapter can stand on a `ChainRpc`.

`ethm-state` reads chain data through one trait, `StateBackend`, that hands over raw bytes. It has two adapters: a live node and a recorded chain. The live one asks a node over HTTP, or anything behind the `ChainRpc` seam of `ethm-providers`. So a recorded exchange with a node can stand where the node was, and the proofs in it are checked like any others. Which block hashes are trusted is a second, separate question, `TrustedHead`, so a node that serves data never vouches for itself.

**Everything blocks.** A reader that waits on the network waits in its own thread. The daemon has a thread per connection, and one question fetches a few things at once with scoped threads. There are a handful of readers and a few requests each, so an async runtime would add a scheduler and a second kind of function, and save nothing a user can measure.

**Headers are trusted through the sync committee**, checked by `helios-consensus-core`. That crate holds the checks and the types and no network code, so the fetching is ours, in one blocking module. The checkpoint is the one the user gave, or the final block of the last run when it is under 14 days old, or one that a checkpoint service names and a beacon node run by somebody else knows too. With no beacon node, headers are marked unverified and no value is graded `chain`.

## Considered Options

- **An async trait on `tokio`.** The usual choice for RPC. It pays off with many connections held open at once, which a tool for one user does not have.
- **The whole `helios` client.** It brings its own networking, its own runtime and an EVM, and it decides what to do when a node misbehaves. We need the checks and want to decide the rest.
- **Writing the light client checks here.** It is cryptography somebody else maintains and other wallets depend on.
- **Trusting the node's own headers.** Simple, and then `chain` would mean "the node said so".

## Consequences

- `helios-consensus-core` is pinned to a commit, because it is not on crates.io. The pin moves by hand.
- Two checks it does not make yet are made in `ethm-state`: a committee key that is the identity element ([a16z/helios#871](https://github.com/a16z/helios/issues/871)), and a finality proof for an empty header ([a16z/helios#872](https://github.com/a16z/helios/issues/872)). Each names the issue that lets us delete it.
- Two rules are stricter than the light client protocol. A head needs signatures from two thirds of the committee, where the protocol accepts one. And a newest signed slot more than 64 slots old is refused, because a node that keeps newer heads back shows a chain that is real and over.
- A head that fails a check and a head that nobody served are two answers. The first is a failed check, and nothing is printed: a forged signature must not look like a beacon node that is down. The second leaves the headers unverified, and the answer says why.
- A committee signs a head some seconds before every node serves it. The last head that was served stands in for at most eight signed heads, and only while the same block is final. After that it is the final block, and a final block may be at most a day and some hours old (8,192 slots).
- Trust follows the chain. A block is trusted because the trusted head descends from it, so a block that lost to its sibling is not trusted any more. Only final blocks stay trusted. A node that does not answer proves nothing about a block, and is not a reorg.
- What a beacon answers is a function's result and not a slot, so a beacon proxy's code is unknown until that function can be run on proven state. Reading a variable called `_implementation` would be a guess.
- A header after the fork must commit to a Change List. A local fork of a network can go past that fork with headers that do not. `State::admit` makes no exception for one. ADR 0016 says how it is read.
- The daemon speaks one JSON object per line on a Unix socket, and a client that asks waits for its answer. Nothing is pushed, and `tail --follow` is a question that waits.
