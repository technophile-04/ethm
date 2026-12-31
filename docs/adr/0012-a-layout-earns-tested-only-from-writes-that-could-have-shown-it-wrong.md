# A layout earns `tested` only from writes that could have shown it wrong

Most contracts have no layout from a compiler. Anybody can write one, a program too, and `tested` is the grade for those: structure that agrees with 20 live writes in 5 blocks. But a file that calls each slot a `uint256` agrees with every write there will ever be. It explains every bit and says nothing, and a program that is paid for passing finds that file first.

**So a write counts only when it could have shown the entry wrong.** The rule is `Finding::Explained::telling` in `ethm-eip8317`, and every reader of evidence uses it. The old value has to be known, and one of these has to hold:

- the value is no `address`, and it is under a mapping key of type `address`, and the key has more than 128 bits, or under one that is text;
- the value is a `bool`, and it changed;
- the value is a short `string` or `bytes` of more than 8 bytes, and it changed: its length has to fit its content.

A number, an enum, a length and raw bytes never count, packed or not, for any split of a word into numbers explains it.

**An `address` value never counts, under any key.** Every number below 2^160 is one. An amount of a token with 18 decimals has 67 to 126 bits, so a total supply that is called `address treasury` would agree with each write. The key does not help: a balance in a `mapping(address => address)` has an honest key and is still no address. No bound on the size tells them apart, for a price in Q96 form and an unlimited allowance of 160 bits are as wide as an address. As a key it is another matter. The slot is hashed from it, so it has to be the right word, and few numbers that are used as keys have more than 128 bits. An address with four zero bytes in front is lost by that, and its write counts for nothing.

An entry that does not count gets no grade, and its name is not printed as one. It takes nothing from the others.

**`ethm-registry gate` says yes or no.** It reads the writes itself. Of an envelope that came with the file it takes only what is against the layout. It refuses a file, with every reason, when:

- it is not valid, or is not bound to exactly one code hash;
- anything was ever recorded against it, or a write contradicts it now;
- a write is hashed from the slot of an entry whose type does not lead there;
- a label is a filler, such as `slot7`, `var_3`, `unknown` or `uint256`. A struct may have one, as `slot0` of Uniswap does, for its members have names;
- one label covers more than 256 plain values in place, or a gap was written;
- a getter of the contract returns another slot than the entry of its name;
- no entry has enough writes that count.

One bad entry stops the whole file. The entry can be left out, and a layout may be partial.

**Writes cannot test a name.** Two mappings from an address to a number look the same. `check-names` asks the contract: a public function with the entry's name, or the one a token standard has for it, is probed as in [ADR 0008](0008-a-view-is-one-call-and-its-causes-are-runs-at-real-points.md). When it returns another slot, that is a `getter_mismatch`: the entry loses its grades and the job exits 4. A function that computes its answer says nothing. Neither does the function a standard has for a common word, when its answer could not be in the entry: `owners` of a wallet is a mapping from an address and `ownerOf` takes a number, and `allowed` can be a list of flags and no allowance. An entry with fewer keys than the getter has arguments is still held against it, so that balances called `_allowances` are found; the price is that a quota in `mapping(address => uint256) allowed` is called wrong beside an `allowance`. A function with the entry's own name is held against it whatever the types. A compiler's name stays, for the source can have a variable and a function of one name that are not about one slot; the difference is printed.

## Considered Options

- **An `address` value that counts from some size on.** It was 64 bits first, and amounts pass that. See above for why no size is right.
- **A bound on the share of plain entries.** An honest pool is mostly numbers. The share says what a contract is and not whether the file is right.
- **Only a rule about labels.** A program finds better words in a second.
- **The rule in the gate alone.** A row, a wallet and another registry would then each read the same envelope and mean another thing by `tested`.
- **A person looks at each file.** That is the queue this is meant to end. A person can still look, and has the reasons.

## Consequences

- `totalSupply` of an honest layout has no grade from this, and neither do `owner`, the owners of an NFT or a mapping of delegates. A getter can give one.
- A wrong name with no public getter passes. `tested` says structure, and the output says `tested` and not `build`.
- The gate asks for the old value of each slot, which takes some seconds to a minute for each block on a public node. `--block-file` with `--codes` needs no node. It then knows only the old values it has read itself, and asks no getter.
- **`tested` from files is worth what the choice of the files is worth.** `--block-file` takes a block as the file has it. Its hash is checked, and nobody says that the block is on the chain. Before the fork a header does not commit to its Change List either, so there the writes are as good as who made the file. Whoever runs the gate picks the blocks and the code in `--codes`, and an envelope does not say how they were picked. So a pipeline that accepts layouts from strangers picks the blocks itself, and with a node: `--from` and `--to` take the block of the trusted chain. The option stays for tests and for archives a person has.
- A block counts once in a run, by its chain and number. A file that is given again adds nothing, and a branch with a block of the same number does not either.
- A run replaces the live counts of the one before, so running it twice on the same blocks counts them once. What was shown wrong stays.
