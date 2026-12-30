# The search profile is a table, and what a caller supplies comes first

The key search decides which writes get a place, so it decides bytes. A second decoder has to be able to repeat it without reading this code. So the profile is a table of stages: where each starts, which keys it hashes there and in which order. One interpreter in `ethm-core` runs the table, and [`docs/format-v1.md`](../format-v1.md) prints the same table with every bound and tie-break. `FORMAT = 1` is frozen with it.

What is exact wins over what is guessed. A write takes the place its account's own layout leads to, then the one a supplied hint gives, then the one the stages find. A layout knows the positions, the hash order and the key types, so it costs few hashes and settles readings that a hash alone cannot. The stages run on the block alone and never see what was supplied, so supplying more can only place more.

## Considered Options

- **Search first and match layouts afterwards.** The search then spends its bounds on slots a layout would have placed, and cannot reach a mapping at a position or under a key type it does not guess.
- **Let the stages skip what a layout or a hint placed.** It saves hashes, but a place the stages then never find is one they cannot look inside of, and a hint for one write makes another go dark.
- **A bound on the total number of hashes.** It is simple to state, but a transaction then gets fewer tries because an unrelated one took them, and adding a layout changes the place of another account's write.
- **Hash everything a transaction shows at every position.** It places a few more writes for many times the hashes.

## Consequences

- In the stages a key places only writes of transactions that show it. A key that one transaction shows and another uses is not found when the stage is an `open` one, and a Key Hint is the way to supply it.
- A layout is tried with the keys of every transaction that wrote to its account, so it places such a write. Each layout of an account is followed as if it were the only one, so a second one takes no place away.
- A hint or a layout saves no stage unless every write then has a place.
- When two hashes reach one slot, the nearest wins, then the shortest path, then the lowest path bytes. The order in which hashes are computed is free, so the search batches them and can be made faster without a new format.
- A changed stage, bound or key class changes which writes are dark. It is a new format number and a new page.
- `crates/ethm-core/tests/second_decoder` is a plain decoder written from the page. It shares no search, path or RLP code with the crate, and the two must give the same bytes.
