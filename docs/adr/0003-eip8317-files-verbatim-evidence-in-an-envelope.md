# EIP-8317 files verbatim, with evidence in a separate envelope

Layout Files are EIP-8317 files with nothing added, so any EIP-8317 reader can use them. The EIP's schema rejects extra properties at every level, so everything ethm adds lives in an envelope beside the file: where the layout came from, which name grades each entry has earned, its score against live writes and any contradiction.

Layouts are stored as one Layout Part per code hash and joined per account at a point in a block. A proxy's code hash does not change when its implementation does, and the EIP has no field for "applies while the implementation is X". Partial files are accepted and completeness is measured from live writes, because a layout taken from compiler output never lists slots written from assembly.

## Considered Options

- **A format of our own.** It would be easier to extend, and every other tool would need a converter to read it.
- **One complete file per account**, as the EIP text asks. Proxies and compiler output make that unworkable, and a complete file can still be produced as an export of the joined parts.

## Consequences

- Contracts whose runtime code holds immutables have a different code hash per instance, so parts can also bind by factory.
- Layouts that the EIP's `manual` language cannot express need a recipe that lives beside the layout files.
