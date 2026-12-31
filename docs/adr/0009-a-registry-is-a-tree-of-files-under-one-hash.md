# A registry is a tree of files under one hash

Layouts, evidence, Key Hints, archived blocks and scoreboard rows are plain files in one directory. A **Snapshot** is one more file: the root hash over all of them, with a number and the hash of the one before. `ethm --registry <directory or URL>` reads such a tree through one seam, `RegistrySource`, with two adapters: a directory, and any static web server.

**Nothing serves a query.** A reader knows the path of what it needs from what it has: a code hash, a slot, a block. Each directory's list of hashes is split in two levels by the hash of the file name, so a reader fetches three short files and the one it wants. Every file is hashed against the Snapshot, so it does not matter who serves it or what was cached on the way. A file that does not match is a failed check and exit 4. A registry that does not answer takes names away and nothing else, and the answer says so.

**A path can change and a Snapshot cannot.** New evidence for a layout goes into the file that is there, and the archive adds hints for as long as it runs. A reader that still has the last Snapshot must not find a file that it refuses. So making a Snapshot also gives each file that can change a second name, its hash, and a reader falls back to that. On one disk it is a hard link: only a version that was written over takes room.

**The jobs are another program.** `ethm-registry` ingests, probes, archives, scores and makes Snapshots. It is behind the feature `ops`, so `ethm` links no Parquet reader and has no verb that writes a registry.

**Two layouts for one code hash are twins, and only where they disagree.** Sourcify can hold two contracts whose code is the same and whose sources are not ([sourcify#2961](https://github.com/argotorg/sourcify/issues/2961)). The hash cannot say which one runs. Both files stay, and the entries on which they differ lose `build`. The others keep it. Only matches of the same quality are twins: an exact match has the hash of its own source in its code, and a partial one says nothing against it.

**The order in which layouts win is fixed.** One with a contradiction in use is left out. Then `build`, `getter`, `tested`, then the higher score against live writes, then the smaller Layout ID. Two readers with one Snapshot choose the same file, so they compute the same Stream.

**The archive keeps what a node served.** A client drops a Change List about a day and a half after its block, and nobody can serve it again. The archive walks from the head down by parent hashes, so a number stands for one block, and asks for each block it does not have on every round. A second node is asked when the first has none or serves a wrong one. It keeps a block when the chain cannot undo it, or when it is 256 deep, for a chain can go without finality for longer than nodes keep the lists. A Change List of a block before the fork is kept as served and marked: no header commits to it, so two archives can hold two of them, and `compare` finds that.

**A row says how it was made.** It has the block, the Snapshot and the Stream hash, and is computed with nothing else. The tiers are the same block with more help each time: alone, with code, with recipes, with hints. The label comes from the header alone: `named (unverified)` when it commits to nothing, else `named and checked`. No date and no network is in that rule, so the first block after a fork changes the label with nothing deployed.

## Considered Options

- **A database with an API.** Every reader then depends on one server being up and honest, and no answer can be made again later.
- **Git as the store.** It has the hashes, but a reader needs a clone or a host's API to get one file.
- **Only content-addressed names.** Then nothing changes in place, and nobody can find a layout without the Snapshot's lists. A curious person with a browser and a code hash should.
- **One file per slot for the hints.** It is what a slot asks for, and a day of mainnet makes millions of files. By the first two bytes of the slot there are 65,536 at most.
- **Dropping every layout of a code hash with twins.** The real cases differ in one variable of many.
- **Taking the Change List of the last block before a fork as proven** because its child is. The child's header says nothing about it.

## Consequences

- A row can be better with another node: `unread` counts the accounts no node had. Only rows with 0 there are final.
- Each Snapshot adds a version of every hint file that grew. A mirror may drop files in `published/` that only old Snapshots name. Those Snapshots then cannot be read whole any more.
- A mirror has to upload `snapshots/latest.json` last.
- Rules for proxies no standard slot tells are in the tree too, and `snapshot` adds those of the build when there are none. A rule of a pattern this build does not know is refused.
- The export's own hash of a contract's code is taken as it is. The same party says that the source matches, so checking the one would not remove the trust in the other.
- The daemon names writes from a registry and does not take its Key Hints yet. The jobs do.
