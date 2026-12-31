# An access hint chooses what to prove first, and nothing else

This amends [ADR 0008](0008-a-view-is-one-call-and-its-causes-are-runs-at-real-points.md), which turned `eth_createAccessList` down as the source of a **Read Set**. It still is not one.

A run in the local EVM finds out what it reads one place at a time, and the next place often depends on the value of the last one. On proven state each of them was a round trip with a proof. A quote that walks over 122 ticks of a pool then took minutes, so `call --verify` pointed to another command and proved nothing.

**So the node is asked what it expects a run to read, before the run.** `StateBackend::access_hint` sends `eth_createAccessList` for the calls, and all accounts and slots that come back are proven in one batch. Then the call runs here, on what `ethm_core::verify` checked. A place that the hint left out is fetched when the run gets to it, as before. A quote of 269 slots takes three round trips: the hint, the proofs, and none or one for what was missing.

**The hint is not evidence.** It is a list of places to ask for and holds no values. The run records its own Read Set, which is what a **View** is kept with, what `why` follows and what an answer counts. A hint can be wrong in two ways, and both cost time and nothing else:

- It names places that the run does not read. They are proven and not used.
- It leaves out places that the run reads. Each is fetched and proven then.

A node cannot use it to change an answer, to hide a read or to make a told value a proven one. A test gives a run a right hint, a wrong one and none, and wants the same result from all three.

**A proof that a hint led to is a proof like any other.** One that does not pass its check ends the command with exit 4, also when the run would ask for the same place again. Only a place that nobody served waits until the run gets to it. Otherwise a node could serve a wrong proof first and nothing the second time, and its bare word would be the answer.

**A backend that has no hint gives none.** That is the default of the trait. A recorded chain has none, and a node that refuses the method is taken as one without it. Nobody is told, since the answer is the same.

**The told path uses it too.** A run of `sim` on what a node says fetches its state in the same way, through `ToldState`. The bytes go to a store of their own, and the two are different types ([ADR 0014](0014-a-default-answer-is-told-and-types-keep-it-apart-from-proven-state.md)).

## Considered Options

- **Taking the access list as the Read Set.** It would save the record of the run. It leaves out balances, code and the fields of the block, and nothing checks it. This is what ADR 0008 turned down.
- **Guessing the next places here**, such as the slots beside one that was read. It helps with a struct and not with a tick bitmap, whose next word depends on the last.
- **`debug_traceCall` with a prestate tracer.** It lists the places with their values. Few public nodes serve it, and the values are not proofs.
- **Running once on told state and proving what that run read.** It needs no method that a node might not have. It also takes as many round trips as the told run has, before the first proof.

## Consequences

- `call --verify` proves the call and says `proven`, where it used to give the node's word and a line about `why`.
- How long a proven answer takes depends on the node. One without the method, or with a small limit for proofs in one request, is slower and gives the same answer.
- The hint is made for the whole call by the node's own EVM. A node that is behind may name the places of another block, which is the first case above.
