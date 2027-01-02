# Four provider seams, with adapters that need no key

A default answer needs more than state: an ABI for the code that runs, a name for an address, an account's past. A node does not have the first and is slow at the last. So `ethm-providers` has four seams, one for each kind of question, and `ethm` asks a **Provider** through one of them or not at all.

| Seam | The question | Built in | What else can plug in |
| --- | --- | --- | --- |
| `ChainRpc` | What does the chain say? | A node over HTTP, and a recorded exchange | IPC, WebSocket, a node in the same process |
| `AbiProvider` | What is this code called, inside? | Sourcify with its signature database, local build artifacts, a file the user gives | An explorer that needs a key |
| `NameProvider` | Which address is this name, and which name is this address? | ENS through its Universal Resolver, and **Labels** | Another naming system |
| `HistoryProvider` | What did this account do, and which tokens does it hold? | The logs of recent blocks, and a recording | An indexer the user names |

Each has two adapters or more, since a seam with one is only indirection. `show` of a wallet is the one question for `HistoryProvider`.

**What a node alone can say of an account's past is in two parts.** Tokens that moved are in the logs of the last blocks, under the topic that holds the account. Many public nodes give such logs for one block at a time and count each, so there it is the last 12 blocks, and the answer says so: with 50, the second question in a row had none. Its own transactions are not in any log, but each of them raised its nonce. So the nonce is asked for at 16 older blocks for each of the last five, all in one round trip, and what is left of each stretch is a seventeenth. That ends within six round trips. A node that dropped the old state says so to the first of these questions. The search ends there, and the answer says that older transactions need a node that keeps all state. It never asks another node where the user chose this one. Behind the built-in node of a chain stand **Archive Nodes** ([ADR 0020](0020-archives-stand-behind-the-built-in-node-and-are-named.md)).

**Which tokens an account holds is for an index to say.** `HistoryProvider::holdings` has an empty answer unless an adapter knows better, and the one for recent logs does not: it names the tokens that moved, and the ones with a Label are asked for a balance anyway.

**An `AbiProvider` is given the code, and not only its hash.** An immutable value or the address of a library is in the code that runs and not in the build artifact. A hash would then find no contract that has one, and most proxies do. A repository is held to the hash: what it says of an address is used only when it is about this code.

**Source comes with the ABI, and from the same place.** What `source` prints is the text that the compiler had. A build artifact of Foundry or Hardhat has the hash of each file, or the whole text, and a file on disk that is another one by now is left out with a line that says so. The editor is often ahead of what is deployed, and nothing else would show it. `--to` writes the files below one directory that the user names, and refuses a path that leads out of it: the paths are text from strangers too.

**Only the node is required, and nothing built in needs a key.** A provider that does not answer takes names or history away from an answer. The answer says what is missing, and is still given. An adapter that needs a key is for whoever has one to plug in, and no key is looked for in the environment.

**The first ABI that is found wins, in a fixed order:** the file that was given, local artifacts, an exact match at Sourcify, a partial one, the signature database. Where it was found is its **Name Origin** ([ADR 0015](0015-the-trust-badge-is-two-claims-and-the-weakest-value-word-wins.md)). A given file is for the contract that the user named, or for one that runs the code in it. In a batch of calls to several contracts it describes only what nobody else does, so it never puts its names on a contract it is not about. A partial match is used and labelled. Refusing it left well-known contracts with no names.

**What a provider may never do:**

- Decide what is trusted. All it says is told ([ADR 0014](0014-a-default-answer-is-told-and-types-keep-it-apart-from-proven-state.md)).
- Turn text from the chain into an address to ask about. A token can call itself `USDC`. Only an ENS name, a Label, a Handle or an address is a target, and an answer prints the address that was used.
- Put more of a URL than its scheme and host into a name or an error. The rest may be a key.
- Send a request to a host that nobody chose. The hosts are those of the node, the Archive Nodes behind a built-in one, the built-in repositories, what the user named, and a gateway that an ENS resolver names.
- Follow such a gateway anywhere. That address comes from a contract, so it is `https` only, never this machine or a private range, for at most four hops, eight requests, three seconds and 64 KB.
- Keep a private node's state from one command to the next. A node is private when any address that its name led to is. What it says of code is kept by the hash of the code, which is true anywhere. Where a proxy forwards to is not, so that is never kept. A local chain can be reset, and then the same block number is another block.

**`ChainRpc` is a sibling of `StateBackend`.** One gives told answers and the other bytes to check, and both send their requests over one transport. That part, with its limits, its second try and its batches, has one owner.

## Considered Options

- **One provider trait with everything in it.** Every adapter would leave most of it out, and "not supported" would be the usual answer.
- **An explorer's API as the main source.** It has names, history and prices in one place. It also needs a key, sees every question, and is one company.
- **A plugin that is loaded at run time.** It could do whatever `ethm` can. An adapter is code in a build.
- **Building adapters with keys now.** Nobody could test them here without an account, and the seams do not depend on them.

## Consequences

- History without an index is short: some recent blocks, and an answer says how many.
- A new source of data is an adapter behind one of the four seams. A question that fits none of them needs a new decision.
- Tests run on recorded exchanges, as for every other response this repo does not control.
