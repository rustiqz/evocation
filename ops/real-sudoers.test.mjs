// ops/real-sudoers allows every command `evocation real` runs through sudo
// for the partition and netem faults, and no other (design 23). Run by
// check.sh with `node --test ops/`; needs target/release/evocation.
//
// No root needed: EVOCATION_SUDO points at a fake sudo that logs its
// arguments and succeeds, so the driver runs its whole fault schedule
// (nothing is really cut or slowed). Each logged command must then match one
// of the file's regular expressions, as sudo would match it.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const repo = resolve(import.meta.dirname, "..");
const bin = join(repo, "target/release/evocation");

// The file's rules as [tool, RegExp]. Continuation lines are joined first.
function rules() {
  const text = readFileSync(join(repo, "ops/real-sudoers"), "utf8")
    .split("\n")
    .filter((line) => !line.startsWith("#"))
    .join("\n")
    .replace(/\\\n/g, " ");
  const found = [];
  for (const [, tool, args] of text.matchAll(/\/usr\/sbin\/(iptables|tc) (\^[^$]*\$)/g)) {
    found.push([tool, new RegExp(args)]);
  }
  return found;
}

const allowed = (list, tool, args) => list.some(([t, re]) => t === tool && re.test(args));

test("the rules are anchored and reject what they must", () => {
  const list = rules();
  assert.equal(list.length, 8);
  assert.ok(allowed(list, "iptables", "-w -A EVOCATION -p tcp --dport 40123 -j DROP"));
  assert.ok(!allowed(list, "iptables", "-w -A INPUT -p tcp --dport 22 -j DROP"));
  assert.ok(!allowed(list, "iptables", "-w -F INPUT"));
  assert.ok(!allowed(list, "iptables", "-w -A EVOCATION -p tcp --dport 1 -j DROP -t nat"));
  assert.ok(!allowed(list, "tc", "qdisc del dev eth0 root"));
  assert.ok(!allowed(list, "tc", "qdisc replace dev lo root handle 1: netem delay 1ms"));
});

test("every command the driver runs is allowed, and it cleans up", () => {
  const dir = mkdtempSync(join(tmpdir(), "evocation-sudoers-"));
  try {
    const log = join(dir, "commands.log");
    const sudo = join(dir, "sudo");
    writeFileSync(sudo, `#!/bin/sh\n[ "$1" = -n ] || exit 1\nshift\necho "$*" >> '${log}'\n`);
    chmodSync(sudo, 0o755);
    const r = spawnSync(
      bin,
      ["real", "--app", "raft-kv", "--duration", "8", "--nemesis", "partition,netem", "--seed", "1"],
      { env: { ...process.env, EVOCATION_SUDO: sudo }, encoding: "utf8", timeout: 60_000 },
    );
    assert.equal(r.status, 0, `${r.stdout}\n${r.stderr}`);
    const commands = readFileSync(log, "utf8").trim().split("\n");
    const list = rules();
    for (const command of commands) {
      const [tool, ...args] = command.split(" ");
      assert.ok(allowed(list, tool, args.join(" ")), `not allowed by ops/real-sudoers: ${command}`);
    }
    // Over 8 s there is a fault every 0.5 to 2 s: both kinds happen.
    assert.ok(commands.some((c) => c.includes("-j DROP")), commands.join("\n"));
    assert.ok(commands.some((c) => c.includes(" netem ")), commands.join("\n"));
    // Setup first, teardown last.
    assert.equal(commands[0], "iptables -w -N EVOCATION");
    assert.deepEqual(commands.slice(-4), [
      "iptables -w -F EVOCATION",
      "iptables -w -D INPUT -i lo -j EVOCATION",
      "iptables -w -X EVOCATION",
      "tc qdisc del dev lo root",
    ]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
