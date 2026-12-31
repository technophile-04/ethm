# Format 1

This page is everything a second decoder needs to reproduce a Stream byte for byte: which keys are tried in which order, how a tie is broken, and how the result is written as RLP. `FORMAT = 1` in a Stream header means these rules and no others. Any change to them is a new format number.

Two decoders that follow this page get the same Stream hash for the same inputs, on any machine. Every bound is a count and never time. A test compares the profile tables below with the ones the search runs.

Names of values come from [EIP-8317](https://eips.ethereum.org/EIPS/eip-8317) Layout Files, and that EIP owns how a type maps to slots. This page says how a layout guides the search and how its answer is written.

## Inputs

| Input | Where it comes from |
| --- | --- |
| Block | The header, the Change List ([EIP-7928](https://eips.ethereum.org/EIPS/eip-7928)), the transactions and the receipts of one block |
| Layouts | Layout Files, each assigned to an account from a block access index on, with their evidence |
| Hints | Pairs of a slot and a Slot Path that hashes to it. One hint per slot. A path whose `Add` step moves 2^32 slots or more, forward or back, is refused: see below |
| Prior values | Optional: the value of a slot, or the code of an account, before the block |

The bound on a hint is a narrowing of this format, made before its first release and before any archive was published. A decoder from before it takes a hint with any distance. It is about supplied hints alone: no Stream made without them changes. From the first release on, such a change is a new format number.

Transaction `n`, counted from 0, has block access index `n + 1`. Index 0 is what runs before the transactions, and an index past the last transaction is what runs after them. Neither belongs to a transaction. Lists of the block (accounts, slots, changes, logs) are read in the order the block holds them.

### From a recording to checked bytes

The caller supplies the chain id and the expected block hash. Check `keccak256(header RLP)` against that hash before reading the header. In the execution headers in the recordings, fields 4 and 5 are the transaction and receipt roots, 8 is the block number and 11 is the timestamp (counting from 0). Field 21, when present, is the Change List commitment. A slot number can follow it, so taking the last field does not work.

Hash the following RLP for the Change List, including on a block with no commitment. The outermost list contains the accounts directly.

```text
change list  account*
account      [address, storage*, read slot*, balance*, nonce*, code*]
storage      [slot, [index, post value]*]
balance      [index, post balance]
nonce        [index, post nonce]
code         [index, new code bytes]
```

The address is 20 bytes. Every other scalar except code is an integer, including a slot or value received as padded hex. The RPC spellings `slot/slotChanges/blockAccessIndex` and `key/changes/index` give the same triple. `postValue`, `postBalance` and `postNonce` also appear as `value`, and `newCode` as `code`. Keep every empty list. Check the hash against field 21 before interpreting the list. A mismatch is an error. A match gives grade `chain`. An explicitly accepted list without a commitment gives grade `unverified` and still contributes its computed hash to the Stream.

Hash the lists in the order received. With or without a commitment, reject repeated account addresses, repeated storage change slots within an account and repeated indices within any one slot's changes or any one balance, nonce or code list. Each index is an unsigned 32-bit integer. Read changes within each such list in increasing index order when finding the preceding value, including for named values.

Check the two ordered Ethereum trie roots before using the transactions and logs. Each key is the RLP of the zero-based transaction number. Each value is the signed transaction or receipt in its block encoding, including the type byte for typed envelopes.

A transaction that declares a chain id must agree with the caller's chain id. For a legacy transaction with `v >= 35`, check the chain id `floor((v - 35) / 2)` even when the RPC response omits `chainId`. Legacy signatures with `v` of 27 or 28 carry no chain id.

Take the called account and input from the transaction (no called account for creation), and the emitter, topics and data from the receipt. RPC annotations such as `from` and `logIndex` do not enter the calculation.

## Finding the place of a write

### Targets

A **target** is one slot one account wrote, when the slot is at least `FIXED_BELOW`. A lower slot is a fixed position: no hash leads to it, and it gets no path unless a layout names it. A slot is **touched** when any account of the Change List read or wrote it and it is at least `FIXED_BELOW`.

A hash `h` **reaches** a slot `s` when `h <= s < h + SPAN`. A path that evaluates to `h` then places `s`, with `s - h` added as its last step.

### Order of work

Three sources can place a target. The first one that has a place for it wins:

1. The account's own layouts (Step 0).
2. The hint for its slot.
3. The stages of the profile, in order. When the caller supplied code, the code stages run after them.

The stages run on the block alone. They never see what a layout or a hint placed, so nothing a caller adds can take the place of another write away. In the rules of the stages, a target is **unplaced** when no earlier stage placed it, whatever the other two sources say. A target one stage placed is never placed again by a later one.

Once every target has a place from one of the three, the stages that are left change nothing, and a decoder may stop there.

### How a stage runs

A stage reads only what earlier stages found. It hashes every combination it describes, collects each hash that reaches a touched slot, and places writes only after the last one. The hits are sorted, and each target takes the first one that reaches it:

1. the nearest hash, which is the highest one;
2. then the path with the fewest steps;
3. then the path whose canonical bytes are lowest.

So the order of hashing never shows in the answer.

An `open` stage runs only for transactions that wrote a target with no place when the stage starts, and a hit places only writes of transactions that show every key of its path. An `all` stage runs for every transaction, and its hits place any target. In both, every key of one path comes from one transaction. `Clock`, `Small`, `Accounts` and `Untied` keys are shown by every transaction the stage runs for.

A target written only at index 0 or after the last transaction belongs to no transaction. The `all` stages place it like any other, and no `open` stage does. In a block with no transactions the `all` stages still run, with what needs none: the roots, the arrays, and the keys of `Small`. No `open` stage runs there.

A hit found from `Inside` or `Code` places only writes of the accounts its starting place belongs to. This restriction applies to that stage alone. For a later `Inside` stage, remember every account that read or wrote a slot the new hash reaches, even if another account supplied the code.

### The stages

| # | Runs for | At | Hash |
| --- | --- | --- | --- |
| 1 | all | Roots | Itself |
| 2 | all | Low(0, 64) | Array |
| 3 | all | Low(0, 16), Names | KeySlot [Named(512), Small(256)] |
| 4 | open | Low(16, 320) | KeySlot [Named(512), Small(16)] |
| 5 | open | Low(0, 32), Names | KeySlot [Shown(512)] |
| 6 | open | Low(0, 16) | KeySlot [Parts(512), Hashes(256)] |
| 7 | open | Low(0, 64) | KeySlot Text |
| 8 | open | Inside(24) | Array |
| 9 | open | Inside(8) | KeySlot [Own(32), Clock, Small(16)] |
| 10 | open | Low(0, 16), Names | KeySlot [Own(12)] × [Own(12), Clock] |
| 11 | open | Low(0, 16) | KeySlot [Near(64)] |
| 12 | open | Inside(6) | KeySlot [Near(128)] |
| 13 | open | Low(0, 4) | KeySlot [Named(6)] × [Named(6)] × [Named(6)] |
| 14 | open | Low(0, 16) | KeySlot [Own(32)] × [Own(32), Clock] |
| 15 | open | Low(0, 8) | KeySlot [Near(256)] |
| 16 | open | Low(0, 6) | KeySlot [OwnTopics(8)] × [Parts(512), Shown(512)] |
| 17 | open | Low(0, 12) | KeySlot [Named(24)] × [Named(24)] |
| 18 | open | Low(0, 12) | KeySlot [OwnTopics(5)] × [Untied(512)] |
| 19 | open | Low(0, 32) | SlotKey [Named(512), Shown(512), Small(16)] |
| 20 | open | Low(0, 64) | SlotKey Text |
| 21 | open | Inside(8) | SlotKey [Own(16), Small(16)] |
| 22 | open | Low(0, 32) | SlotKey [OwnTopics(8)] × [OwnTopics(8)] |

`keccak256(a ‖ b)` is key `a` at position `b` in Solidity and key `b` at position `a` in Vyper, and the hash cannot say which. So every `KeySlot` stage comes before any `SlotKey` one.

The code stages:

| # | Runs for | At | Hash |
| --- | --- | --- | --- |
| 1 | open | Code(4) | KeySlot [Named(512), Shown(512), Small(16)] |
| 2 | open | Code(4) | KeySlot [Own(12)] × [Own(12), Clock] |
| 3 | open | Code(4) | Array |
| 4 | open | Inside(24) | Array |
| 5 | open | Inside(8) | KeySlot [Own(32), Clock, Small(16)] |

**Hash** is what a stage does at each starting slot `p`:

| Form | Hash | Step added to the path |
| --- | --- | --- |
| Itself | `p`, which is a hash already | none |
| Array | `keccak256(p)` | deref |
| KeySlot | `keccak256(key ‖ p)` for each 32-byte key of the brackets | word key, key first |
| SlotKey | `keccak256(p ‖ key)` | word key, slot first |
| KeySlot Text | `keccak256(text ‖ p)` for each text of the transaction | raw key, key first |
| SlotKey Text | `keccak256(p ‖ keccak256(text))` | hashed key, slot first |

`[a] × [b]` is one mapping inside another: every key of `a` at `p`, then every key of `b` at each hash that gives, whether or not that first hash reaches anything.

**At** is where the starting slots are:

- `Low(from, to)`: the slots `from` to `to - 1`.
- `Roots`: each known root below, by itself.
- `Names`: each listed mapping slot of the known ERC-7201 namespaces, as the namespace root plus that slot.
- `Inside(n)`: the first `n` slots from each hash found so far, see below.
- `Code(n)`: the first `n` slots from each constant in the code of an account with an unplaced target, for the transactions that wrote one of them. The path starts at the constant as a fixed slot.

### Inside a found place

Every hit of a stage is remembered under its hash, with the path that sorted first in the earliest stage that found it, every transaction any hit on that hash showed its keys in, and the accounts that touched a slot it reaches. What a layout or a hint placed is remembered only when a stage finds it too. A later `Inside` stage starts from them, lowest hash first:

- **For `Array`**, a place takes part when one of its accounts has an unplaced target, with all of its transactions, whether or not each of them still has one.
- **For a mapping**, a place takes part only in the hash order of the first key step of its own path, or in both when that path has none. It takes part for each of its transactions that is running in this stage and has an unplaced target in one of the place's accounts. A transaction starts from at most `INSIDE_PLACES` places.
- **With `Near` keys**, a transaction also needs one of the place's accounts to have logged one of its seeds.

### Keys

A key is a 32-byte word. An address is padded with zeros on the left. Each class below is an ordered list for one transaction with no word in it twice, and `Class(n)` is its first `n` words.

Keep the first occurrence. The transaction position in Shown is the zero-based number `n`. The packed scan includes the selector. The written values in Shown are storage values in account and slot order. In a hash input, slots and integer keys take exactly 32 bytes, big-endian. A text step carries the original text bytes even when its encoding calls for hashing them before concatenation.

| Class | Words, in order |
| --- | --- |
| Named | The accounts with a nonce change in the transaction. The account it calls. For each log: its emitter, then its topics after the first |
| Shown | For each log, the first `LOG_WORDS` words of its data. The first `CALLDATA_WORDS` words of the calldata after the 4-byte selector. Every account of the Change List whose 20 bytes appear anywhere in the first `PACKED_SCAN` bytes of the calldata, by position. The accounts with a storage, balance or code change in the transaction. The first `WRITTEN_WORDS` values it wrote, counted before repeats are dropped. The block number, the block time, the position of the transaction. A word that is in Named is left out |
| Parts | For each distinct word `w` of the log data and calldata that Shown begins with, words that are also in Named included: when `w >> 160` is not zero, `w >> 96`, the low 160 bits, `w >> 128`, the low 128 bits. Then `w >> 8` and `w >> 64`, each when not zero |
| Hashes | For each log: `keccak256` of its data when longer than 32 bytes, then of each of its first `LOG_WORDS / 2` aligned 64-byte pieces. `keccak256` of the calldata after the selector when longer than 32 bytes. `keccak256` of the first `LOG_WORDS` 64-byte windows of it, 32 bytes apart. `keccak256` of each text |
| OwnTopics | The first two words of Named. The topics after the first of each log whose emitter wrote a target in the transaction |
| Own | OwnTopics. The first `LOG_WORDS` words of the data of each such log. The accounts that wrote a target in the transaction |
| Near(r) | Every integer from `s - r` to `s + r` for each seed `s`, modulo 2^256 |
| Clock | The block number and the block time |
| Small(n) | The integers 0 to `n - 1` |
| Accounts | Every account of the Change List |
| Untied(n) | The accounts the Change List lists with no change of any kind, lowest address first, the first `n` |

A **word** of a byte string is 32 aligned bytes. A tail shorter than that is not one.

A **seed** is a two's complement integer whose magnitude is from `NEAR_LOWEST` to `NEAR_HIGHEST`. Seeds are read from the topics after the first and then the first `LOG_WORDS` data words of each log whose emitter wrote a target in the transaction, and the first `NEAR_SEEDS` distinct ones count.

A **text** is a byte string as the ABI writes it: a word that is a length from 1 to `TEXT_BYTES`, followed by that many bytes. Texts are read at each of the first `CALLDATA_WORDS` word positions of each log's data and then of the calldata after the selector, and the first `TEXTS` distinct ones count.

A **constant** of code is the operand of a `PUSH32` that is at least 2^128 and has more than 64 zero bits. Operands are skipped as the EVM skips them. The first `CODE_CONSTANTS` distinct ones count.

### Bounds

| Name | Value |
| --- | --- |
| `FIXED_BELOW` | 4294967296 |
| `SPAN` | 16777216 |
| `LOG_WORDS` | 16 |
| `CALLDATA_WORDS` | 64 |
| `PACKED_SCAN` | 4096 |
| `WRITTEN_WORDS` | 32 |
| `TEXTS` | 4 |
| `TEXT_BYTES` | 256 |
| `NEAR_SEEDS` | 4 |
| `NEAR_LOWEST` | 256 |
| `NEAR_HIGHEST` | 8388607 |
| `INSIDE_PLACES` | 64 |
| `CODE_CONSTANTS` | 16 |
| `ROOT_LIMIT` | 1024 |
| `VISIT_LIMIT` | 8192 |
| `PLAN_ELEMENTS` | 16 |
| `PLAN_DEPTH` | 8 |
| `GUIDE_DEPTH` | 4 |
| `GUIDE_HASHES` | 4194304 |
| `GUIDE_WHOLE_FIRST` | 2 |
| `GUIDE_WHOLE_INNER` | 1 |

### Known roots

The three [ERC-1967](https://eips.ethereum.org/EIPS/eip-1967) slots: `implementation`, `admin` and `beacon`.

For a role `r`, hash the UTF-8 bytes of `eip1967.proxy.` followed by `r` and subtract 1 from the resulting integer. For an ERC-7201 namespace `s`, hash its UTF-8 bytes, subtract 1, hash the 32-byte result and clear the low eight bits. Subtraction is modulo 2^256. The path carries the role number or the full namespace string, before derivation.

[ERC-7201](https://eips.ethereum.org/EIPS/eip-7201) namespaces, with the slots of each that hold a mapping:

| Namespace | Mapping slots |
| --- | --- |
| `openzeppelin.storage.ERC20` | 0, 1 |
| `openzeppelin.storage.ERC721` | 2, 3, 4, 5 |
| `openzeppelin.storage.ERC1155` | 0, 1 |
| `openzeppelin.storage.AccessControl` | 0 |
| `openzeppelin.storage.Nonces` | 0 |
| `openzeppelin.storage.ERC721Enumerable` | 0, 1, 3 |
| `openzeppelin.storage.ERC4626` | 0 |
| `openzeppelin.storage.Votes` | 0, 1 |

ERC-7201 namespaces that hold plain values:

- `openzeppelin.storage.Ownable`
- `openzeppelin.storage.Ownable2Step`
- `openzeppelin.storage.Pausable`
- `openzeppelin.storage.ReentrancyGuard`
- `openzeppelin.storage.Initializable`
- `openzeppelin.storage.EIP712`

Strings whose plain `keccak256` is the slot:

- `org.zeppelinos.proxy.implementation`
- `org.zeppelinos.proxy.admin`
- `org.zeppelinos.proxy.owner`
- `diamond.standard.diamond.storage`

### Step 0: following a layout

A layout says where its hashed storage starts, how the levels follow each other, and the hash order and key type of each.

For each account with a target, the layouts assigned to it are followed one after the other, the earliest assigned first and each layout once. Each is followed as if it were the only one: for every target of the account, with the keys of every transaction that wrote one. A target takes the place of the first layout that leads to it. So a second layout takes no place away, and a key that one transaction shows may place another's write to the same account.

#### What a layout declares

A type is **hashed** when its contents sit behind a hash of its slot:

| Compiler | Hashed types | Mapping hash | Text key |
| --- | --- | --- | --- |
| Solidity, and `manual` files | mapping, dynamic array, `string`, `bytes` | key first | raw |
| Vyper from 0.2.13 | mapping | slot first | hashed |
| Vyper before 0.2.13 | mapping, struct, fixed array, `string`, `bytes` | slot first | hashed |

Ignore a leading `v` in a Vyper compiler version. From 0.2.13 on, Vyper keeps a dynamic array in place with its length first and its elements from the next slot on. Before 0.2.13 a variable, a struct member and an array element each take one slot. For a `string` or `bytes` declared at slot `p` before 0.2.13, the length is at `keccak256(word(p))` and the data starts one slot after the length. The declaration slot itself holds no named length.

Both `inplace_array` and `dynamic_array` name the element type in `value`. A fixed array supplies `length`. Solidity packs consecutive small scalar elements into a slot, lowest bits first, without splitting an element across slots. Vyper gives each element at least one slot. For an in-place Vyper `DynArray`, `String` or `Bytes`, the region of `numberOfBytes` includes the length slot. The next entry beyond that region is outside the value. A `custom` base slot derivation uses the entry's explicit `slot`.

A **walk** starts at a place and collects the hashed types it can get to with no hash. It enters a type, notes it when it is hashed, and then enters each struct member in file order, or each of the first `PLAN_ELEMENTS` elements of an array, fixed or dynamic. It never goes through a hash.

- The **roots** of a layout are what the walks from its entries find, in file order. A root is the entry's own position and the distance walked.
- The **levels** of a hashed type are what the walk from its contents finds, in walk order, each with its distance from the hash. The contents of a mapping are its value, and those of any other hashed type are its members or elements.

Every hashed type of the file has levels, used by an entry or not. The types are taken by identifier, lowest bytes first. A layout joined from several files has their entries and types one file after the other, in the order they were joined, and leaves out an entry that restates an earlier one. For an in-place scalar, compare the resolved slot, byte offset, storage convention, width, value kind and enum names. Keep the first entry and its evidence even if the later file uses a different label or type identifier.

- An entry and the value of a mapping are at depth 0, and what is directly behind any other hash is at depth 1. A member or an element is one deeper than what holds it. Nothing deeper than `PLAN_DEPTH` is entered.
- The walks for the roots enter at most `VISIT_LIMIT` types together. The walks for the levels share a second count of `VISIT_LIMIT`, over all types in the order above.
- A layout has at most `ROOT_LIMIT` roots, and one type at most `ROOT_LIMIT` levels: the first ones found.

#### Following it

From each root the search takes the hashing step of its type, then goes on to the levels inside, up to `GUIDE_DEPTH` steps. An array and every other hashed type that is no mapping takes the step of Array.

| Level | Keys |
| --- | --- |
| first | [Named(512), Shown(512), Parts(512), Hashes(256), Near(512), Clock, Small(256), Accounts] |
| inner | [Own(24), Named(24), Near(64), Clock, Small(16)] |

- The first step tries the keys of both rows. Every later step tries those of the second.
- A key is tried only when it is a value of the mapping's key type, padded as `abi.encode` pads it.
- When the key type takes at most `GUIDE_WHOLE_FIRST` bytes at the first step, or `GUIDE_WHOLE_INNER` bytes at a later one, and is no address, every value of the type is tried in place of the keys above. Every transaction shows them.
- A mapping keyed by a string or bytes takes each text of the transaction.
- The search goes inside a key when its hash reaches a target of the account, for the transactions that show the key. It also goes inside every other key a later step would try, for the transactions that would try it there. A key is hashed once at each starting slot and gone inside at most once.
- An array or a text key is always gone inside.
- Every key further in comes from the transactions the step was for.

One layout of one account may take `GUIDE_HASHES` hashes. A step costs one hash for each of its keys at each starting slot, and an array or a text costs one at each. When what is left does not pay for every starting slot, the step takes the first ones it does pay for, and the walk ends there: nothing is hashed after it, and what it found counts.

Only that bound makes the order of the walk matter:

1. Roots of one type are hashed together, in the order of the roots. The types are taken in the order above.
2. A mapping step hashes all of its keys at the first starting slot, then at the next. The keys that belong to some transactions come first, then those every transaction shows (`Clock`, `Small`, `Accounts`, whole key types), each lowest first.
3. It then goes inside the keys whose hash reached a target, and after them inside the others. Both are grouped by the transactions they are for, the lowest list of transactions first.
4. Each group goes through the levels inside in walk order, to their full depth. Its hashes are the next starting slots, in the order they were made.
5. A text key is one step for each text of each transaction, and goes to its full depth before the next text.

A hit counts when it reaches a target of the account and the layout holds a value there at that path. Hits are sorted as in a stage.

## From places to Facts

There is one Fact per entry of the Change List: per slot and index for storage, and per index for a balance, a nonce or code. `new` is the value the list gives, or `keccak256` of the code.

- **`old`** is the supplied prior value for the first write of a slot, and the write before it for each later one. A balance or a nonce has the change before it in the block, and nothing for the first. Code never has one. Nothing is guessed.
- **Naming.** Use the assignment for the account with the greatest starting index at or before the write. Assigning again at the same account and starting index replaces the earlier assignment for the search, naming and layout root. Ask that layout for the values at the found path. When it holds none there, it is asked for the values at the slot as a fixed position, and its answer then gives the path. A slot it says nothing about has no naming. A naming has the layout id of the file its first value was read from, which for a joined layout is one of the files and not the joined id.
- **Name grades** are the ones every value named in the slot has earned from the evidence of its own Layout File, under the assignment in use at that index. A file with no evidence has earned none. See below.
- **`unexplained`** is the changed bits (`old ^ new`, or `new` when `old` is unknown) that no named value covers or that more than one covers. With no naming it is all changed bits.
- **Key origin** is `supplied` when the path is the one a hint gave, `committed` when any other path has a key, and `none` otherwise. A path the layout answered with, because it held nothing at the hint's, is not supplied.
- **A contradiction takes the names away.** A write contradicts a layout when a changed bit is unexplained or covered twice, or when the bytes are not a value of the type. That is held against every top-level entry with a value in the slot, each in the file it was read from. An entry that any supplied evidence already holds a contradiction for counts the same.

  Every Fact with a value of such an entry of such a file loses its naming: in the whole block, for every account and every joined layout that uses the file. Its `unexplained` is all changed bits. Its path and key origin are again those of the place found for the slot. When none was found, it keeps the path the layout answered with if that has a hashing step, and has no path otherwise.

### What evidence earns

The evidence of a Layout File is an envelope beside it. A value is looked up by its labels joined with `.`, and its entry is the first label.

Look up the joined label in the envelope's `entries` object. Read `getter.kind` and the counts `live.writes`, `live.blocks` and `live.contradictions` there. The build fields are `build.match` and `build.hand_written`. The envelope's top-level `contradictions` list identifies each affected entry by `entry`. Intersect the sets of grades of all values in the slot. An empty intersection still allows a naming with an empty grade list.

| Name grade | Earned when |
| --- | --- |
| build | the `match` of the build is `exact`, and `hand_written` does not list the entry |
| getter | the evidence of the value has a getter of kind `identity` |
| tested | it counts at least 20 writes with a known old value, in at least 5 blocks, and no contradiction |

One contradiction listed for an entry takes all three from every value of it.

Facts are sorted by block access index, account, kind tag and slot.

## The log cross-check

The Stream header lists each standard event of the block with the slots that answer it.

The optional log position is zero-based within that transaction's receipt, counting every log, including ones that produce no check.

| Tag | Event | Told by |
| --- | --- | --- |
| 0 | ERC-20 `Transfer(address,address,uint256)` | 3 topics, 32 bytes of data |
| 1 | ERC-721 `Transfer(address,address,uint256)` | 4 topics |
| 2 | ERC-20 `Approval(address,address,uint256)` | 3 topics, 32 bytes of data |
| 3 | ERC-721 `Approval(address,address,uint256)` | 4 topics |
| 4 | `Upgraded(address)` | 2 topics |
| 5 | `AdminChanged(address,address)` | 1 topic, 64 bytes of data |
| 6 | `BeaconUpgraded(address)` | 2 topics |
| 7 | [EIP-7708](https://eips.ethereum.org/EIPS/eip-7708) ETH transfer | As tag 0, from `0xfffffffffffffffffffffffffffffffffffffffe` |

- **ETH transfer.** Matched when each party has a balance change in the transaction or is listed in the Change List. It has no slots. Any other event of that address is left out.
- **Upgrade events** name the ERC-1967 slot of their role. `Upgraded` and `AdminChanged` also name the ZeppelinOS slot, `org.zeppelinos.proxy.implementation` or `org.zeppelinos.proxy.admin`. The slots are those the emitter wrote in the transaction, and none is `log_without_write`.
- **Token events** name places by their keys: each non-zero holder of an ERC-20 transfer, the pair (owner, spender) in either order of an ERC-20 approval, the token id of an ERC-721 event. An ERC-721 approval of the zero address names nothing and is matched. An ERC-20 transfer between two zero addresses is unanswered.
- **A place is answered** by every slot the emitter wrote in the transaction whose path has exactly those keys, all of them words, and no deref. When there is none, it is answered by one slot the emitter touched in the block: the lowest that the keys lead to, from any of the slots 0 to 63 in either hash order, or by putting them in the path of any placed write of the emitter that takes that many keys.
- **When a place has no answer** use the final paths of the emitter’s storage Facts in the transaction, after naming and contradictions. Even a fixed slot below `FIXED_BELOW` can have a path. Leave out the event if any such Fact lacks a path, because that slot may be the answer. Otherwise the verdict is `log_without_write`.
- **`write_without_log`.** An account that wrote the slot of an upgrade event and did not log that event in the transaction gets one check per event, with every such slot and no log position. It holds for index 0 and for what runs after the transactions too.

Checks are sorted by index, log position with none last, account and event tag. Slots are sorted, each once.

## Canonical bytes

The bytes are RLP. An integer is its minimal big-endian bytes, and zero is the empty string. A boolean is the integer 0 or 1. An address and a hash are fixed-width strings. `T?` is the empty list for none and `[T]` for a value. `T*` is a list of any number. `tag` is a list with one integer. Decoding refuses any other spelling, bytes left over, and lists out of the order given.

```text
stream       [header, fact*]
stream hash  keccak256(stream)

header       [format, chain id, block number, block hash, value grade,
              change list hash, layout root, hint root, prior value root,
              [writes, named, located, dark], check*]
check        [index, account, event tag, log?, verdict tag, slot*]

fact         [coordinate, account, new, old?, value grade, kind]
coordinate   [chain id, block number, block hash, index]
kind         [0, slot, path?, key origin, naming?, unexplained]    storage
             [1]    balance
             [2]    nonce
             [3]    code
naming       [layout id, name grade*, key kind*, index*, value*]
value        [label*, value kind, lowest bit, bits, new, old?, changed?, valid, enum name?]

path         [root, step*]
root         [0, slot] | [1, role] | [2, namespace] | [3, string]
step         [0, key, encoding, order] | [1] | [2, offset]
```

The value grade, the key origin, a name grade, a key kind, a value kind, an encoding, an order, an event and a verdict are each a `tag`. A role is a plain integer.

The leading discriminants in `kind`, `root` and `step` are also plain integers. Encode slots, offsets, indices, masks (including `unexplained`) and the outer Fact's `new` and `old` as integers. A word key and the hashes in the header keep all 32 bytes. Encode labels, enum names and strings in roots as UTF-8. The fixed widths below apply to values inside a naming.

| Tag | Numbers |
| --- | --- |
| value grade | 0 chain, 1 unverified |
| key origin | 0 none, 1 committed, 2 supplied |
| name grade | 2 build, 3 getter, 4 tested, lowest first |
| kind of a key or a value | 0 uint, 1 int, 2 address, 3 bool, 4 bytes, 5 string, 6 length |
| root role | 0 implementation, 1 admin, 2 beacon |
| key encoding | 0 word, 1 raw, 2 hashed |
| hash order | 0 key then slot, 1 slot then key |
| verdict | 0 matched, 1 log without write, 2 write without log |

- **A path is in normal form.** A word key is 32 bytes. An offset is not zero, two offsets never follow each other, and none follows a `[0, slot]` root: it is added to the slot.
- **A path has a hashing step** when it has a key, a deref, or a root that is not a slot.
- **The bytes of a value**, `new` and `old`, are fixed by its kind. A number, an address, a bool or raw bytes inside a slot take `bits / 8` bytes, rounded up, big-endian with their leading zeros. A length and a slot of string or bytes data take all 32 bytes. A Solidity string or bytes value of up to 31 bytes is its content alone, and a longer one shows its length, with the kind `length`.
- **A value is not `valid`** when its bytes are no value of the type: a bool above 1, text that is not UTF-8, incorrect padding on an in-place Vyper scalar, or a Solidity string slot no compiler writes. That is a short form with a set bit past its content or a length above 31, or a long form (lowest bit 1) with a length under 32. Such a string slot is shown as all 32 bytes under its declared kind.
- **Vyper scalar padding.** An in-place scalar covers its whole slot for `unexplained` and `changed?`. Report the declared width in bits. A fixed `bytesN` occupies the high N bytes with zeros below. A signed integer is sign-extended above its width. Other scalars are zero-extended.
- **`old`** in a value is there when the old slot value is known and reads as the same kind. `changed?` is there when the old slot value is known. It says whether a bit the value covers changed.
- **`enum name?`** is there for a valid uint whose type lists a name for that number in the zero-based `enumValues` array.
- **In a naming**, `key kind*` says how to show each key of the path. `index*` holds the array indices of the first value. Slots of string or bytes data add no index. Each later value with the same label is the next element of a packed array. Values are sorted by lowest bit.
- **The class counts** are over storage Facts: `named` when a name grade is held and nothing is unexplained, else `located` when the path has a hashing step, else `dark`.

The roots of what the caller added:

```text
layout root       keccak256([[account, from index, layout id, envelope digests]*])
hint root         keccak256([[slot, path]*])
prior value root  keccak256([[account, slot, value]*, [account, keccak256(code)]*])
```

The entries of a root are sorted by their first fields, and an empty set is the hash of empty lists. A layout id is `keccak256` of the file as [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785) canonical JSON, and for a layout joined from several files `keccak256` of their ids one after the other. The envelope digests are one string: `keccak256` of each envelope as canonical JSON, 32 bytes each, sorted by the id of the file it is for.

Apply RFC 8785 to the Layout File as supplied, including `$comment`. For an envelope, first reconstruct the evidence record, then apply RFC 8785 and hash the result.

- Absent `entries` becomes `{}` and absent `contradictions` becomes `[]`. Omit a missing or null top-level `build` or `live`, and a missing or null per-entry `getter`. Within a build, absent `twins` and `hand_written` each become `[]`.
- Each entry has a `live` record. When missing or null it becomes `{"writes":0,"blocks":0,"contradictions":0,"last_block":null}`. A supplied record without `last_block` gets `"last_block":null`.
- Keep `status` if it is `superseded`. Otherwise set it to `active` when the contradictions list is empty and `contradicted` when it has items.
- Use lowercase hex for layout ids, code hashes, twins, getter selectors and account addresses, retaining their widths. Write each contradiction's `slot` and `mask` as minimal lowercase hex with a `0x` prefix, for example `0x0` and `0x3`.

With no envelope, the digest string is empty. An empty layout or hint set hashes `c0` in hex. Empty prior values hash `c2c0c0`.

For example, the [KenomicTestDollar envelope](../fixtures/layouts/sourcify/sepolia-kenomic-test-dollar.envelope.json) has digest `0x27361a329c71820c86cf42113a6b242983485a909c94e86b9834c5fcbcce1e6d` after restoring those four collections. The [independent decoder](../tools/reference-decoder/README.md) compares the full RLP including these roots.
