// Check that the browser build and the CLI agree, byte for byte.
//
// For every variant of each app below and seeds 0..200 (200 excluded) plus
// 453, and in swarm mode seeds 0..50 plus one pinned failing swarm seed per
// failing variant (swarm runs are longer; fewer seeds keep CI quick), the
// wasm build and `evocation run` must report the same outcome and trace hash.
// A pinned swarm seed that no longer fails is a mismatch too. For the listed shrink seeds (lock-service buggy 11 and 453,
// raft-kv stale-reads 53, amnesia 17, lying-fsync 0 and rollback 19), the
// shrunk scenarios must be identical, and so must the shrunk swarm scenario
// of lock-service buggy seed 14 (its lowest failing swarm seed). Every file of the scenario gallery
// (`list_scenarios`) must replay to the same outcome and trace hash in the
// wasm build and with `evocation replay --file`, and a gallery file shrunk
// from one of those seeds must equal the shrunk scenario (its "comment" aside).
// Exits 1 on any mismatch, 2 if something cannot run at all.
//
// Usage: node web/compare.mjs [path/to/pkg] [path/to/evocation]
// Defaults: web/static/pkg (from wasm-pack) and target/release/evocation.
// Only Node built-ins: no packages to install.

import { execFile } from "node:child_process";
import { readFileSync } from "node:fs";
import { availableParallelism } from "node:os";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);

const SEEDS = [...Array.from({ length: 200 }, (_, i) => String(i)), "453"];
const SWARM_SEEDS = Array.from({ length: 50 }, (_, i) => String(i));
// The lowest failing swarm seed from 50 up, per variant that fails in swarm
// mode (`evocation hunt --swarm --seeds 50..3000`). figure-8 and lease-reads
// have none there, nor do the correct variants.
const SWARM_PINNED = {
  "lock-service": { buggy: "103" },
  "raft-kv": { "stale-reads": "131", amnesia: "73", "lying-fsync": "161", rollback: "55" },
};
const APPS = [
  { app: "lock-service", variants: ["buggy", "fenced"], shrinks: [{ variant: "buggy", seeds: ["11", "453"] }] },
  {
    app: "raft-kv",
    variants: ["correct", "stale-reads", "amnesia", "lying-fsync", "figure-8", "rollback", "lease-reads"],
    shrinks: [
      { variant: "stale-reads", seeds: ["53"] },
      { variant: "amnesia", seeds: ["17"] },
      { variant: "lying-fsync", seeds: ["0"] },
      { variant: "rollback", seeds: ["19"] },
    ],
  },
];

const pkg = resolve(process.argv[2] ?? "web/static/pkg");
const cli = resolve(process.argv[3] ?? "target/release/evocation");

// ----- the wasm side -----

let wasm;
try {
  wasm = await import(pathToFileURL(`${pkg}/evocation_web.js`).href);
  wasm.initSync({ module: readFileSync(`${pkg}/evocation_web_bg.wasm`) });
} catch (e) {
  console.error(`error: cannot load the wasm build from ${pkg} (run wasm-pack first): ${e.message}`);
  process.exit(2);
}

// The wrapper's `ok` value, or throw its error.
function ok(text) {
  const reply = JSON.parse(text);
  if ("error" in reply) throw new Error(reply.error);
  return reply.ok;
}

// The CLI's seconds format: 4.729088 s.
function seconds(us) {
  return `${Math.floor(us / 1e6)}.${String(us % 1e6).padStart(6, "0")} s`;
}

// The outcome line exactly as the CLI prints it (cli/src/main.rs, `describe`).
function describe(o) {
  switch (o.kind) {
    case "completed": return "completed, no invariant violated";
    case "event_limit": return "hit the event limit (a livelock?), counted as a failure";
    case "violation":
      return `violation of ${o.invariant} at ${seconds(o.time)} (trace entry ${o.event_index}): ${o.message}`;
    default: throw new Error(`unknown outcome ${JSON.stringify(o)}`);
  }
}

// ----- the CLI side -----

// Run the CLI; exit codes 0 (clean) and 1 (failure found) are both answers.
async function evocation(args) {
  try {
    return (await run(cli, args, { maxBuffer: 1 << 26 })).stdout;
  } catch (e) {
    if (e.code === 1) return e.stdout;
    throw new Error(`evocation ${args.join(" ")}: ${e.stderr || e.message}`);
  }
}

// The text after `prefix` on the line that starts with it.
function line(stdout, prefix) {
  const found = stdout.split("\n").find((l) => l.startsWith(prefix));
  if (found === undefined) throw new Error(`no '${prefix}' line in:\n${stdout}`);
  return found.slice(prefix.length);
}

// Run `work` over `items`, a few at a time, keeping the order of results.
async function inParallel(items, work) {
  const results = new Array(items.length);
  let next = 0;
  const worker = async () => {
    while (next < items.length) {
      const i = next++;
      results[i] = await work(items[i]);
    }
  };
  await Promise.all(Array.from({ length: availableParallelism() }, worker));
  return results;
}

// ----- compare -----

let mismatches = 0;
function mismatch(what, wasmValue, cliValue) {
  mismatches++;
  console.log(`MISMATCH ${what}\n  wasm: ${wasmValue}\n  cli:  ${cliValue}`);
}

async function main() {
  const began = performance.now();
  for (const { app, variants, shrinks } of APPS) {
    await compareRuns(app, variants, false);
    await compareRuns(app, variants, true);
    for (const { variant, seeds } of shrinks) await compareShrinks(app, variant, seeds, false);
  }
  await compareShrinks("lock-service", "buggy", ["14"], true);
  await compareGallery();

  const took = ((performance.now() - began) / 1000).toFixed(1);
  if (mismatches > 0) {
    console.log(`FAIL: ${mismatches} mismatches (${took} s)`);
    process.exit(1);
  }
  console.log(`OK: wasm and CLI agree on every outcome, trace hash and shrunk scenario (${took} s)`);
}

// `--swarm` for the CLI when `swarm` is set.
const swarmFlag = (swarm) => (swarm ? ["--swarm"] : []);

async function compareRuns(app, variants, swarm) {
  const pinned = swarm ? SWARM_PINNED[app] : {};
  const jobs = variants.flatMap((variant) => {
    const seeds = swarm ? [...SWARM_SEEDS, ...(pinned[variant] ? [pinned[variant]] : [])] : SEEDS;
    return seeds.map((seed) => ({ variant, seed }));
  });
  const counts = { completed: 0, violation: 0, event_limit: 0 };

  await inParallel(jobs, async ({ variant, seed }) => {
    const stdout = await evocation(["run", "--app", app, "--variant", variant, "--seed", seed, ...swarmFlag(swarm)]);
    const report = ok(wasm.run(app, variant, seed, swarm));
    const what = `${app} ${variant} seed ${seed}${swarm ? " (swarm)" : ""}`;
    counts[report.outcome.kind]++;
    const outcome = describe(report.outcome);
    const cliOutcome = line(stdout, "outcome: ");
    if (outcome !== cliOutcome) mismatch(`outcome, ${what}`, outcome, cliOutcome);
    const cliHash = line(stdout, "trace:   ").match(/hash ([0-9a-f]{16})$/)?.[1];
    if (report.trace_hash !== cliHash) mismatch(`trace hash, ${what}`, report.trace_hash, cliHash);
    if (pinned[variant] === seed && report.outcome.kind !== "violation") {
      mismatch(`pinned swarm seed no longer fails, ${what}`, report.outcome.kind, "violation");
    }
  });
  console.log(`${app} runs${swarm ? " in swarm mode" : ""}: ${jobs.length} (${variants.join(", ")} x seeds ${swarm ? "0..50, plus pinned " + JSON.stringify(pinned) : "0..200 + 453"}): ` +
    `${counts.violation} violations, ${counts.completed} completed, ${counts.event_limit} event limits`);
}

async function compareShrinks(app, variant, seeds, swarm) {
  for (const seed of seeds) {
    const stdout = await evocation(["shrink", "--app", app, "--variant", variant, "--seed", seed, ...swarmFlag(swarm)]);
    const small = ok(wasm.shrink(app, variant, seed, swarm));
    const cliScenario = line(stdout, "scenario: ");
    const what = `${app} ${variant} seed ${seed}${swarm ? " (swarm)" : ""}`;
    if (small.scenario !== cliScenario) mismatch(`shrunk scenario, ${what}`, small.scenario, cliScenario);
    console.log(`${app} shrink ${what}: faults ${small.before.faults.length} -> ` +
      `${small.after.faults.length} (cli: ${line(stdout, "faults:   ")})`);
    if (swarm) continue; // gallery files are shrunk from plain seeds
    // The gallery file shrunk from this seed, if any, is this scenario.
    for (const item of gallery()) {
      const file = JSON.parse(item.scenario);
      if (item.app !== app || item.variant !== variant || String(file.seed) !== seed) continue;
      delete file.comment;
      const want = JSON.stringify(JSON.parse(small.scenario));
      if (JSON.stringify(file) !== want) mismatch(`gallery file ${item.path}`, JSON.stringify(file), want);
      else console.log(`  gallery file ${item.path} is this shrunk scenario`);
    }
  }
}

// The scenario gallery, as the page gets it.
const gallery = () => ok(wasm.list_scenarios());

async function compareGallery() {
  const items = gallery();
  await inParallel(items, async ({ app, variant, path, scenario }) => {
    const stdout = await evocation(["replay", "--app", app, "--variant", variant, "--file", path]);
    const report = ok(wasm.run(app, variant, scenario, false));
    const outcome = describe(report.outcome);
    const cliOutcome = line(stdout, "outcome: ");
    if (outcome !== cliOutcome) mismatch(`outcome, gallery ${path}`, outcome, cliOutcome);
    const cliHash = line(stdout, "trace:   ").match(/hash ([0-9a-f]{16})$/)?.[1];
    if (report.trace_hash !== cliHash) mismatch(`trace hash, gallery ${path}`, report.trace_hash, cliHash);
  });
  console.log(`gallery: ${items.length} scenario files replayed (${items.map((i) => i.path).join(", ")})`);
}

main().catch((e) => {
  console.error(`error: ${e.message}`);
  process.exit(2);
});
