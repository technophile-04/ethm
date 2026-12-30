# Facts are a fixed calculation with canonical RLP bytes

Two strangers who decode the same block must get the same hash. So a Fact is the output of a fixed calculation, its canonical bytes are RLP, and JSON is a projection for reading that is never hashed. EIP-7928 already encodes its integers this way, so the Change List and the Facts share one rule.

The Stream header names every input the bytes depend on: the Change List hash, the layout set, the supplied hints, the supplied prior values and the format number. The search profile that bounds key recovery is part of the format. It is bounded by counts and never by time, and changing it bumps the format number.

## Considered Options

- **Hash the JSON.** Canonical JSON forms are fragile across languages: number formats, key order and string escaping all differ.
- **SSZ with a Merkle root per Stream.** It would let a reader prove one Fact without the rest. Nothing needs that yet, and it can be added beside RLP later.

## Consequences

- Raising a search bound changes which writes are dark, so it is a format release and not a tuning change.
- A second implementation can be tested byte for byte against this one.
