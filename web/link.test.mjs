// Tests for web/static/link.js (shareable links) and web/static/tour.js (the
// guided tour). Run: node --test web/
//
// The catalogue is this build's: the apps and variants from `evocation list`
// (the release binary, built by check.sh) and the gallery from the manifest
// in web/src/lib.rs, with each file's comment read from the file itself.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import test from "node:test";
import { defaultLink, formatLink, parseLink } from "./static/link.js";
import { entryForStop, stepTime, storySteps } from "./static/tour.js";

const root = new URL("../", import.meta.url);

// "lock-service: ...\n  variants: buggy (default), fenced\n..." -> apps.
function listApps() {
  const bin = new URL("target/release/evocation", root).pathname;
  const r = spawnSync(bin, ["list"], { encoding: "utf8" });
  assert.equal(r.status, 0, r.stderr);
  const apps = [];
  for (const line of r.stdout.split("\n")) {
    const variants = /^ {2}variants: (.*)$/.exec(line);
    if (variants) apps.at(-1).variants = variants[1].split(", ").map((v) => v.replace(" (default)", ""));
    else if (/^\S+: /.test(line)) apps.push({ name: line.slice(0, line.indexOf(":")), variants: [] });
  }
  return apps;
}

// The manifest's gallery_file!("app", "variant", "path") entries.
function gallery() {
  const lib = readFileSync(new URL("web/src/lib.rs", root), "utf8");
  const files = [...lib.matchAll(/gallery_file!\(\s*"([^"]+)",\s*"([^"]+)",\s*"([^"]+)"\s*\)/g)];
  return files.map(([, app, variant, path]) => ({
    app, variant, path,
    name: path.split("/").at(-1).replace(/\.json$/, ""),
    comment: JSON.parse(readFileSync(new URL(path, root), "utf8")).comment,
  }));
}

const catalogue = { apps: listApps(), scenarios: gallery() };
const defaults = defaultLink(catalogue);
const parse = (hash) => parseLink(hash, catalogue);
const link = (fields) => ({ ...defaults, ...fields });

test("the catalogue is what the site ships", () => {
  assert.deepEqual(catalogue.apps.map((a) => a.name), ["lock-service", "raft-kv"]);
  assert.equal(catalogue.apps[0].variants[0], "buggy");
  assert.equal(catalogue.scenarios.length, 8);
  // A link names a file by its name alone, so names must be unique.
  const names = catalogue.scenarios.map((s) => s.name);
  assert.equal(new Set(names).size, names.length);
});

test("no hash gives the defaults and no message", () => {
  for (const hash of ["", "#"]) assert.deepEqual(parse(hash), { link: defaults, problems: [] });
  assert.deepEqual(defaults, { app: "lock-service", variant: "buggy", swarm: false, seed: null, file: null, t: null });
});

test("a seed link round trips for every app and variant", () => {
  const seeds = ["0", "453", "18446744073709551615"];
  for (const { name, variants } of catalogue.apps) {
    for (const variant of variants) {
      for (const seed of seeds) {
        for (const swarm of [false, true]) {
          for (const t of [null, 0, 4_729_088]) {
            const want = link({ app: name, variant, seed, swarm, t });
            const hash = formatLink(want);
            assert.deepEqual(parse(hash), { link: want, problems: [] }, hash);
            assert.equal(formatLink(parse(hash).link), hash);
          }
        }
      }
    }
  }
});

test("a gallery link round trips for every file", () => {
  for (const s of catalogue.scenarios) {
    for (const t of [null, 2_161_000]) {
      const want = link({ app: s.app, variant: s.variant, file: s.name, t });
      const hash = formatLink(want);
      assert.deepEqual(parse(hash), { link: want, problems: [] }, hash);
    }
  }
  // The file alone is enough: it names its app and variant.
  assert.deepEqual(parse("#file=figure-8").link, link({ app: "raft-kv", variant: "figure-8", file: "figure-8" }));
});

test("the format is the one in the design", () => {
  assert.equal(formatLink(link({ app: "raft-kv", variant: "correct", seed: "7", swarm: true, t: 1_500_000 })),
    "#app=raft-kv&variant=correct&seed=7&swarm=1&t=1500000");
  assert.equal(formatLink(link({ app: "raft-kv", variant: "figure-8", file: "figure-8", t: 2_161_000 })),
    "#app=raft-kv&variant=figure-8&file=figure-8&t=2161000");
  // Without a run: the inputs only, and no position.
  assert.equal(formatLink(link({ swarm: true, t: 5 })), "#app=lock-service&variant=buggy&swarm=1");
  // Keys in any order, with or without the "#", parse the same.
  assert.deepEqual(parse("t=9&seed=3&variant=fenced&app=lock-service").link,
    link({ variant: "fenced", seed: "3", t: 9 }));
});

test("a variant alone belongs to the first app; a seed's leading zeros go", () => {
  assert.deepEqual(parse("#variant=fenced&seed=0011"), { link: link({ variant: "fenced", seed: "11" }), problems: [] });
});

// Each bad link: what the page falls back to, and that it says so.
const BAD = [
  ["unknown app", "#app=nope&seed=3", link({})],
  ["unknown variant", "#app=raft-kv&variant=nope&seed=3", link({ app: "raft-kv", variant: "correct" })],
  ["another app's variant", "#app=lock-service&variant=correct&seed=3", link({})],
  ["variant without app, not of the first app", "#variant=figure-8&seed=1", link({})],
  ["letters for a seed", "#app=raft-kv&seed=abc", link({ app: "raft-kv", variant: "correct" })],
  ["a negative seed", "#seed=-1", link({})],
  ["a fractional seed", "#seed=1.5", link({})],
  ["an empty seed", "#seed=", link({})],
  ["a seed above u64", "#seed=18446744073709551616", link({})],
  ["a seed far above u64", `#seed=${"9".repeat(40)}`, link({})],
  ["unknown file", "#file=nope", link({})],
  ["a file and a seed", "#file=figure-8&seed=3", link({})],
  ["a file with another app", "#app=lock-service&file=figure-8",
    link({ app: "raft-kv", variant: "figure-8", file: "figure-8" })],
  ["a file with swarm", "#file=amnesia&swarm=1", link({ app: "raft-kv", variant: "amnesia", file: "amnesia" })],
  ["swarm not 1 or 0", "#seed=3&swarm=yes", link({ seed: "3" })],
  ["a negative t", "#seed=3&t=-5", link({ seed: "3" })],
  ["t in exponent form", "#seed=3&t=1e6", link({ seed: "3" })],
  ["t too large to be exact", "#seed=3&t=9007199254740993", link({ seed: "3" })],
  ["an unknown key", "#seed=3&speed=10", link({ seed: "3" })],
  ["a repeated key", "#seed=3&seed=4", link({})],
  ["broken percent-encoding", "#app=%E0%A4%A&seed=1", link({})],
  ["a script for an app name", "#app=<script>alert(1)</script>", link({})],
];

test("a bad or unknown value gives a message and falls back to the defaults", () => {
  for (const [what, hash, want] of BAD) {
    const { link: got, problems } = parse(hash);
    assert.deepEqual(got, want, what);
    assert.ok(problems.length >= 1, `${what}: no message`);
    for (const p of problems) assert.equal(typeof p, "string");
    // What the page falls back to is itself a clean link.
    assert.deepEqual(parse(formatLink(got)), { link: got, problems: [] }, what);
  }
});

test("messages name the value that was wrong", () => {
  assert.deepEqual(parse("#app=nope&seed=3").problems, ['unknown app "nope"; showing lock-service', "seed 3 is not run"]);
  assert.deepEqual(parse("#seed=3&swarm=yes").problems, ['swarm must be 1 or 0, not "yes"; swarm mode is off']);
  assert.deepEqual(parse("#seed=3&seed=4").problems, ['"seed" is given more than once, ignored']);
});

// ----- the guided tour -----

test("step times are read to the millisecond", () => {
  assert.equal(stepTime("2.161 s: n1 crashes"), 2_161_000);
  assert.equal(stepTime("12.000 s: x"), 12_000_000);
  assert.equal(stepTime("0.191 s: x"), 191_000);
  for (const line of ["Expected: ...", "2.16 s: x", "2.161s: x", " 2.161 s: x", "2.161 s:x"]) {
    assert.equal(stepTime(line), null, line);
  }
});

test("every gallery story is a tour: each step timed, in order", () => {
  for (const s of catalogue.scenarios) {
    const steps = storySteps(s.comment);
    assert.equal(steps.length, s.comment.length - 2, s.name);
    assert.ok(steps.length >= 2, s.name);
    for (let i = 0; i < steps.length; i++) {
      assert.notEqual(steps[i].time, null, `${s.name} step ${i + 1}`);
      if (i > 0) assert.ok(steps[i].time >= steps[i - 1].time, `${s.name} step ${i + 1}`);
    }
  }
});

test("a stop shows the first entry at or after its time", () => {
  const entries = [{ time: 0 }, { time: 5 }, { time: 5 }, { time: 9 }];
  assert.equal(entryForStop(entries, 0), 0);
  assert.equal(entryForStop(entries, 3), 1);
  assert.equal(entryForStop(entries, 5), 1);
  assert.equal(entryForStop(entries, 9), 3);
  assert.equal(entryForStop(entries, 10), 3);
});
