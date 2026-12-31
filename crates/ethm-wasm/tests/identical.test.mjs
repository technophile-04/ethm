// P2 and what surrounds it: the module a browser loads, run on recorded
// blocks. `cargo xtask wasm-test` builds the module, asks the native decoder
// the questions in cases.json, and runs this file with both.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync } from "node:fs";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

const pkg = process.env.ETHM_WASM;
const ethm = await import(pathToFileURL(`${pkg}/ethm_wasm.js`));
ethm.initSync({ module: readFileSync(`${pkg}/ethm_wasm_bg.wasm`) });

const json = (path) => JSON.parse(readFileSync(path, "utf8"));
const cases = json("crates/ethm-wasm/tests/cases.json");
const native = json(process.env.ETHM_NATIVE);

function recorded(name, trusted = true) {
  const block = json(`fixtures/blocks/${name}`);
  return {
    chain_id: block.chain_id,
    block_hash: block.block_hash,
    trusted,
    header: block.header_rlp,
    change_list: block.change_list,
    transactions: block.transactions,
    receipts: block.receipts,
  };
}

function given({ layouts = [], preimages, prestate }) {
  return {
    layouts: layouts.map(({ account, file }) => ({
      account,
      file: json(`fixtures/${file}`),
      envelope: json(`fixtures/${file.replace(/json$/, "envelope.json")}`),
    })),
    preimages,
    prestate,
  };
}

const run = (one) =>
  one.simulated
    ? ethm.decodeSimulated(one.simulated, given(one))
    : ethm.decodeBlock(recorded(one.block, one.trusted), given(one));

const hex = (bytes) => `0x${Buffer.from(bytes).toString("hex")}`;

assert.equal(native.length, cases.length);
for (const [position, one] of cases.entries()) {
  test(`the same bytes as the native build: ${one.name}`, () => {
    const { stream_rlp, needs, ...projection } = run(one);
    assert.ok(stream_rlp instanceof Uint8Array && stream_rlp.length > 100);
    assert.equal(hex(stream_rlp), native[position].stream_rlp);
    assert.deepEqual(projection, native[position].projection);
    assert.equal(hex(run(one).stream_rlp), hex(stream_rlp), "a second run");

    // The case is about what its name says.
    const { header, facts, contradictions } = projection;
    assert.equal(header.value, one.value);
    const chain = facts.filter((fact) => fact.tokens.includes("chain"));
    assert.equal(chain.length, one.value === "chain" ? facts.length : 0);
    assert.equal(contradictions.length > 0, one.expect === "contradiction");
    const supplied = facts.filter((fact) => fact.grades.key_origin === "supplied");
    assert.equal(supplied.length > 0, one.expect === "supplied");
    if (one.expect !== "contradiction") {
      assert.equal(header.coverage.named > 0, one.expect === "named");
    }
    const { writes, named, located, dark } = header.coverage;
    assert.equal(writes, named + located + dark);

    // It asks for every old value it was not given, and for no other.
    for (const [account, slots] of Object.entries(one.prestate?.slots ?? {})) {
      for (const slot of Object.keys(slots)) {
        assert.ok(!needs.slots[account]?.includes(slot));
      }
    }
    for (const { account, slot, old, idx } of facts) {
      if (slot && old === null && idx > 0) {
        assert.ok(needs.slots[account].includes(slot));
      }
    }
  });
}

test("a header and a Change List are checked on their own", () => {
  for (const name of new Set(cases.map((one) => one.block).filter(Boolean))) {
    const block = recorded(name);
    const { header: served } = json(`fixtures/blocks/${name}`);
    const header = ethm.verifyHeader(block.header, block.block_hash);
    // The same from the block object a node serves.
    assert.deepEqual(ethm.verifyHeader(served, block.block_hash), header);
    assert.equal(header.number, Number(served.number));
    assert.equal(header.state_root, served.stateRoot);

    const check = () => ethm.verifyChangeList(block.change_list, block.header, block.block_hash);
    if (header.change_list_hash) {
      assert.equal(check(), served.blockAccessListHash);
    } else {
      assert.throws(check, /no change list commitment/);
    }
  }
});

const flip = (text) => text.slice(0, -1) + (text.endsWith("0") ? "1" : "0");
const word = (value) => `0x${BigInt(value).toString(16).padStart(64, "0")}`;

test("an account and its slots are proven from a checked header", () => {
  const recorded = readdirSync("fixtures/proofs").map((name) => json(`fixtures/proofs/${name}`));
  assert.ok(recorded.length >= 2);
  const there = [];
  for (const { header_rlp, block_hash, proof } of recorded) {
    const { state_root } = ethm.verifyHeader(header_rlp, block_hash);
    const account = ethm.verifyAccount(proof, state_root);
    there.push(account.exists);
    assert.equal(account.address, proof.address.toLowerCase());
    assert.equal(account.nonce, Number(proof.nonce));
    assert.equal(account.balance, BigInt(proof.balance).toString());
    assert.throws(() => ethm.verifyAccount({ ...proof, balance: "0x7" }, state_root), /account/);
    assert.throws(() => ethm.verifyAccount(proof, block_hash), /account/);
    assert.throws(() => ethm.verifyAccount(proof, "0x1"), /the state root is not a 0x string/);
    if (!account.exists) continue;

    assert.equal(account.storage_root, proof.storageHash);
    assert.equal(account.code_hash, proof.codeHash);
    const slots = ethm.verifyStorage(proof, account.storage_root);
    assert.ok(slots.length >= 2);
    assert.deepEqual(
      slots,
      proof.storageProof.map(({ key, value }) => ({
        slot: `0x${BigInt(key).toString(16)}`,
        value: `0x${BigInt(value).toString(16)}`,
      })),
    );
    // One wrong slot leaves none of them.
    const storageProof = structuredClone(proof.storageProof);
    storageProof.at(-1).value = word(BigInt(storageProof.at(-1).value) + 1n);
    const changed = { ...proof, storageProof };
    assert.throws(() => ethm.verifyStorage(changed, account.storage_root), /storage/);
    assert.throws(() => ethm.verifyStorage(proof, state_root), /storage/);
  }
  assert.deepEqual(there.sort(), [false, true, true]);
});

test("a name of a layout leads to the slot the decoder found it at", () => {
  const one = cases.find((one) => one.expect === "named");
  const { layouts } = given(one);
  const files = new Map(layouts.map(({ file }) => [ethm.parseLayout(file).id, file]));
  let keyed = 0;
  for (const { naming, path } of run(one).facts) {
    if (!naming?.entry || naming.indices.length) continue;
    const file = files.get(naming.layout);
    const labels = ethm.parseLayout(file).labels.map((label) => label.text);
    assert.ok(labels.includes(naming.entry.text));
    const keys = path.steps.flatMap((step) => (step.key ? [step.key] : []));
    for (const value of naming.values) {
      const name = { labels: value.label.map((label) => label.text), keys };
      assert.deepEqual(ethm.slotOf(file, name), path, JSON.stringify(name));
    }
    if (keys.length) keyed += 1;
  }
  assert.ok(keyed > 0);

  const usdc = json("fixtures/layouts/eip-8317/example-usdc-v2-2.json");
  const { labels } = ethm.parseLayout(usdc);
  assert.ok(labels.length > 5 && labels.every((label) => label.untrusted));
  // A plain variable is where the file says.
  for (const { label, slot } of usdc.storage.filter((entry) => entry.slot)) {
    assert.equal(BigInt(ethm.slotOf(usdc, { labels: [label] }).slot), BigInt(slot), label);
  }
  const owner = word("0x55fe002aeff02f77364de339a1292923a15844b8");
  const allowed = ethm.slotOf(usdc, { labels: ["allowed"], keys: [owner, word(1)] });
  assert.equal(allowed.steps.length, 2);
  assert.throws(() => ethm.slotOf(usdc, { labels: ["nothing"] }), /nothing/);
  assert.throws(() => ethm.slotOf(usdc, { labels: ["allowed"], keys: ["0x01"] }), /key/);
  assert.throws(() => ethm.slotOf(usdc, { label: "allowed" }), /name: unknown field `label`/);
  assert.throws(() => ethm.parseLayout({ ...usdc, storage: 7 }), /layout: /);
});

test("a layout for what a factory deployed needs the factory", () => {
  const one = cases.find((one) => one.expect === "named");
  const { account, file } = given(one).layouts[0];
  const factory = `0x${"fa".repeat(20)}`;
  const context = {
    factory: {
      deployEvent: "Created(address)",
      deployments: [{ chainId: 11155111, address: factory }],
    },
  };
  const with_ = (more) =>
    ethm.decodeBlock(recorded(one.block), {
      layouts: [{ account, file: { ...file, context }, ...more }],
    });
  // The file has no evidence here, so it places its values and proves no name.
  const values = (decoded) => decoded.facts.filter((fact) => fact.naming?.entry).length;
  assert.ok(values(with_({ factory })) > 0);
  assert.throws(() => with_({}), /layouts\[0\]: .* factory given for it/);
  assert.throws(() => with_({ factory: account }), /layouts\[0\]: .* factory given for it/);
});

test("a transaction may call its input data", () => {
  const { simulated } = cases.find((one) => one.simulated);
  const transactions = simulated.transactions.map(({ input, ...tx }) => ({ ...tx, data: input }));
  assert.ok(transactions.some((tx) => tx.data?.length > 10));
  const { stream_hash } = ethm.decodeSimulated(simulated);
  assert.equal(ethm.decodeSimulated({ ...simulated, transactions }).stream_hash, stream_hash);
});

// Stored mutants, and one changed digit in every part of every block.
test("bytes that do not match the header throw", () => {
  let mutants = 0;
  const refused = (block, reason) => {
    assert.throws(() => ethm.decodeBlock(block), reason);
    // Not trusting the hash is no way around a check.
    assert.throws(() => ethm.decodeBlock({ ...block, trusted: false }), reason);
    mutants += 1;
  };

  for (const file of readdirSync("fixtures/mutants").filter((name) => name.endsWith(".json"))) {
    const mutant = json(`fixtures/mutants/${file}`);
    if (mutant.input !== "header") continue;
    const block = recorded(mutant.block);
    const bytes = Buffer.from(block.header.slice(2), "hex");
    bytes[mutant.offset] ^= mutant.xor;
    refused({ ...block, header: hex(bytes) }, /header hashes to/);
    assert.throws(() => ethm.verifyHeader(hex(bytes), block.block_hash), /header hashes to/);
  }
  for (const file of readdirSync("fixtures/mutants/cli")) {
    const mutant = json(`fixtures/mutants/cli/${file}`);
    const block = recorded(mutant.block);
    const members = mutant.pointer.split("/").slice(1);
    const last = members.pop();
    const holder = members.reduce((value, member) => value[member], block);
    assert.equal(holder[last], mutant.from);
    holder[last] = mutant.to;
    refused(block, /change list hashes to/);
    const { change_list, header, block_hash } = block;
    assert.throws(() => ethm.verifyChangeList(change_list, header, block_hash), /change list hashes/);
  }

  for (const name of new Set(cases.map((one) => one.block).filter(Boolean))) {
    const other = recorded(name);
    other.block_hash = flip(other.block_hash);
    refused(other, /header hashes to/);

    const receipts = recorded(name);
    const log = receipts.receipts.flatMap((receipt) => receipt.logs).find((log) => log.data !== "0x");
    log.data = flip(log.data);
    refused(receipts, /receipts build the root/);

    const transactions = recorded(name);
    const tx = transactions.transactions.find((tx) => tx.input !== "0x");
    tx.input = flip(tx.input);
    refused(transactions, /transactions build the root/);
  }
  assert.ok(mutants >= 15, `${mutants} mutants`);
});

test("a question that is wrong throws, and says what is wrong", () => {
  const block = recorded("sepolia-12443005-geth.json");
  const [curve] = given(cases.find((one) => one.expect === "named")).layouts;
  const with_ = (more) => () => ethm.decodeBlock(block, more);

  const { trusted, ...silent } = block;
  assert.throws(() => ethm.decodeBlock(silent), /block: missing field `trusted`/);
  assert.throws(with_({ preimage: [] }), /given: unknown field `preimage`/);
  assert.throws(with_({ prestate: { slots: { [curve.account]: { "0x0": 1n } } } }), /0x string/);
  assert.throws(
    with_({ layouts: [{ ...curve, account: `0x${"11".repeat(20)}` }] }),
    /layouts\[0\]: its context names neither/,
  );
  assert.throws(with_({ layouts: [curve, { ...curve, from_idx: 1 }, curve] }), /next to each other/);
  assert.throws(() => ethm.decodeBlock({ ...block, chain_id: 1 }), /signed for chain 11155111/);
  assert.throws(() => ethm.decodeSimulated(undefined), /simulated: not plain data/);

  // Nothing it was asked before changes an answer.
  const [first] = native.filter((_, position) => cases[position].name === "Sepolia from Geth");
  assert.equal(hex(ethm.decodeBlock(block).stream_rlp), first.stream_rlp);
});

// The one example in README.md is run as it stands there.
test("the example in the README prints what it says", () => {
  const readme = readFileSync("README.md", "utf8");
  const [, code, printed] = readme.match(/```js\n([^]*?)```\n\n```text\n([^]*?)```/);
  const ran = execFileSync(process.execPath, ["--input-type=module", "--eval", code], {
    encoding: "utf8",
  });
  assert.equal(ran, printed);
});
