// Tests for web/static/compare.js, side by side (R7.4, design 21). Run by
// check.sh with `node --test web/`; needs target/release/evocation (check.sh
// builds it). The traces come from the CLI, which the playground matches
// entry for entry (compare.mjs), so the indexes here are the page's.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";
import { alignedIndex, compareRuns } from "./static/compare.js";

const repo = resolve(import.meta.dirname, "..");
const bin = join(repo, "target/release/evocation");

// The trace of `evocation <args>`, as the page's entries.
function trace(args) {
  const dir = mkdtempSync(join(tmpdir(), "evocation-side-"));
  try {
    const file = join(dir, "trace.jsonl");
    try {
      execFileSync(bin, [...args, "--trace", file], { stdio: "ignore" });
    } catch (e) {
      if (e.status !== 1) throw e; // 1: a violation, which is fine here
    }
    return readFileSync(file, "utf8").trim().split("\n").map((line) => JSON.parse(line));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const figure8 = ["--app", "raft-kv", "--file", join(repo, "apps/raft-kv/scenarios/figure-8.json")];

test("the Figure 8 scenario: figure-8 and correct part at entry 577", () => {
  const bad = trace(["replay", ...figure8, "--variant", "figure-8"]);
  const good = trace(["replay", ...figure8, "--variant", "correct"]);
  assert.equal(bad.length, 663);
  assert.equal(good.length, 1352);
  const { differs, markA, markB } = compareRuns(bad, good);
  assert.equal(differs, 577);
  assert.equal(markA, 577);
  assert.equal(markB, 577);
  assert.deepEqual(bad.slice(0, 577), good.slice(0, 577));
  // At 0.86 s n0 hears that n2 stored its log. Counting copies, figure-8's
  // leader commits entries 2 to 5 from term 1 at once (commit 1 -> 5) and
  // its state changes; correct's leader does not, and sends its next
  // AppendEntries instead.
  assert.equal(bad[577].time, 860000);
  assert.equal(bad[577].event.type, "State");
  assert.equal(bad[577].event.state.commit, 5);
  assert.equal(good[577].event.type, "Sent");
  // The other way round, the same entry.
  assert.equal(compareRuns(good, bad).differs, 577);
});

test("lock-service seed 11: buggy accepts the stale write fenced rejects", () => {
  const buggy = trace(["run", "--app", "lock-service", "--variant", "buggy", "--seed", "11"]);
  const fenced = trace(["run", "--app", "lock-service", "--variant", "fenced", "--seed", "11"]);
  const { differs } = compareRuns(buggy, fenced);
  assert.equal(differs, 1557);
  assert.equal(buggy[1557].event.type, "DiskChange");
  assert.equal(fenced[1557].event.type, "Note");
  assert.match(fenced[1557].event.text, /^rejected stale write, token 8/);
});

test("the same trace has no difference; a prefix is marked on its last entry", () => {
  const e = (time, type) => ({ time, event: { type } });
  const a = [e(0, "Start"), e(5, "Sent"), e(9, "Delivered")];
  assert.deepEqual(compareRuns(a, structuredClone(a)), { differs: null, markA: null, markB: null });
  assert.deepEqual(compareRuns(a, a.slice(0, 2)), { differs: 2, markA: 2, markB: 1 });
  assert.deepEqual(compareRuns(a.slice(0, 1), a), { differs: 1, markA: 0, markB: 1 });
});

test("the other window follows the cursor: by index up to the difference, by time after", () => {
  const e = (time) => ({ time, event: {} });
  const other = [e(0), e(10), e(10), e(10), e(20), e(40)];
  // Up to the difference: the same index, even among entries at one time.
  assert.equal(alignedIndex(3, 1, other, 10), 1);
  assert.equal(alignedIndex(1, 1, other, 10), 1); // at the difference itself
  assert.equal(alignedIndex(null, 4, other, 20), 4);
  // After the difference: the last entry at or before the time.
  assert.equal(alignedIndex(1, 2, other, 10), 3);
  assert.equal(alignedIndex(3, 7, other, 30), 4);
  assert.equal(alignedIndex(3, 9, other, 99), 5);
  // Never past the other trace's end.
  assert.equal(alignedIndex(null, 9, other.slice(0, 2), 10), 1);
  assert.equal(alignedIndex(0, 0, other, -1), 0);
});
