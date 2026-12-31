# A dev node is taken at its word, by a reader who trusts no head

A local fork is where a protocol is tried before it is live. Anvil 1.11.0 cannot prove its state there: `eth_getProof` fails, or gives a proof that does not match the header of the block it just made. It has no Change Lists either. So no command worked on a fork, although plain requests such as `eth_getStorageAt` gave the right state.

**State is read without a proof when both of these are true:**

1. The reader chose to trust no head, with `--beacon none`. Nothing is graded `chain` then, and every answer says `UNVERIFIED`.
2. The node says in `web3_clientVersion` that it is Anvil, Hardhat or Ganache. Only the first word of the name counts.

`State::untrusted` is the only way to have this, and it brings its own head that nobody vouches for. So a dev node's word and a trusted head cannot be had together. In every other case all state still needs its proof, and a proof that fails is exit 4. It never leads to a read without one.

| | A dev node | Any other node, or one that does not say what it is |
| --- | --- | --- |
| `--beacon none` | is taken at its word | needs proofs |
| A beacon node, also one that is away | needs proofs | needs proofs |

**`--beacon none` is not enough by itself.** With it, a proof still holds a public node to one header, and a node that serves a wrong one is found out. Taking plain values from everyone would lose that.

**What a dev node said is good for one question.** `anvil_setStorageAt` changes state under a head that keeps its hash, and a fork can be started again on the same port. So each question asks the node again what it is and forgets what was read before. Nothing of it goes into the store as proven. If another node has taken its place, what the dev node said is forgotten too. A node that is no dev node is asked at most once a minute.

**Without Change Lists there are no writes to show.** `show <contract>`, `why` and `source` answer from live state, and a card says that `recent` is not known. `tail`, `diff` and `show <block>` exit 5 and say that the node does not serve Change Lists. Another block would not help, so the hint names the commands that work.

## Considered Options

- **Reading without a proof when a proof fails.** A node that lies would only have to break its proofs.
- **A flag such as `--no-proofs`.** It would work against any node, and end up in a script that later reads mainnet.
- **Asking which chain id it has.** A fork keeps the id of its network, so that tells nothing.
- **Asking the node a fork was made from.** It does not know what was changed since, which is what the reader wants to see.

## Consequences

- The name is the node's own word. A node that lies about it gains nothing with a beacon node set. With `--beacon none` it can say anything of the state, as the `UNVERIFIED` answer warns, and the card names it as a dev node.
- Anvil runs the rules it was started with, so after the fork its headers can still commit to no Change List. ADR 0007 wanted a `Network` of its own for that. `State::admit` has an exception instead, for the same two conditions: a fork keeps the chain id, the contracts and the sources of its network, and only the fork time would differ.
- `why` runs the View on the state there is now. When it moved and no block explains it, the answer says that a dev node changed its state without a block.
- The jobs of `ethm-registry` do not read a dev node this way. What they publish needs proofs.
- Four stored mutants hold this: `any-node-is-a-dev-node`, `dev-node-under-a-beacon`, `dev-node-word-outlives-it` and `dev-node-answer-after-the-next-look`.
