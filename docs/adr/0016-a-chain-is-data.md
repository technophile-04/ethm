# A chain is data

This amends [ADR 0007](0007-the-backend-seam-is-blocking-and-headers-are-trusted-through-a-light-client.md), which had one variant of a type for each network and wanted another one for a local fork. A question about a balance or a call needs a chain id and a node, and no constant from this repo. So a **Chain** is a profile that is looked up by its chain id, and any node can be asked with `--rpc`.

**A profile says whom to ask, and what rules hold.** It has a name, the chain id, default nodes, a beacon node and the times of the forks where there are such, and whether the rules of its EVM are Ethereum's. Profiles for well-known chains and for a node on this machine are built in.

**`--rpc` alone is enough.** The node is asked for its chain id. A profile with that id is used, or a bare one that has the id and nothing else. When a chain is named as well and the node is on another one, nothing is answered, as now.

**A profile never decides a grade.** That still comes from what the bytes prove ([ADR 0005](0005-stateless-core-data-driven-trust.md)). What a profile leaves out only takes away what can be proven: with no beacon node there is no trusted head, so `--verify` leaves the answer told and says why, and `--strict` exits 3.

**A local fork is read like any other node.** Its answers are told, so its headers need no commitment and it needs no fork time of its own. Nothing in the proven path was loosened for it ([ADR 0014](0014-a-default-answer-is-told-and-types-keep-it-apart-from-proven-state.md)).

The type is called `Chain` now, and `--chain` and `ETHM_CHAIN` name one. `ChainId` and `ChainProfile` in `ethm-providers` are what the default path runs on. The type `Chain` is left with the chains that something can be proven on, mainnet, Sepolia and Hoodi, and takes its ids, endpoints and fork times from the profiles. A command that proves refuses any other chain and says that `show` and `call` do not.

## Considered Options

- **A variant for each chain.** Each new chain is a release, and somebody's own chain can never be one.
- **Asking only for a chain id and having no profiles.** Then every question needs `--rpc`, and nobody can prove anything on mainnet without naming a beacon node.
- **A list of chains fetched from the web.** Whoever serves it would choose the node that people ask.
- **Keeping the name `Network`.** It also means the connection a request goes over, and the comments in this repo had both.

## Consequences

- `--network` and `ETHM_NETWORK` stay as other names for the same setting. A flag goes before a variable, and `ETHM_CHAIN` before `ETHM_NETWORK`.
- The `network` field of `--json`, of session files and of recordings keeps its name. A rename there breaks whoever reads them, and it says nothing new.
- Two nodes with one chain id can be on different chains, a fork of mainnet for one. What is kept from a node is keyed by block hash or code hash, and never by chain id alone.
