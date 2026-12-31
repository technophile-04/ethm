# The Trust Badge is two claims, and the weakest value word wins

This amends [ADR 0004](0004-trust-grades-are-separate-claims.md), which ruled out a "verified" badge because one word that blends several checks hides which of them failed. Once a default answer is told and not proven ([ADR 0014](0014-a-default-answer-is-told-and-types-keep-it-apart-from-proven-state.md)), somebody has to see which of the two they got without reading a grade on every line. So the first line of an answer ends with a **Trust Badge**: one word for the values, and one for the names when they are weaker than exact source. `show` and `call` print it. What is proven has the grades of each line and no badge.

**The value word** says where the values came from.

| Word | The claim |
| --- | --- |
| `rpc` | A node said so. Nothing checked it. |
| `proven` | A trusted header commits to every value shown. |
| `simulated` | It is the result of a run that was never sent. The word for the state it ran on stands beside it. |

**The name word** is the weakest **Name Origin** of the names shown. The words are in this order, the strongest first.

| Word | The claim |
| --- | --- |
| none | Source that compiles to exactly this code. |
| `local abi` | A build artifact on this machine with the same deployed bytecode. |
| `partial abi` | Source that matches all but its metadata. The names may be those of another version. |
| `given abi` | A file the user gave. Nothing was compared with the code. |
| `4byte` | A signature database matched the selector. Others may match it too. |
| `no abi` | Nothing describes it, and raw words are shown. |

**A Label has no word.** It is the name of an address and says nothing of the code there, so it makes the names of functions and outputs neither better nor worse. When it had one, it stood over names of a partial match and hid that. An answer whose only names are Labels has no name word.

**The two are never added up.** Exact source does not make a told value better, and a proof says nothing about a name. There is no word for both.

**The weakest value word wins.** The top of an answer has the weakest word among the values it shows. One told value in an answer of proven ones makes it `rpc`, and a line that is stronger says so at its end. An answer says `proven` only when all of it is.

**`proven` has one meaning.** The word is not `verified`. A contract has "verified source" when a repository compiled it to the same code, which is a claim about names, and people would read one for the other. The flag that asks for proof is still `--verify`, since it says what to do and not what was found.

## Considered Options

- **No badge, and grades on each line.** That is right for evidence, and `inspect` keeps it. At the top of a default answer it is a table to learn before the first number can be used.
- **`UNVERIFIED` in capitals.** It was on nearly every answer, so it warned of nothing.
- **One word for both claims, such as `trusted`.** It is the blend that ADR 0004 is against.
- **The strongest word, or the most common one.** Either would put `proven` over a value that nobody checked.

## Consequences

- Trust Grades do not change. They are still a set, held per entry, and `inspect` prints them. A Name Origin is no grade and earns none: a partial match and a signature database give a name to show, and `ethm_core` never sees it.
- An answer whose writes are proven and whose token decimals were told is `rpc`.
- Dark Writes are counted wherever writes are shown, as before.
