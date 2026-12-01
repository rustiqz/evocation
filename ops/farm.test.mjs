// Smoke tests of ops/farm.sh (design section 22), run by check.sh with
// `node --test ops/`. Need target/release/evocation (check.sh builds it).
//
// Each test runs farm ticks against a scratch directory (FARM_ROOT, FARM_BIN,
// FARM_NO_PUSH=1). The time budget is large and FARM_MAX_CHUNKS fixes how
// many 20-seed chunks a tick runs, so the cursors after every tick are exact
// whatever the machine's speed. The tests check:
// - farm.json has the shape design 22 gives, and its totals agree with its
//   finds and with `hunt --all` over the same seeds (nothing counted twice);
// - chunks go to the variant with the fewest seeds searched, and the second
//   tick continues from the first;
// - corrupt state is moved aside and that key starts again;
// - the time budget stops a tick; a pause file makes it change nothing;
// - publishing keeps the data repository at one commit.

import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const repo = resolve(import.meta.dirname, "..");
const bin = join(repo, "target/release/evocation");
const CHUNK = 20;

// One tick; returns its log. `extra` overrides the environment (undefined
// removes a variable).
function tick(root, extra = {}) {
  const env = {
    ...process.env, FARM_ROOT: root, FARM_BIN: bin, FARM_NO_PUSH: "1",
    FARM_BUDGET_SECONDS: "1000", FARM_CHUNK: String(CHUNK), ...extra,
  };
  for (const [k, v] of Object.entries(env)) if (v === undefined) delete env[k];
  const r = spawnSync("bash", [join(repo, "ops/farm.sh")], { env, encoding: "utf8", timeout: 120_000 });
  assert.equal(r.status, 0, `farm.sh failed:\n${r.stdout}\n${r.stderr}`);
  return r.stdout;
}

// A scratch FARM_ROOT for `body`, removed afterwards.
function withRoot(body) {
  assert.ok(statSync(bin).isFile(), `${bin} is missing: cargo build --release -p evocation-cli`);
  const root = mkdtempSync(join(tmpdir(), "evocation-farm-"));
  try {
    body(root);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

const farmJson = (root) => JSON.parse(readFileSync(join(root, "data/farm.json"), "utf8"));

// Every app and variant as "app-variant", in `evocation list` order.
function targets() {
  const out = execFileSync(bin, ["list"], { encoding: "utf8" });
  const list = [];
  let app;
  for (const line of out.split("\n")) {
    if (/^\S/.test(line)) app = line.slice(0, line.indexOf(":"));
    const m = /^ {2}variants: (.*)$/.exec(line);
    if (m) for (const v of m[1].replace(" (default)", "").split(", ")) list.push(`${app}-${v}`);
  }
  return list;
}

// The schedule design 22 gives: each chunk goes to the key with the fewest
// seeds searched, ties to the first listed. Returns the cursors after `n`
// chunks from `start`, and the chunks in order.
function schedule(start, n) {
  const next = { ...start };
  const chunks = [];
  for (let i = 0; i < n; i++) {
    let pick;
    for (const key of targets()) if (pick === undefined || next[key] < next[pick]) pick = key;
    chunks.push(`${pick} ${next[pick]}..${next[pick] + CHUNK}`);
    next[pick] += CHUNK;
  }
  return { next, chunks };
}

const zeros = () => Object.fromEntries(targets().map((key) => [key, 0]));

// The chunks a tick's log reports, as "app-variant from..to".
const chunksIn = (log) =>
  [...log.matchAll(/^farm: (\S+) \((\S+)\) seeds (\d+\.\.\d+): /gm)].map((m) => `${m[1]}-${m[2]} ${m[3]}`);

// What `hunt --all` finds in 0..end: the truth the farm must agree with.
function failuresIn(key, end) {
  if (end === 0) return [];
  const [, app, variant] = /^(lock-service|raft-kv)-(.+)$/.exec(key);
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
// `hunt --all`. Returns farm.json and next_seed per "app-variant".
function check(root) {
  const farm = farmJson(root);
  assert.deepEqual(keys(farm), ["build", "build_started_at", "swarm", "updated_at", "variants"]);
  assert.match(farm.updated_at, RFC3339);
  assert.match(farm.build_started_at, RFC3339);
  assert.equal(farm.build, "local"); // FARM_BIN: not a release build
  assert.equal(farm.swarm, true);
  assert.deepEqual(farm.variants.map(({ app, variant }) => `${app}-${variant}`), targets());

  const next = {};
  for (const v of farm.variants) {
    const name = `${v.app}-${v.variant}`;
    assert.deepEqual(keys(v), [
      "app", "by_invariant", "failures", "next_seed", "recent_finds", "seeds_searched", "variant",
    ]);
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
    // And they agree with `hunt --all` over the same seeds; newest first
    // means the highest seeds first.
    const all = failuresIn(name, v.next_seed);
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

test("two ticks follow the fewest-seeds schedule exactly, then a pause", { timeout: 300_000 }, () => {
  withRoot((root) => {
    // Tick 1, 12 chunks over 9 variants: each gets 0..20, then the first
    // three listed get 20..40.
    const log1 = tick(root, { FARM_MAX_CHUNKS: "12" });
    assert.match(log1, /installed build local; counts start afresh/);
    assert.match(log1, /chunk limit of 12 reached/);
    const plan1 = schedule(zeros(), 12);
    assert.deepEqual(chunksIn(log1), plan1.chunks);
    const first = check(root);
    assert.deepEqual(first.next, plan1.next);

    // Tick 2: same binary, so no reset; it carries on from the cursors.
    const log2 = tick(root, { FARM_MAX_CHUNKS: "12" });
    assert.doesNotMatch(log2, /installed build/);
    const plan2 = schedule(plan1.next, 12);
    assert.deepEqual(chunksIn(log2), plan2.chunks);
    const second = check(root);
    assert.deepEqual(second.next, plan2.next);
    assert.equal(second.farm.build_started_at, first.farm.build_started_at);

    // A pause file: the tick exits at once and touches nothing.
    writeFileSync(join(root, "pause"), "");
    const before = snapshot(root);
    assert.match(tick(root, { FARM_MAX_CHUNKS: "12" }), /^farm: paused/);
    assert.deepEqual(snapshot(root), before);
  });
});

test("corrupt state is moved aside and that key starts again", { timeout: 300_000 }, () => {
  withRoot((root) => {
    tick(root, { FARM_MAX_CHUNKS: "12" });
    const before = check(root).next;
    // A finds file that is not JSON, and a cursor that is not a number.
    writeFileSync(join(root, "finds/lock-service-buggy.json"), "garbage\n");
    writeFileSync(join(root, "cursors/raft-kv-amnesia"), "abc\n");

    const log = tick(root, { FARM_MAX_CHUNKS: "3" });
    assert.match(log, /error: \S+lock-service-buggy.json cannot be read; lock-service \(buggy\) starts again from seed 0/);
    assert.match(log, /error: \S+raft-kv-amnesia cannot be read; raft-kv \(amnesia\) starts again from seed 0/);
    // Both start from 0, so they get the first chunks: buggy 0..20 and
    // amnesia 0..20, then buggy again (20..40, ties go to the first listed).
    const plan = schedule({ ...before, "lock-service-buggy": 0, "raft-kv-amnesia": 0 }, 3);
    assert.deepEqual(chunksIn(log), plan.chunks);
    // Every variant is published, and the restarted ones agree with hunt --all.
    assert.deepEqual(check(root).next, plan.next);
    assert.equal(readFileSync(join(root, "finds/lock-service-buggy.json.corrupt"), "utf8"), "garbage\n");
    assert.ok(existsSync(join(root, "finds/raft-kv-amnesia.json.corrupt")));

    // Corrupt again: the old .corrupt file is replaced, and the tick still
    // publishes every variant.
    writeFileSync(join(root, "finds/lock-service-buggy.json"), "{\"next_seed\": \"x\"}\n");
    tick(root, { FARM_MAX_CHUNKS: "0" });
    assert.equal(readFileSync(join(root, "finds/lock-service-buggy.json.corrupt"), "utf8"), "{\"next_seed\": \"x\"}\n");
    assert.equal(check(root).next["lock-service-buggy"], 0);
  });
});

test("the time budget stops a tick", { timeout: 120_000 }, () => {
  withRoot((root) => {
    // A budget of 0: no chunk at all, but farm.json is still written.
    const none = tick(root, { FARM_BUDGET_SECONDS: "0" });
    assert.match(none, /time budget of 0 s spent/);
    assert.deepEqual(chunksIn(none), []);
    assert.deepEqual(check(root).next, zeros());
    // A budget of 1 s and no chunk limit: it stops by itself.
    const short = tick(root, { FARM_BUDGET_SECONDS: "1" });
    assert.match(short, /time budget of 1 s spent/);
    assert.ok(chunksIn(short).length >= 1, short);
    check(root);
  });
});

test("publishing keeps the data repository at one commit", { timeout: 120_000 }, () => {
  withRoot((root) => {
    const remotes = [0, 1].map(() => mkdtempSync(join(tmpdir(), "evocation-data-")));
    try {
      for (const remote of remotes) execFileSync("git", ["init", "-q", "--bare", "-b", "main", remote]);
      const git = (remote, ...args) => execFileSync("git", ["-C", remote, ...args], { encoding: "utf8" });
      // No hunting (budget 0): this is about the push.
      const push = (remote) => tick(root, { FARM_NO_PUSH: undefined, FARM_DATA_REPO: remote, FARM_BUDGET_SECONDS: "0" });
      for (let i = 0; i < 2; i++) {
        assert.match(push(remotes[0]), /^farm: published farm.json$/m);
        assert.equal(git(remotes[0], "rev-list", "--count", "main").trim(), "1");
        // What was pushed is exactly the farm.json the tick wrote.
        assert.equal(git(remotes[0], "show", "main:farm.json"), readFileSync(join(root, "data/farm.json"), "utf8"));
      }
      // A changed FARM_DATA_REPO takes effect on the next push: the new
      // repository gets the commit, the old one is left alone.
      const old = git(remotes[0], "rev-parse", "main");
      assert.match(push(remotes[1]), /^farm: published farm.json$/m);
      assert.equal(git(remotes[1], "rev-list", "--count", "main").trim(), "1");
      assert.equal(git(remotes[1], "show", "main:farm.json"), readFileSync(join(root, "data/farm.json"), "utf8"));
      assert.equal(git(remotes[0], "rev-parse", "main"), old);
    } finally {
      for (const remote of remotes) rmSync(remote, { recursive: true, force: true });
    }
  });
});
