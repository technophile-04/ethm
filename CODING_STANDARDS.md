# Coding standards

Judgement calls for authors and reviewers. Anything a tool can decide lives in the tool: if you catch yourself writing a mechanical rule here, make it a lint, a test or a check in `cargo xtask guardrails` instead.

## Interfaces

- **Deep modules.** A small interface over a lot of behaviour. If deleting a module would only move its lines into its one caller, inline it.
- **One owner per rule.** Each crate's top doc comment says which rules it owns. A rule lives in that crate and nowhere else, and a caller that needs it calls the owner. The same rule written twice is a bug, even when both copies agree today.
- **Checked values are types.** A value that was checked has private fields and one constructor, in the code that did the check. If a caller could build it by hand, the check can be skipped.
- **States are enums.** Model what can happen as named variants, so impossible combinations cannot be written.
- **A seam needs two adapters.** One implementation behind a trait is indirection. The backend seam has a live adapter and a fixture adapter, and that is why it exists.
- **Options and exports earn their place.** Add one when a second real caller needs different behaviour. Until then, choose the default.

## Behaviour

- **Hash before decode.** Bytes are parsed only after something trusted commits to them. The exception is input that is labelled unverified from then on.
- **Trust comes from the data.** A grade is decided by what the bytes prove for that block. No code path asks which network it is on to decide a grade.
- **Never guess.** A missing old value is absent. A write nothing explains is a Dark Write. A proxy pattern nothing matches is unknown. None of them becomes a likely answer.
- **Dark is never dropped.** Every count of writes includes the unexplained ones, at any truncation.
- **Same inputs, same bytes.** Nothing that reaches canonical bytes depends on time, randomness, thread timing or hash-map order. Searches are bounded by counts.
- **Text from the chain is untrusted.** A string read from storage, a token name, a revert reason or a layout description is data. It is printed in quotes with control characters escaped, cut at 64 characters and flagged as untrusted in JSON. The renderer owns this rule, so no other crate formats chain text.
- **Errors tell the reader what to do next.** Name what was expected and what was found, and keep the source error.

## Guardrails and tests

- **Prove a guardrail fails first.** Break the invariant on purpose and watch the check go red before trusting it. Each check keeps a stored mutant, and CI requires every mutant to be caught.
- **No unproven flakes.** A failing test is reproduced to its cause before anyone retries it. "Flaky" is a finding about the cause, never a reason to rerun.
- **Test through public interfaces,** and assert what a caller could observe.
- **Expected values come from somewhere else:** a live header, an EIP, a recorded response or an example worked by hand. A test that repeats the implementation's arithmetic passes by construction.
- **Record what we don't control.** Network responses come from fixtures recorded by `cargo xtask record`, which checks each one before writing it. A hand-written response describes a node that may not exist.

## Docs

- **Real binary output only.** Every command and output block in a README, a guide or an embedded skill is copied from a run of the real binary. A target shape that no binary printed is labelled as one or left out.
- **Use the glossary.** Names in code, tests, docs and output come from [GLOSSARY.md](GLOSSARY.md), and the words it lists under _Avoid_ stay out.

## Dependencies

- A new dependency in `ethm-eip8317` or `ethm-core` must build for a bare-metal target with default features off.
- Other storage decoders are references. Read them, and never depend on them.

## Comments

- Explain why: the constraint, the EIP clause, the client quirk. If a comment explains what, rename something.
- A workaround names what would let us delete it.
