# A default answer is told, and types keep it apart from proven state

`ethm` made proof the only way to read anything. A question about a balance or a quote then waited for proofs that public nodes serve slowly or not at all, and people asked another tool. So there are two paths. By default an answer is **told**: a node or another **Provider** said it, nothing checked it, and the answer says so. With `--verify` it is **proven**: `ethm_core::verify` checked every byte against a trusted header, as before.

`show` and `call` are told. `ethm-query` answers them from what `ethm-providers` was told. `inspect`, `tail`, `diff`, `why` and `source` are on the proven path, and so is `show` with `--writes` or `--check-slot`, which ask for what only a proof can say. A call is not proven by `--verify` yet: the answer stays `rpc`, one line says so, and `why` runs the same function on checked state.

**Types keep the two apart.** Told data is made in `ethm-providers`, which links no kernel crate: not `ethm-core`, not `ethm-eip8317` and not `ethm-registry`. It cannot name a checked input, so no mistake in it can make one. `cargo xtask guardrails` fails on such a dependency, also through another crate or behind a feature that is off, although those crates are below it. The proven path uses the same transport, and what comes back is only bytes to it until `State` had them checked. Told data is cached in another directory than proven data.

**A missing proof and a failed one are two answers.** When there is nothing to check, because the node cannot give the proof or the chain has no trusted head, the answer stays told and one line says why. With `--strict` that is exit 3, and the answer is still printed. When a proof is there and does not hold, that is exit 4 and nothing is printed. A failed proof never falls back to the node's word: a node that serves a wrong proof is the case the check is for.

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
