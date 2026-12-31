# Trust grades are separate claims that are never blended

Amended by [ADR 0015](0015-the-trust-badge-is-two-claims-and-the-weakest-value-word-wins.md): an answer has a badge of two separate claims at its top. What is said here of grades holds.

Each Trust Grade is its own claim with its own check: `chain` says the value is committed, `hash` says the slot sits at this path, and `build`, `getter` and `tested` each say something different about a name. A line prints the set of grades it holds. There is no score, no average and no "verified" badge, because a blend hides which claim failed.

Name grades are held per layout entry and not per file. A contradiction clears every name grade of that entry at once, and the line falls back to located or dark. Writes that nothing explains are counted and shown in every output, because one confident wrong name does more harm than many dark lines.

## Considered Options

- **A confidence score.** Readers would have to learn what 0.8 means, and a bytecode match that has been shown not to prove a layout would still raise it.
- **One "verified" flag per contract.** It cannot say that a slot's place is proven while its name is only claimed.

## Consequences

- Policies such as "stop on anything dark" are predicates the reader chooses over the set. The core never decides for the reader.
- No amount of one kind of evidence becomes another grade.
