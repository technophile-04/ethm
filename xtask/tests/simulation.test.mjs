// The writes and the Keccak preimages of a simulation that ran in `ethm-views`
// go through the module as it is: `decodeSimulated` gives the bytes of the
// native build. `cargo xtask wasm-test` runs it and writes what it reads.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

const pkg = process.env.ETHM_WASM;
const ethm = await import(pathToFileURL(`${pkg}/ethm_wasm.js`));
ethm.initSync({ module: readFileSync(`${pkg}/ethm_wasm_bg.wasm`) });
const { simulated, given, native } = JSON.parse(readFileSync(process.env.ETHM_SIMULATION, "utf8"));

const hex = (bytes) => `0x${Buffer.from(bytes).toString("hex")}`;

test("a simulation of ethm-views decodes to the bytes of the native build", () => {
  const { stream_rlp, needs, ...projection } = ethm.decodeSimulated(simulated, given);
  assert.equal(hex(stream_rlp), native.stream_rlp);
  assert.deepEqual(projection, native.projection);

  const { header, facts } = projection;
  assert.ok(header.coverage.writes >= 5, JSON.stringify(header.coverage));
  const names = facts.flatMap((fact) => (fact.naming?.entry ? [fact.naming.entry.text] : []));
  assert.ok(names.includes("allowed"), `${names}`);
  // It was given every old value, and no value of a run is the chain's.
  assert.ok(facts.every((fact) => fact.old !== null && !fact.tokens.includes("chain")));
});

test("what was hashed places the writes, and a wrong preimage places nothing", () => {
  // Without what the transactions show, there is nothing else to guess from.
  const transactions = simulated.transactions.map(({ to }) => ({ to }));
  const bare = { ...simulated, transactions };
  const dark = (preimages) =>
    ethm.decodeSimulated(bare, { ...given, preimages }).header.coverage.dark;
  const none = dark([]);
  assert.ok(none > dark(given.preimages), `${none} dark writes without preimages`);
  const wrong = given.preimages.map((it) => it.slice(0, -1) + (it.endsWith("0") ? "1" : "0"));
  assert.equal(dark(wrong), none);
});

test("the module has the exports that it had", () => {
  assert.deepEqual(Object.keys(ethm).sort(), [
    "decodeBlock",
    "decodeSimulated",
    "default",
    "initSync",
    "parseLayout",
    "slotOf",
    "verifyAccount",
    "verifyChangeList",
    "verifyHeader",
    "verifyStorage",
  ]);
});
