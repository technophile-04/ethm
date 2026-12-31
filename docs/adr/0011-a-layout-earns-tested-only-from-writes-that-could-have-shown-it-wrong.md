# A layout earns `tested` only from writes that could have shown it wrong

Most contracts have no layout from a compiler. Anybody can write one, a program too, and `tested` is the grade for those: structure that agrees with 20 live writes in 5 blocks. But a file that calls each slot a `uint256` agrees with every write there will ever be. It explains every bit and says nothing, and a program that is paid for passing finds that file first.

**So a write counts only when it could have shown the entry wrong.** The rule is `Finding::Explained::telling` in `ethm-eip8317`, and every reader of evidence uses it. The old value has to be known, and one of these has to hold:

- the value is under a mapping key of type `address`, and the key has more than 64 bits, or under one that is text;
- the value is an `address`, it changed, and it has or had more than 64 bits;
- the value is a `bool`, and it changed;
- the value is a short `string` or `bytes` of more than 8 bytes, and it changed: its length has to fit its content.

A number, an enum, a length and raw bytes never count, packed or not, for any split of a word into numbers explains it. A small number passes for an address, so it does not count as one. An entry that does not count gets no grade, and its name is not printed as one. It takes nothing from the others.

**`ethm-registry gate` says yes or no.** It reads the writes itself. Of an envelope that came with the file it takes only what is against the layout. It refuses a file, with every reason, when:

- it is not valid, or is not bound to exactly one code hash;
- anything was ever recorded against it, or a write contradicts it now;
- a write is hashed from the slot of an entry whose type does not lead there;
- a label is a filler, such as `slot7`, `var_3`, `unknown` or `uint256`. A struct may have one, as `slot0` of Uniswap does, for its members have names;
- one label covers more than 256 plain values in place, or a gap was written;
- a getter of the contract returns another slot than the entry of its name;
- no entry has enough writes that count.

One bad entry stops the whole file. The entry can be left out, and a layout may be partial.

**Writes cannot test a name.** Two mappings from an address to a number look the same. `check-names` asks the contract: a public function with the entry's name, or the one a token standard has for it, is probed as in [ADR 0008](0008-a-view-is-one-call-and-its-causes-are-runs-at-real-points.md). When it returns another slot, that is a `getter_mismatch`: the entry loses its grades and the job exits 4. A function that computes its answer says nothing. A compiler's name stays, for the source can have a variable and a function of one name that are not about one slot; the difference is printed.

## Considered Options

- **A bound on the share of plain entries.** An honest pool is mostly numbers. The share says what a contract is and not whether the file is right.
- **Only a rule about labels.** A program finds better words in a second.
- **The rule in the gate alone.** A row, a wallet and another registry would then each read the same envelope and mean another thing by `tested`.
- **A person looks at each file.** That is the queue this is meant to end. A person can still look, and has the reasons.

## Consequences

- `totalSupply` of an honest layout has no grade from this. A getter gives it one.
- A wrong name with no public getter passes. `tested` says structure, and the output says `tested` and not `build`.
- The gate asks for the old value of each slot, which takes some seconds to a minute for each block on a public node. `--block-file` with `--codes` needs no node. It then knows only the old values it has read itself, and asks no getter.
- A run replaces the live counts of the one before, so running it twice on the same blocks counts them once. What was shown wrong stays.
