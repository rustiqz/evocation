// Smoke test of ops/farm.sh (design section 22), run by check.sh with
// `node --test ops/`. Needs target/release/evocation (check.sh builds it).
//
// Runs two farm ticks against a scratch directory (FARM_ROOT, FARM_BIN,
// FARM_NO_PUSH=1, FARM_BUDGET_SECONDS=5, FARM_CHUNK=20) and checks:
// - farm.json has the shape design 22 gives, and its totals agree with its
//   finds and with `hunt --all` over the same seeds (nothing counted twice);
// - the cursors advance, and the second tick continues from the first;
// - with a pause file the farm exits at once and changes nothing.

import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const repo = resolve(import.meta.dirname, "..");
const bin = join(repo, "target/release/evocation");
// Small chunks, so the two short ticks give some app and variant a second
// chunk: that checks counts add up across chunks and cursors carry on.
const CHUNK = 20;

// One tick; returns its log. `extra` overrides the environment.
function tick(root, extra = {}) {
  const env = {
    ...process.env, FARM_ROOT: root, FARM_BIN: bin, FARM_NO_PUSH: "1", FARM_BUDGET_SECONDS: "5",
    FARM_CHUNK: String(CHUNK), ...extra,
  };
  for (const [k, v] of Object.entries(env)) if (v === undefined) delete env[k];
  const r = spawnSync("bash", [join(repo, "ops/farm.sh")], { env, encoding: "utf8" });
  assert.equal(r.status, 0, `farm.sh failed:\n${r.stdout}\n${r.stderr}`);
  return r.stdout;
}

const farmJson = (root) => JSON.parse(readFileSync(join(root, "data/farm.json"), "utf8"));

// Every app and variant, in `evocation list` order.
function targets() {
  const out = execFileSync(bin, ["list"], { encoding: "utf8" });
  const list = [];
  let app;
  for (const line of out.split("\n")) {
    if (/^\S/.test(line)) app = line.slice(0, line.indexOf(":"));
    const m = /^ {2}variants: (.*)$/.exec(line);
    if (m) for (const v of m[1].replace(" (default)", "").split(", ")) list.push({ app, variant: v });
  }
  return list;
}

// What `hunt --all` finds in 0..end: the truth the farm must agree with.
function failuresIn({ app, variant }, end) {
  if (end === 0) return [];
  const r = spawnSync(bin, [
    "hunt", "--app", app, "--variant", variant, "--seeds", `0..${end}`, "--swarm", "--all", "--json",
  ], { encoding: "utf8" });
  assert.ok(r.status === 0 || r.status === 1, r.stderr);
  const lines = r.stdout.trim().split("\n").map((l) => JSON.parse(l));
  return lines.filter((l) => "seed" in l).map((l) => ({
    seed: l.seed, invariant: l.outcome.invariant ?? l.outcome.kind,
  }));
}

const RFC3339 = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$/;
const keys = (o) => Object.keys(o).sort();

// The shape of farm.json, its internal consistency and its agreement with
// `hunt --all`. Returns next_seed per "app-variant".
function check(root) {
  const farm = farmJson(root);
  assert.deepEqual(keys(farm), ["build", "build_started_at", "swarm", "updated_at", "variants"]);
  assert.match(farm.updated_at, RFC3339);
  assert.match(farm.build_started_at, RFC3339);
  assert.equal(farm.build, "local"); // FARM_BIN: not a release build
  assert.equal(farm.swarm, true);
  assert.deepEqual(farm.variants.map(({ app, variant }) => ({ app, variant })), targets());

  const next = {};
  for (const v of farm.variants) {
    const name = `${v.app}-${v.variant}`;
    assert.deepEqual(keys(v), [
      "app", "by_invariant", "failures", "next_seed", "recent_finds", "seeds_searched", "variant",
    ]);
    assert.ok(Number.isSafeInteger(v.next_seed) && v.next_seed % CHUNK === 0, name);
    assert.equal(v.seeds_searched, v.next_seed, name);
    // Totals agree with each other and with the finds.
    const sum = Object.values(v.by_invariant).reduce((a, b) => a + b, 0);
    assert.equal(v.failures, sum, name);
    assert.equal(v.recent_finds.length, Math.min(20, v.failures), name);
    for (const f of v.recent_finds) {
      assert.deepEqual(keys(f), ["at", "invariant", "seed"]);
      assert.ok(f.seed < v.next_seed && f.invariant in v.by_invariant, name);
      assert.match(f.at, RFC3339);
    }
    // Newest first: later chunks hold higher seeds, so seeds go down.
    const seeds = v.recent_finds.map((f) => f.seed);
    assert.deepEqual(seeds, [...seeds].sort((a, b) => b - a), name);
    // And they agree with `hunt --all` over the same seeds.
    const all = failuresIn(v, v.next_seed);
    assert.equal(v.failures, all.length, name);
    const counts = {};
    for (const f of all) counts[f.invariant] = (counts[f.invariant] ?? 0) + 1;
    assert.deepEqual(v.by_invariant, counts, name);
    assert.deepEqual(v.recent_finds.map(({ seed, invariant }) => ({ seed, invariant })),
      all.slice(-20).reverse(), name);
    // The cursor file says the same (it exists once a chunk has run).
    if (v.next_seed > 0) {
      assert.equal(readFileSync(join(root, "cursors", name), "utf8").trim(), String(v.next_seed));
    }
    next[name] = v.next_seed;
  }
  return { next, farm };
}

// Every file under `dir` with its size, time and content.
function snapshot(dir) {
  const files = {};
  for (const entry of readdirSync(dir, { recursive: true })) {
    const path = join(dir, entry);
    const s = statSync(path);
    files[entry] = s.isDirectory() ? "dir" : `${s.size} ${s.mtimeMs} ${readFileSync(path, "base64")}`;
  }
  return files;
}

test("two farm ticks, then a pause", { timeout: 300_000 }, () => {
  assert.ok(statSync(bin).isFile(), `${bin} is missing: cargo build --release -p evocation-cli`);
  const root = mkdtempSync(join(tmpdir(), "evocation-farm-"));
  try {
    // Tick 1: a fresh install, then chunks until the budget is spent.
    const log1 = tick(root);
    assert.match(log1, /installed build local; counts start afresh/);
    const first = check(root);
    const searched1 = Object.values(first.next).reduce((a, b) => a + b, 0);
    assert.ok(searched1 > 0, `tick 1 hunted nothing:\n${log1}`);

    // Tick 2: same binary, so no reset; it carries on from the cursors.
    const log2 = tick(root);
    assert.doesNotMatch(log2, /installed build/);
    const second = check(root);
    assert.equal(second.farm.build_started_at, first.farm.build_started_at);
    for (const [name, seed] of Object.entries(first.next)) {
      assert.ok(second.next[name] >= seed, `${name} went back from ${seed} to ${second.next[name]}`);
    }
    const searched2 = Object.values(second.next).reduce((a, b) => a + b, 0);
    assert.ok(searched2 > searched1, `tick 2 hunted nothing:\n${log2}`);
    // Chunks start where the previous one ended: each key's chunks in the
    // log run 0..500, 500..1000, and so on.
    const chunks = {};
    for (const m of `${log1}${log2}`.matchAll(/^farm: (\S+) \((\S+)\) seeds (\d+)\.\.(\d+): /gm)) {
      const name = `${m[1]}-${m[2]}`;
      assert.equal(Number(m[3]), chunks[name] ?? 0, `${name} skipped or repeated seeds`);
      chunks[name] = Number(m[4]);
    }
    assert.deepEqual(chunks, Object.fromEntries(Object.entries(second.next).filter(([, n]) => n > 0)));
    assert.ok(Object.values(chunks).some((end) => end >= 2 * CHUNK), `no key got two chunks:\n${log1}${log2}`);

    // A pause file: the tick exits at once and touches nothing.
    writeFileSync(join(root, "pause"), "");
    const before = snapshot(root);
    const log3 = tick(root);
    assert.match(log3, /^farm: paused/);
    assert.deepEqual(snapshot(root), before);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("publishing keeps the data repository at one commit", { timeout: 120_000 }, () => {
  const root = mkdtempSync(join(tmpdir(), "evocation-farm-"));
  const remote = mkdtempSync(join(tmpdir(), "evocation-data-"));
  try {
    execFileSync("git", ["init", "-q", "--bare", "-b", "main", remote]);
    // No hunting (budget 0): this is about the push.
    const push = { FARM_NO_PUSH: undefined, FARM_DATA_REPO: remote, FARM_BUDGET_SECONDS: "0" };
    const published = [];
    for (let i = 0; i < 2; i++) {
      assert.match(tick(root, push), /^farm: published farm.json$/m);
      const git = (...args) => execFileSync("git", ["-C", remote, ...args], { encoding: "utf8" });
      assert.equal(git("rev-list", "--count", "main").trim(), "1");
      published.push(git("show", "main:farm.json"));
      // What was pushed is exactly the farm.json the tick wrote.
      assert.equal(published[i], readFileSync(join(root, "data/farm.json"), "utf8"));
    }
    assert.equal(JSON.parse(published[1]).swarm, true);
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(remote, { recursive: true, force: true });
  }
});
