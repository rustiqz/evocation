// Tests for web/static/faults.js, the fault editor's data. Run: node --test web/
//
// The editor's rows must write back exactly the faults they were made from,
// for every gallery file, and must know every fault kind core has.

import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import test from "node:test";
import { KINDS, changeKind, faultsJson, firstDifference, newRow, toRow } from "./static/faults.js";

const root = new URL("../", import.meta.url);

// Every scenario file in the repository (the gallery and the test-only ones).
function scenarioFiles() {
  const files = [];
  for (const app of ["lock-service", "raft-kv"]) {
    const dir = new URL(`apps/${app}/scenarios/`, root);
    for (const name of readdirSync(dir).filter((n) => n.endsWith(".json"))) {
      files.push({ name, scenario: JSON.parse(readFileSync(new URL(name, dir), "utf8")) });
    }
  }
  return files;
}

test("the editor knows every fault kind of core, with the same fields", () => {
  // The variants of `pub enum Fault` in core/src/scenario.rs and their fields.
  const source = readFileSync(new URL("core/src/scenario.rs", root), "utf8");
  const body = source.slice(source.indexOf("pub enum Fault {"), source.indexOf("pub struct TimedFault"));
  const kinds = {};
  for (const [, kind, fields] of body.matchAll(/^ {4}(\w+) \{([^}]*)\}/gm)) {
    kinds[kind] = [...fields.matchAll(/(\w+):/g)].map(([, f]) => f);
  }
  assert.ok(Object.keys(kinds).length >= 11);
  const flat = (kind) => [...new Set(KINDS[kind].map((f) => f.name.split(".")[0]))];
  assert.deepEqual(Object.keys(KINDS).sort(), Object.keys(kinds).sort());
  for (const kind of Object.keys(kinds)) assert.deepEqual(flat(kind).sort(), kinds[kind].sort(), kind);
});

test("rows write back exactly the faults of every scenario file", () => {
  const seen = new Set();
  for (const { name, scenario } of scenarioFiles()) {
    const rows = scenario.faults.map(toRow);
    assert.deepEqual(JSON.parse(faultsJson(rows)), scenario.faults, name);
    for (const f of scenario.faults) seen.add(Object.keys(f.fault)[0]);
  }
  assert.ok(seen.size >= 8, [...seen].join(", "));
});

test("a new row of each kind writes a fault of that kind with its initial values", () => {
  for (const kind of Object.keys(KINDS)) {
    const [fault] = JSON.parse(faultsJson([newRow(kind, 1500)]));
    assert.equal(fault.at, 1500);
    assert.deepEqual(Object.keys(fault.fault), [kind]);
    // And reading it back gives the same row.
    assert.deepEqual(toRow(fault), newRow(kind, 1500), kind);
  }
  assert.deepEqual(JSON.parse(faultsJson([newRow("SetNet", 0)]))[0].fault.SetNet,
    { config: { delay_min: 1000, delay_max: 20000, drop_ppm: 0, dup_ppm: 0 }, duration: 500000 });
});

test("digits go to Rust exactly as typed; anything else as a string", () => {
  const row = newRow("Crash", 0);
  row.at = " 18446744073709551615 ";
  row.fields.node = "1e3";
  row.fields.down_for = "abc";
  assert.equal(faultsJson([row]),
    '[{"at":18446744073709551615,"fault":{"Crash":{"node":"1e3","down_for":"abc"}}}]');
  const skew = newRow("ClockSkew", 7);
  skew.fields.jump_us = "-500000";
  assert.equal(JSON.parse(faultsJson([skew]))[0].fault.ClockSkew.jump_us, -500000);
  // A quote in a box stays inside its string.
  row.fields.node = '1"}';
  assert.equal(JSON.parse(faultsJson([row]))[0].fault.Crash.node, '1"}');
});

test("a partition's group is a list of node ids", () => {
  const row = newRow("Partition", 0);
  for (const [text, group] of [["0, 2 3", [0, 2, 3]], ["", []], [" 4 ", [4]], ["1,x", [1, "x"]]]) {
    row.fields.group = text;
    assert.deepEqual(JSON.parse(faultsJson([row]))[0].fault.Partition.group, group, text);
  }
  assert.equal(toRow({ at: 0, fault: { Partition: { group: [0, 2], duration: 5 } } }).fields.group, "0, 2");
});

test("changing a row's kind keeps the fields both kinds have", () => {
  const row = newRow("Crash", 42);
  row.fields.node = "3";
  row.fields.down_for = "77";
  assert.deepEqual(changeKind(row, "Amnesia"), { at: "42", kind: "Amnesia", fields: { node: "3", down_for: "77" } });
  assert.deepEqual(changeKind(row, "Pause"), { at: "42", kind: "Pause", fields: { node: "3", duration: "500000" } });
  assert.deepEqual(changeKind(row, "CutLink").fields, { from: "0", to: "1", duration: "500000" });
});

test("an unknown kind from the wrapper is an error, not a broken row", () => {
  assert.throws(() => toRow({ at: 0, fault: { Explode: {} } }), /unknown fault kind Explode/);
});

test("firstDifference finds the first entry where two traces differ", () => {
  const e = (time, type) => ({ time, event: { type } });
  const a = [e(0, "Start"), e(5, "Sent"), e(9, "Delivered")];
  assert.equal(firstDifference(a, a.map((x) => ({ ...x }))), null);
  assert.equal(firstDifference(a, [e(0, "Start"), e(5, "Crash"), e(9, "Delivered")]), 1);
  assert.equal(firstDifference(a, [e(0, "Start"), e(6, "Sent")]), 1);
  assert.equal(firstDifference(a, a.slice(0, 2)), 2);
  assert.equal(firstDifference(a.slice(0, 1), a), 1);
  assert.equal(firstDifference([], []), null);
});
