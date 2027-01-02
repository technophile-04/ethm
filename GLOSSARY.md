# ethm

The language of reading live Ethereum state as named, checkable records. It covers the inputs a block commits to, the shared artifacts that give those inputs names, what is asked of somebody else and not checked, and the output with its claims.

## Language

### Inputs and shared artifacts

**Change List**:
The per-block list of every touched account and written storage slot, with each new value ordered by block access index, that the block header commits to under [EIP-7928](https://eips.ethereum.org/EIPS/eip-7928).
_Avoid_: BAL blob, state dump, trace

**Slot Path**:
The place of a storage slot written as steps anyone can recompute: a base position followed by mapping keys, array indices or a fixed namespace string. It holds no names.
_Avoid_: Storage key, variable path

**Key Hint**:
A storage slot paired with the **Slot Path** that hashes to it. It names no account and is valid whoever supplied it, because one `keccak256` per step checks it.
_Avoid_: Slot guess, preimage cache, mapping label

**Recipe**:
A file that says how a protocol or a library makes the slots of one pattern from what a transaction shows. What it gives are **Key Hints**, each checked by its own hash, so a wrong Recipe names nothing.
_Avoid_: Rule, plugin, heuristic, decoder

**Layout File**:
An [EIP-8317](https://eips.ethereum.org/EIPS/eip-8317) description of a contract's storage: each variable's name, type, slot, offset and slot formula, bound to a code hash, a factory or a deployment. Its evidence sits beside it in a separate envelope, never inside the file.
_Avoid_: ABI, storage map, schema dump

**Layout Part**:
A **Layout File** for one code hash, such as a proxy or one version of its implementation. Parts are joined into an account's layout at a point in a block.
_Avoid_: Partial schema, proxy ABI

**Twin**:
One of two different **Layout Files** a compiler gave for the same code hash. The hash cannot say which of them runs, so the entries on which they differ earn no `build`.
_Avoid_: Duplicate, conflict, collision

**Registry**:
A directory of **Layout Files**, their evidence, **Recipes**, **Key Hints**, archived blocks and rows that any static web server can hand out. Nothing in it is trusted for where it came from.
_Avoid_: Database, index, API

**Gate**:
The test that a **Layout File** no compiler made has to pass for the grade `tested`. It reads real writes and refuses the file with reasons.
_Avoid_: Review, approval, linter

**Telling Write**:
A write that could have shown an entry of a **Layout File** wrong and did not. Only these count toward `tested`. A plain number or an address agrees with nearly every write, so its writes never tell.
_Avoid_: Good write, match, hit

**Snapshot**:
The numbered root hash over every file of a **Registry**. An answer comes from one Snapshot, and a **Stream** or a **Row** can be made again from the same one.
_Avoid_: Version, release, backup

**Archive**:
The part of a **Registry** that keeps each block with its **Change List** as a node served it, since nodes drop the list about a day and a half later.
_Avoid_: Archive node, history

### Asking somebody else

**Provider**:
Something outside this machine that can be asked: a node, an ABI repository, a name resolver or a history index. Nothing it says is trusted, and only a node is required.
_Avoid_: API, indexer, service

**Archive Node**:
A node that keeps all state and every receipt. The ones in a **Chain**'s profile are asked for what its built-in node has no more, and an answer names them. None stands behind a node that somebody named.
_Avoid_: Archive (alone, in text), fallback, backup node

**Fold**:
Many calls of contracts sent as one call of `Multicall3`, so that they see one state and take one round trip. A call that says who calls is never in one.
_Avoid_: Multicall, batch (for a fold)

**Gateway**:
A web server that a contract names for an answer it does not have on the chain, by [ERC-3668](https://eips.ethereum.org/EIPS/eip-3668). The contract checks what it gives.
_Avoid_: Offchain resolver, oracle

**Told Value**:
A value that a **Provider** said and nothing checked. It never becomes a checked input: a check starts again from bytes and a **Trusted Head**.
_Avoid_: Unverified value, cached value

**Label**:
A name that the rules or a user's own files give an address. Only a Label, an ENS name or the **Handle** of an account can stand for an address in a question. A name read from the chain, such as a token's symbol, never does.
_Avoid_: Tag, alias

### Reading a chain

**Chain**:
An EVM chain, known by its chain id, with a profile that says whom to ask about it.
_Avoid_: Network (as a type), L2

**Trusted Head**:
The newest and the newest final block that something other than the data's own server vouches for: a sync committee, or whoever chose a recording. Every check starts from it.
_Avoid_: Latest block, node head

**Code Identity**:
Which code an account runs at a block and a block access index: its own, or the code of the account a proxy names there. It is never asked at the head when the question is about an earlier point.
_Avoid_: Current implementation, proxy target

**Session**:
The memory of one agent or person: its **Handles**, its baselines for `--delta` and its place in `tail`. No session changes what another is told.
_Avoid_: User, connection, profile

**Handle**:
A short name that a **Session** gives to something it printed: `@c1` for an account, with code or without, `@tx1` for a transaction, `@v1` for a **View**, `@e1` for a **Decoded Event**, `@s1` for a **Simulation** and `@w1` for a storage write. It never comes to name something else, and it keeps the ENS name that its address came from.
_Avoid_: Alias, index, id

**Decoded Event**:
A log with the names its ABI gives it.
_Avoid_: Fact, write

**Activity**:
What happened in a stretch of blocks, as transactions, **Decoded Events** and token movements.
_Avoid_: History, feed

**Simulation**:
A transaction, or several in order, run on the state of a block and never sent.
_Avoid_: Dry run, trace, preview

**Override**:
Something that a **Simulation** takes to be there and that is not: a balance, a slot, code, or what a getter returns. An answer says how many it was made with.
_Avoid_: Cheat, mock, patch

**Amount**:
A quantity of a token: its whole number, the token's decimals and the token.
_Avoid_: Value, balance

**Unit Rule**:
Data that says which token an output of a function, or a field of an event, is an **Amount** of. It is keyed by signature, and can be held to one contract where others use the same signature for something else. A number that no Unit Rule covers is printed whole.
_Avoid_: Formatter, heuristic

### Output and trust

**Fact**:
One graded record of one state change at a chain, a block, a block access index, an account and a subject. Anyone who holds the same **Change List**, **Key Hints** and **Layout Files** computes the same bytes.
_Avoid_: Event, decoded log, explorer row

**Stream**:
The ordered **Facts** of one block, under a header that names every input they were computed from.
_Avoid_: Block diff, event feed

**Trust Grade**:
A separate claim attached to a **Fact** or **View** line that says what was checked: `chain`, `hash`, `build`, `getter`, `tested`, `view` or `dark`. Grades are printed as a set and never blended into a score.
_Avoid_: Confidence score, blended badge

**Trust Badge**:
The one or two words at the top of an answer that say where its values and its names came from. The value word is `rpc`, `proven` or `simulated`, and the weakest one among the values shown. The name word is the **Name Origin**, and is left out for exact source. The two are separate claims.
_Avoid_: Score, status

**Name Origin**:
Where a name came from: exact source, partial source, a build on this machine, a file the user gives, a signature database or a **Label**. It is no **Trust Grade** and earns none.
_Avoid_: Confidence

**Located Write**:
A storage write whose **Slot Path** is checked by hashing and which has no graded name yet.
_Avoid_: Partial decode, unnamed mapping

**Dark Write**:
A storage write that is neither named nor located, including a low fixed slot with no **Layout File**. Dark Writes are always counted and shown.
_Avoid_: Unknown slot, ignored write

**View**:
A derived value from a contract's own read function. Run here on checked state, it is kept with its **Read Set**. Asked of a node, it is a **Told Value**.
_Avoid_: Slot name, cached call

**Read Set**:
Everything a **View** read while it ran: storage slots, account balances, account code and block environment fields. A change to any of them is the only thing that can change the **View**.
_Avoid_: Access list, dependency cache

**Access Hint**:
The places that a node expects a run to read. It chooses what is proven first and is no evidence: the **Read Set** is what the run read.
_Avoid_: Access list (for a **Read Set**), prefetch list

**Step**:
One point where a **View** moved: another block with its clock, or the writes at one block access index. A step holds the answer right before and right after, and the **Facts** that made it. The steps of a block join up from the old value to the new one.
_Avoid_: Contribution, share, diff

**Row**:
One block of the scoreboard: how many storage writes get a place with the block alone, with code, with **Recipes** and with **Key Hints**, how many get a graded name, and how many are **Dark Writes**. It says `named and checked` or `named (unverified)`, and which **Snapshot** it was made with.
_Avoid_: Coverage score, benchmark result
