# A default answer is told, and types keep it apart from proven state

Amended by [ADR 0018](0018-access-hint-chooses-what-to-prove-first.md): `call --verify` proves the call.

`ethm` made proof the only way to read anything. A question about a balance or a quote then waited for proofs that public nodes serve slowly or not at all, and people asked another tool. So there are two paths. By default an answer is **told**: a node or another **Provider** said it, nothing checked it, and the answer says so. With `--verify` it is **proven**: `ethm_core::verify` checked every byte against a trusted header, as before.

`show`, `call`, `sim`, `logs`, `tail`, `diff`, `why` and `source` are told. `ethm-query` answers them from what `ethm-providers` was told. `inspect` is on the proven path, and so are `show`, `tail` and `diff` with `--writes`, and `show` with `--check-slot`, which ask for what only a proof can say. `why` is there too for a chain whose headers commit to Change Lists. With `--verify`, `source` proves which code runs. `call` and `sim` then run on checked state, and only their names are told ([ADR 0018](0018-access-hint-chooses-what-to-prove-first.md)).

`logs --verify` and `inspect` of an event are two more questions of `ethm-query` that read checked state. `State` holds every receipt of the blocks to the header, which also shows that no log was left out, and `ethm-query` picks and adds up the logs as it does with told ones. The answer is `proven` when a source of trust vouches for each of those headers. The names of events and the decimals of a token are still told, and the badge has its second word for the names. Which blocks a proven answer is about is read from checked headers too, since a node that says another time of a block would make the range shorter and nothing would show it.

`inspect` of an event asks for the proof first, by the hash of the block that its **Handle** was given for. Only a chain with no proofs falls back to the node's word, and with `--strict` nothing does.

A default `tail` or `diff` can have the count of the storage writes beside what it was told, where a node serves Change Lists. It never waits for that: a head that is trusted already makes it `proven`, and nobody is asked for one.

**Types keep the two apart.** Told data is made in `ethm-providers`, which links no kernel crate: not `ethm-core`, not `ethm-eip8317` and not `ethm-registry`. It cannot name a checked input, so no mistake in it can make one. `cargo xtask guardrails` fails on such a dependency, also through another crate or behind a feature that is off, although those crates are below it. The proven path uses the same transport, and what comes back is only bytes to it until `State` had them checked. Told data is cached in another directory than proven data.

**A missing proof and a failed one are two answers.** When there is nothing to check, because the node cannot give the proof or the chain has no trusted head, the answer stays told and one line says why. With `--strict` that is exit 3, and the answer is still printed. When a proof is there and does not hold, that is exit 4 and nothing is printed. A failed proof never falls back to the node's word: a node that serves a wrong proof is the case the check is for.

**An ENS name in the question is told on both paths.** No proof covers whose address a name is: a node ran the resolver. So each proven answer to a question with a name carries the name, prints that a node resolved it, and is turned down by `--strict` with exit 3. That also holds when nothing was written or nothing changed. The values keep their grades, since they are proven of the address that is printed. The handle of an account or a View keeps the name, and a question by the handle is held to the same rule. The address itself is not. A write, a transaction or an event found on the way is named by its own hash and place, so its handle keeps no name.

**No node gets an exception.** The default path takes the word of every node and labels it, so a development node on this machine needs no rule of its own. The proven path believes none, and no table of client names decides who is trusted. `State::admit` has no special case.

## Considered Options

- **Proof by default, made faster.** Most chains have no trusted head and many nodes serve no proofs of state that is a few minutes old. Speed does not help there.
- **A flag on each value that says whether it was checked.** Every function that takes a value would have to look at it, and one that forgets makes a told value a proven one.
- **Taking a development node at its word on the proven path.** It is the one node nobody needs a proof from. But then `proven` has an exception, and the exception is chosen by what a node says of itself.
- **Falling back to the node's word when a proof fails.** The answer would be least reliable just where somebody lied.

## Consequences

- `proven` never appears by accident on an answer that mixes the two. [ADR 0015](0015-the-trust-badge-is-two-claims-and-the-weakest-value-word-wins.md) has the words.
- "Nothing a `StateBackend` serves is used before `verify` passed it" is a rule of the proven path, and it has not changed. Neither have grades, Facts and Format 1.
- The error of the transport is its own type, and `ethm-state` turns it into the error of its backend seam. `ethm-providers` can tell more kinds of failure apart later and the seam does not have to.
- A test that a forbidden edge from `ethm-providers` is caught stands beside the rule in `xtask/src/guardrails.rs`.
