// Tests for web/static/farm.js, the farm panel's data. Run: node --test web/
//
// The fallback to the bundled snapshot is tested with a fake `fetch`: the
// live data times out, fails, is not JSON or has the wrong shape, and every
// time the snapshot is used. The snapshot itself is checked against the CLI.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import test from "node:test";
import { FARM_URL, SNAPSHOT_URL, age, loadFarm, recentFinds, validFarm } from "./static/farm.js";

const snapshotText = readFileSync(new URL("./static/farm-snapshot.json", import.meta.url), "utf8");
const snapshot = JSON.parse(snapshotText);
const live = { ...snapshot, updated_at: "2026-12-03T08:00:00Z" };

// A fake fetch: `answers` maps a URL to a function giving the response.
function fakeFetch(answers) {
  const asked = [];
  const fetch = (url, { signal } = {}) => {
    asked.push(url);
    return answers[url](signal);
  };
  return { fetch, asked };
}
const okJson = (value) => async () => ({ ok: true, status: 200, json: async () => value });
const status = (code) => async () => ({ ok: false, status: code, json: async () => ({}) });
const notJson = async () => ({ ok: true, status: 200, json: async () => { throw new SyntaxError("Unexpected token <"); } });
// Never answers, until aborted (as fetch does on a timeout).
const hang = (signal) => new Promise((_, reject) => {
  signal.addEventListener("abort", () => reject(Object.assign(new Error("aborted"), { name: "AbortError" })));
});

test("the live data is used when it can be fetched", async () => {
  const { fetch, asked } = fakeFetch({ [FARM_URL]: okJson(live) });
  const loaded = await loadFarm(fetch);
  assert.deepEqual(loaded, { farm: live, snapshot: false, error: null });
  assert.deepEqual(asked, [FARM_URL]);
});

test("any failure of the live data falls back to the snapshot", async () => {
  for (const [what, answer, error] of [
    ["timeout", hang, "no answer within 0.05 s"],
    ["HTTP 404", status(404), "HTTP 404"],
    ["network error", async () => { throw new TypeError("Failed to fetch"); }, "Failed to fetch"],
    ["not JSON", notJson, "Unexpected token <"],
    ["wrong shape", okJson({ variants: "nope" }), "farm.json: no updated_at"],
  ]) {
    const { fetch, asked } = fakeFetch({ [FARM_URL]: answer, [SNAPSHOT_URL]: okJson(snapshot) });
    const began = Date.now();
    const loaded = await loadFarm(fetch, { timeoutMs: 50 });
    assert.equal(loaded.snapshot, true, what);
    assert.deepEqual(loaded.farm, snapshot, what);
    assert.equal(loaded.error, error, what);
    assert.deepEqual(asked, [FARM_URL, SNAPSHOT_URL], what);
    assert.ok(Date.now() - began < 2000, `${what} took too long`);
  }
});

test("the timeout is 5 s by default", async () => {
  // Fake timers would hide a wrong default; read it through the error text.
  const { fetch } = fakeFetch({ [FARM_URL]: hang, [SNAPSHOT_URL]: okJson(snapshot) });
  const { mock } = test;
  mock.timers.enable({ apis: ["setTimeout"] });
  try {
    const pending = loadFarm(fetch);
    mock.timers.tick(4999);
    await Promise.resolve();
    mock.timers.tick(1);
    const loaded = await pending;
    assert.equal(loaded.error, "no answer within 5 s");
  } finally {
    mock.timers.reset();
  }
});

test("with neither the live data nor the snapshot, the result is null", async () => {
  const { fetch } = fakeFetch({ [FARM_URL]: status(500), [SNAPSHOT_URL]: status(404) });
  assert.equal(await loadFarm(fetch), null);
});

test("validFarm accepts the snapshot and rejects bad data", () => {
  assert.equal(validFarm(snapshot), snapshot);
  const variant = snapshot.variants[0];
  for (const bad of [
    null,
    [],
    { ...snapshot, updated_at: "yesterday" },
    { ...snapshot, variants: [{ ...variant, failures: -1 }] },
    { ...snapshot, variants: [{ ...variant, seeds_searched: 1.5 }] },
    { ...snapshot, variants: [{ ...variant, app: "" }] },
    { ...snapshot, variants: [{ ...variant, by_invariant: { x: "1" } }] },
    { ...snapshot, variants: [{ ...variant, recent_finds: [{ seed: "12", invariant: "x", at: live.updated_at }] }] },
    { ...snapshot, variants: [{ ...variant, recent_finds: [{ seed: 2 ** 53, invariant: "x", at: live.updated_at }] }] },
  ]) {
    assert.throws(() => validFarm(bad), /farm\.json/, JSON.stringify(bad)?.slice(0, 80));
  }
});

test("age reads like 'updated 12 min ago'", () => {
  const at = "2026-12-03T08:00:00Z";
  const later = (minutes) => Date.parse(at) + minutes * 60_000;
  assert.equal(age(at, later(0.5)), "updated just now");
  assert.equal(age(at, later(12)), "updated 12 min ago");
  assert.equal(age(at, later(59)), "updated 59 min ago");
  assert.equal(age(at, later(60)), "updated 1 h ago");
  assert.equal(age(at, later(47 * 60)), "updated 47 h ago");
  assert.equal(age(at, later(3 * 24 * 60)), "updated 3 days ago");
  assert.equal(age(at, later(-5)), "updated just now"); // a clock behind
});

test("recentFinds: each variant's newest find, newest first", () => {
  const finds = recentFinds(snapshot);
  const failing = snapshot.variants.filter((v) => v.recent_finds.length > 0);
  assert.equal(finds.length, failing.length);
  for (const v of failing) {
    assert.deepEqual(finds.find((f) => f.app === v.app && f.variant === v.variant),
      { app: v.app, variant: v.variant, ...v.recent_finds[0] });
  }
  for (let i = 1; i < finds.length; i++) {
    assert.ok(Date.parse(finds[i - 1].at) >= Date.parse(finds[i].at));
  }
});

test("every app and variant's newest find in the snapshot replays in swarm mode", { timeout: 120_000 }, () => {
  const bin = new URL("../target/release/evocation", import.meta.url).pathname;
  for (const v of snapshot.variants) {
    const find = v.recent_finds[0];
    if (!find) continue;
    const r = spawnSync(bin, ["run", "--app", v.app, "--variant", v.variant, "--seed", String(find.seed), "--swarm"],
      { encoding: "utf8" });
    assert.equal(r.status, 1, `${v.app} ${v.variant} seed ${find.seed}: ${r.stdout}${r.stderr}`);
    const outcome = r.stdout.split("\n").find((l) => l.startsWith("outcome: "));
    const invariant = find.invariant === "event_limit" ? "event limit" : `violation of ${find.invariant} `;
    assert.ok(outcome.includes(invariant), `${v.app} ${v.variant} seed ${find.seed}: ${outcome}`);
  }
});
