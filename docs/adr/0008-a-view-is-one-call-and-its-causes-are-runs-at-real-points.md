# A View is one call, and its causes are runs at real points

Amended by [ADR 0018](0018-access-hint-chooses-what-to-prove-first.md), which asks a node what to prove first, and [ADR 0019](0019-a-simulation-compares-the-node-with-a-local-run.md), which runs transactions beside Views.

`ethm-views` runs a contract's own function in a local EVM on state that `ethm-state` checked, and records everything the run read in a **Read Set**. When the answer moves, it says which writes moved it.

**A View is a call and nothing else.** A transaction also loads its sender, pays the block's beneficiary and warms accounts. None of that is the function's doing, and in the Read Set it would make every View depend on an account that moves in every block. So a View takes `revm`'s way for system calls: the caller is the zero address, no value is sent, and 50 million gas is the most it may use, which is what the largest clients allow `eth_call`.

**A cause is the difference between two runs.** A Change List has each value after each block access index, so the state is known at every point inside a block. The View is run with the old state in the new block, which is the clock's step, and then after each index that wrote something it reads. Each step is the real answer at a real point, so the steps cannot add up to anything but the whole change. What a run reads can change on the way, so the next index is looked for with the newest Read Set. No transaction is run.

**A block that touches nothing in the Read Set is skipped.** The EVM is deterministic, so the answer is the same. That holds only if everything a run can read is recorded: slots, balances, code, accounts that are not there, every field of the block, and the rules of the fork. A test compares skipping with a run at every block, on a recorded chain and a branch of it, and a stored mutant that forgets the block time must fail it.

**A list that no header commits to is not believed on its own.** The state at the end of the block is proven, so the View is run there once more. When the list does not lead to that answer, the change is told with no cause.

**A getter earns a name by returning its slot unchanged.** The function is run once, and then with other values in the slot: random ones, smaller ones and zero. It must return each of them, whole or in one fixed range of bits. The other slots it reads may only decide whether it answers. So each of them is changed as well, by one, by a bit in each byte, to zero and to random values, while the slot holds a value that is not zero. An answer that comes must be the slot's value. A run that fails says nothing: USDT refuses when `deprecated` is set and is still a getter, and a function that refuses after every change is not. The key and the position of a mapping come from what the run hashed. The names go into a Layout File bound to the hash of the code that runs, so code reached in a way that no known proxy pattern explains gives none.

## Considered Options

- **Tracing the block's transactions** to see which one moved a value. It needs every input of every transaction, costs a whole block for one number, and says what was executed and not why a function's answer is another one.
- **Splitting a change by formula**, such as the part from shares and the part from the rate. It needs to know each protocol's arithmetic, and the parts depend on the order they are taken in.
- **`eth_createAccessList` for the Read Set.** The node computes it, so nothing checks it, and it leaves out balances, code and the block.
- **The inspectors in `revm-inspectors`.** They record what a debugger shows. What is needed is one record of what was read and one of what was hashed, and that is shorter than the adapter would be. The dependency is gone.
- **Deciding a getter by its name or its ABI.** `balanceOf` is a mapping in USDT and arithmetic over eight slots in stETH.

## Consequences

- A function that checks who calls it sees the zero address.
- A View that reads the clock is run in every block. Following one over many blocks costs one run each, and 256 blocks are the most that are followed at once.
- Old Solidity code turns a stored `bool` into 0 or 1 before it returns it. A random value does not come back unchanged, so such a getter stays a View. A name that is missing is better than a wrong one.
- A new opcode that reads something must be added to the Read Set together with the fork that brings it.
