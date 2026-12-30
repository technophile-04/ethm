# A stale example

The binary says that this contract was upgraded in transaction 41.

```console
$ ethm diff 0xd5cb9e7e2ddf90c8ff2cff47bbd5cca9a4ddfe1d 4317226..4317230
hoodi 0xd5cb…fe1d @c1 EtnaSignalService · after block 4,317,226 to 4,317,230 · 1 write, 1 place changed: named 0 located 1 dark 0 · checked · not final
!! block 4,317,229 tx 40 @tx1  runs 0x33be…ac66 @c2, before 0x98cb…1437 @c3
  @w1  block 4,317,229 tx 41  erc1967.implementation  0x98cb…1437 → 0x33be…ac66  chain hash
```
