# The search profile is a table, and what a caller supplies comes first

The key search decides which writes get a place, so it decides bytes. A second decoder has to be able to repeat it without reading this code. So the profile is a table of stages: where each starts, which keys it hashes there and in which order. One interpreter in `ethm-core` runs the table, and [`docs/format-v1.md`](../format-v1.md) prints the same table with every bound and tie-break. `FORMAT = 1` is frozen with it.

Work goes from what is exact to what is guessed. An account's own layout is followed first, then supplied hints, and the stages look only for what is left. A layout knows the positions, the hash order and the key types, so it costs few hashes and settles readings that a hash alone cannot.

## Considered Options

- **Search first and match layouts afterwards.** The search then spends its bounds on slots a layout would have placed, and cannot reach a mapping at a position or under a key type it does not guess.
- **A bound on the total number of hashes.** It is simple to state, but a transaction then gets fewer tries because an unrelated one took them, and adding a layout changes the place of another account's write.
- **Hash everything a transaction shows at every position.** It places a few more writes for many times the hashes.

## Consequences

- A key places only writes of transactions that show it, so a layout or a hint never changes the place of another transaction's write. A key that one transaction shows and another uses is not found when the stage is an `open` one, and a Key Hint is the way to supply it.
- When two hashes reach one slot, the nearest wins, then the shortest path, then the lowest path bytes. The order in which hashes are computed is free, so the search batches them and can be made faster without a new format.
- A changed stage, bound or key class changes which writes are dark. It is a new format number and a new page.
- `crates/ethm-core/tests/second_decoder` is a plain decoder written from the page. It shares no search, path or RLP code with the crate, and the two must give the same bytes.
