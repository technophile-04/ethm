# Archive nodes stand behind the built-in node, and an answer names them

This amends [ADR 0017](0017-four-provider-seams-with-adapters-that-need-no-key.md), by which a question never went to another node than the one that was chosen. The built-in node of a chain keeps the state of its last blocks and the receipts of some days. So whoever asked about an older transaction, or about what a wallet did last month, was told to find an **Archive Node**, and agents wrote scripts against one instead. Some operators serve one to anybody, with no key.

**Only behind a node that we chose.** A chain's profile lists its Archive Nodes ([ADR 0016](0016-a-chain-is-data.md)). They stand behind its default node and behind nothing else. Who names a node, by `--rpc`, `ETHM_RPC_<CHAIN>` or `ETH_RPC_URL`, has said who may learn what they ask. No other operator is asked about that chain then, and not when the name is that of the default node either. A recording has nobody behind it. The answer says what is missing, and `--rpc` is the way to have it.

**Only for what is gone.** The default node is asked first, by every command. What it had no more a minute ago is no reason to pass it by. An Archive Node is asked when the node says that it has the state no more, or gives a transaction that is in a block and no receipt of it. A refusal for any other reason stays a refusal, and a node that is too busy, or that says to try again later, is not one that has nothing. The node says which block a transaction is in. So a receipt is used only when it is of the same transaction, sender, block and place, whether the node gave none or said that it is gone. Without such a receipt the transaction is in its block all the same, and the answer says what is missing.

**Every one that was asked is named.** The answer has a note with who answered for what the node does not keep, and who was asked and did not. `trust.archives` in `--json` has both. An ENS name is asked of one node alone, because an answer has no place to say who else was asked. What is kept is kept under the name of the node that said it, and under its chain. What an Archive Node said is read again only where that node stands behind the one that is asked, and it is named then as if it had been asked. So a question to one node is never answered with the word of another. What follows from the words of two is the word of neither, so it is not kept and is worked out again. Nor is what a contract said kept from one answer to the next when an Archive Node was of help, because that is kept without a name.

**They are asked slowly.** Each of these nodes counts, and says so in its own words: `429`, `compute units per second`, `25/second`. All of these are a limit on how often, and none says that the node has nothing. Three calls go in one request and 22 in a second, with room for a few at once after a rest. At a limit, the next one in the list is asked. The one that had everything goes first the next time.

**A search goes on where the last one ended.** Which block raised the nonce of an account to which number never changes once the block is final. So each answer of the search for older transactions is kept, and so are the transactions. A search that ran out of time says so, and the next one starts from what is known. When two parts of what is kept contradict each other, or what is said now, all of it is dropped and asked for again. So is a kept transaction that is not where the search found it, and the place of one that the node says there is none of. The answer says to ask again only where that helps, which is where something was kept.

**A nonce is not always a transaction.** An account that signed an authorization can have its nonce raised by the transaction of another (EIP-7702). Such a nonce is no transaction of its own, so the search looks past it, up to 64 times. Then the answer says where it stopped, unless it has as many as were asked for or none is left.

## Considered Options

- **Asking an Archive Node for everything.** It would be one node and no fallback. Each of them allows too little for a default, and one company would see every question.
- **Asking one behind a node that the user named, and saying so afterwards.** The question is known to a stranger by then.
- **Asking several at once and taking the first answer.** All of them would see each question, and the limits would be reached three times as fast.
- **An index of transactions by account.** It answers in one request. All that were found need a key, and nothing checks what one leaves out.

## Consequences

- With nothing named, more operators than one can see a question about the past. Naming a node prevents it.
- The list is data that grows old. A node that is gone from it costs one request for each command, until a release takes it out.
- Logs of many blocks without a contract stay slow on the default node of mainnet, which gives those of one block at a time. That is no state that is gone, so nobody else is asked. The answer says which blocks were not read.
