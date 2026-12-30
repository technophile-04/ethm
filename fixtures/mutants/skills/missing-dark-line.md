# An example that hides what is dark

The line that counts the dark writes was cut from this answer by hand.

```console
$ ethm diff fixtures/blocks/hoodi-4318120-geth.json
hoodi block 4,318,120 · 11 writes · named 0 (0%) located 1 (9%) dark 10 (91%) · checked
dark  0x000f…ac02  2 writes  chain dark
dark  0x0000…2935  1 write  chain dark
0x3272…fc85  8 writes
  tx 1  slot 160[5,575]  → 0x45c3…b9fa  chain hash
```
