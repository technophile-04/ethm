# ethm

The language of reading live Ethereum state as named, checkable records. It covers the inputs a block commits to, the shared artifacts that give those inputs names, and the graded output a reader sees.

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

**Layout File**:
An [EIP-8317](https://eips.ethereum.org/EIPS/eip-8317) description of a contract's storage: each variable's name, type, slot, offset and slot formula, bound to a code hash, a factory or a deployment. Its evidence sits beside it in a separate envelope, never inside the file.
_Avoid_: ABI, storage map, schema dump

**Layout Part**:
A **Layout File** for one code hash, such as a proxy or one version of its implementation. Parts are joined into an account's layout at a point in a block.
_Avoid_: Partial schema, proxy ABI

### Output and trust

**Fact**:
One graded record of one state change at a chain, a block, a block access index, an account and a subject. Any reader who holds the same **Change List**, **Key Hints** and **Layout Files** computes the same bytes.
_Avoid_: Event, decoded log, explorer row

**Stream**:
The ordered **Facts** of one block, under a header that names every input they were computed from.
_Avoid_: Block diff, event feed

**Trust Grade**:
A separate claim attached to a **Fact** or **View** line that says what was checked: `chain`, `hash`, `build`, `getter`, `tested`, `view` or `dark`. Grades are printed as a set and never blended into a score.
_Avoid_: Confidence score, verified badge

**Located Write**:
A storage write whose **Slot Path** is checked by hashing and which has no graded name yet.
_Avoid_: Partial decode, unnamed mapping

**Dark Write**:
A storage write that is neither named nor located, including a low fixed slot with no **Layout File**. Dark Writes are always counted and shown.
_Avoid_: Unknown slot, ignored write

**View**:
A derived value computed by running a contract's own read function locally on checked state, kept with its **Read Set**.
_Avoid_: Slot name, cached call

**Read Set**:
Everything a **View** read while it ran: storage slots, account balances, account code and block environment fields. A change to any of them is the only thing that can change the **View**.
_Avoid_: Access list, dependency cache
