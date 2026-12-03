// Tests for web/static/model.js, the cluster view's model. Run: node --test web/
//
// The fixtures are real traces, written by the CLI (see web/fixtures/README.md):
//   lock-service buggy seed 11: 1563 entries, hash 9d7181b323e073f3
//   raft-kv correct seed 1:     6178 entries, hash 57a470604bb08ca7
//   lock-service buggy seed 11 --swarm: 2083 entries, hash 85c13bae2982911d
//   raft-kv amnesia seed 11 --swarm:    3057 entries, hash 37a4299f62c39b74

import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import test from "node:test";
import { buildModel, clusterAt, indexAt } from "./static/model.js";

function load(name) {
  const text = readFileSync(new URL(`./fixtures/${name}.jsonl`, import.meta.url), "utf8");
  return text.trim().split("\n").map((line) => JSON.parse(line));
}

const lock = load("lock-service-buggy-11");
const raft = load("raft-kv-correct-1");
const lockModel = buildModel(lock, 5);
const raftModel = buildModel(raft, 5);

const statusAt = (model, time, node) => clusterAt(model, time).nodes[node].status;
const isCut = (view, from, to) => view.cut.some(([a, b]) => a === from && b === to);

test("lock-service seed 11: n2 is crashed and n3 paused exactly while the faults last", () => {
  // From the trace: n2 crashes at 1.953148 s and restarts at 3.567126 s;
  // n3 is paused at 3.553787 s and resumed at 4.717499 s.
  assert.equal(statusAt(lockModel, 1_953_147, 2), "up");
  assert.equal(statusAt(lockModel, 1_953_148, 2), "crashed");
  assert.equal(statusAt(lockModel, 3_567_125, 2), "crashed");
  assert.equal(statusAt(lockModel, 3_567_126, 2), "up");

  assert.equal(statusAt(lockModel, 3_553_786, 3), "up");
  assert.equal(statusAt(lockModel, 3_553_787, 3), "paused");
  assert.equal(statusAt(lockModel, 4_717_498, 3), "paused");
  assert.equal(statusAt(lockModel, 4_717_499, 3), "up");

  // A crashed node has no state; after its restart it has its new one.
  const crashed = clusterAt(lockModel, 2_000_000).nodes[2];
  assert.equal(crashed.role, null);
  assert.equal(clusterAt(lockModel, 4_000_000).nodes[2].role, "locker");
});

test("lock-service seed 11: every message arrives or is dropped, except the last reply", () => {
  const end = lock.at(-1);
  assert.equal(end.event.type, "Violation");
  const view = clusterAt(lockModel, end.time);
  // The run stops at the violation. The resource's reply to the stale write
  // is sent at that same instant, so it is the one message still in flight.
  assert.deepEqual(view.inFlight.map(({ from, to, sent, payload }) => ({ from, to, sent, payload })), [
    { from: "n1", to: "n3", sent: 4_729_088, payload: { WriteReply: { accepted: true, token: 8 } } },
  ]);
  // Just before that instant nothing is in flight at all.
  const before = clusterAt(lockModel, end.time, indexAt(lock, end.time) - 2);
  assert.equal(lock[before.index].event.type, "Note");
  assert.equal(before.inFlight.length, 0);
});

test("every fixture: each arrival and drop is paired with exactly one message", () => {
  const names = readdirSync(new URL("./fixtures/", import.meta.url))
    .filter((f) => f.endsWith(".jsonl")).map((f) => f.slice(0, -".jsonl".length));
  assert.equal(names.length, 4);
  for (const name of names) {
    const entries = load(name);
    const nodes = 1 + Math.max(...entries.filter((e) => e.event.type === "Start").map((e) => e.event.node));
    const model = buildModel(entries, nodes);
    const pairedAt = new Map(); // entry index -> messages that end there
    for (const m of model.messages) {
      if (m.endIndex === null) continue;
      pairedAt.set(m.endIndex, (pairedAt.get(m.endIndex) ?? 0) + 1);
      // No message ends before it is sent (a random drop is the entry after).
      assert.ok(m.endIndex > m.sentIndex && m.end >= m.sent, `${name}: entry ${m.endIndex}`);
      const ev = entries[m.endIndex].event;
      assert.equal(ev.type, m.dropped ? "Dropped" : "Delivered", `${name}: entry ${m.endIndex}`);
      if (!m.dropped) assert.deepEqual(m.payload, ev.payload, `${name}: entry ${m.endIndex}`);
    }
    entries.forEach(({ event }, i) => {
      if (event.type === "Delivered" || event.type === "Dropped") {
        assert.equal(pairedAt.get(i), 1, `${name}: entry ${i} (${event.type})`);
      }
    });
  }
});

test("a Duplicated message yields two arrivals", () => {
  // At 0.791327 s n2's Acquire to n0 is sent and duplicated.
  const sent = lockModel.messages.filter((m) => m.sent === 791_327 && m.from === "n2" && m.to === "n0");
  assert.equal(sent.length, 2);
  assert.equal(lock[sent[0].sentIndex].event.type, "Sent");
  assert.equal(lock[sent[1].sentIndex].event.type, "Duplicated");
  for (const m of sent) {
    assert.deepEqual(m.payload, { Acquire: { req: 11 } });
    assert.equal(m.dropped, false);
    assert.equal(lock[m.endIndex].event.type, "Delivered");
  }
  // The copies take different delays: 0.808221 s and 0.815495 s.
  assert.deepEqual(sent.map((m) => m.end).sort((a, b) => a - b), [808_221, 815_495]);
  // Both are in flight between the send and the first arrival.
  assert.equal(clusterAt(lockModel, 800_000).inFlight.filter((m) => m.sent === 791_327).length, 2);
});

test("a Partition cuts links until its Heal", () => {
  // 1.940327 s: the link n1 -> n3 is cut; healed at 3.134216 s.
  assert.equal(isCut(clusterAt(lockModel, 1_940_326), "n1", "n3"), false);
  assert.equal(isCut(clusterAt(lockModel, 1_940_327), "n1", "n3"), true);
  assert.equal(isCut(clusterAt(lockModel, 3_134_215), "n1", "n3"), true);
  assert.equal(isCut(clusterAt(lockModel, 3_134_216), "n1", "n3"), false);
  // 1.110765 s: n0 is cut off from everyone, both ways, until 2.405309 s.
  const isolated = clusterAt(lockModel, 2_000_000);
  for (const other of ["n1", "n2", "n3", "n4"]) {
    assert.equal(isCut(isolated, "n0", other), true);
    assert.equal(isCut(isolated, other, "n0"), true);
  }
  assert.equal(isolated.cut.length, 9); // those 8, plus n1 -> n3
  assert.deepEqual(clusterAt(lockModel, 2_405_309).cut, [["n1", "n3"]]);
  // Messages sent into a cut link are dropped for that reason.
  assert.ok(lockModel.messages.some((m) => m.reason === "Partition"));
});

test("raft-kv correct seed 1: roles and terms at the end match the last State events", () => {
  const view = clusterAt(raftModel, raft.at(-1).time);
  for (let node = 0; node < 5; node++) {
    const last = raft.findLast(({ event }) => event.type === "State" && event.node === node);
    assert.equal(view.nodes[node].status, "up");
    assert.equal(view.nodes[node].role, last.event.state.role);
    assert.equal(view.nodes[node].term, last.event.state.term);
  }
  // Read off the trace: n2 leads term 13, n1 is a candidate for term 15.
  assert.deepEqual(view.nodes.map((n) => `${n.role} ${n.term}`), [
    "follower 13", "candidate 15", "leader 13", "follower 13", "follower 13",
  ]);
});

test("markers: every fault event and the violation, in trace order", () => {
  const types = lockModel.markers.map((m) => m.type);
  assert.equal(types.at(-1), "Violation");
  assert.equal(types.filter((t) => t === "Partition").length, 3);
  assert.equal(types.filter((t) => t === "Heal").length, 3);
  for (const t of ["Crash", "Restart", "Pause", "Resume", "ClockSkew", "NetChanged"]) {
    assert.ok(types.includes(t), t);
  }
  assert.ok(!types.includes("Sent"));
});

test("indexAt finds the last entry at or before a time", () => {
  assert.equal(indexAt(lock, -1), -1);
  assert.equal(indexAt(lock, 0), lock.findLastIndex((e) => e.time === 0));
  assert.equal(indexAt(lock, 1e12), lock.length - 1);
});

// ----- linked panes: what an entry involves (R7.3) -----

import { involved } from "./static/model.js";

test("a message's send and arrival name each other, its nodes and its message", () => {
  for (const [entries, model] of [[lock, lockModel], [raft, raftModel]]) {
    let checked = 0;
    entries.forEach(({ event: ev }, i) => {
      if (ev.type !== "Delivered") return;
      const at = involved(model, i);
      const m = model.messages[at.message];
      // The arrival is this message's end, and its send is the one related entry.
      assert.equal(m.endIndex, i);
      assert.deepEqual(at.related, [m.sentIndex]);
      const sent = entries[m.sentIndex].event;
      assert.ok(sent.type === "Sent" || sent.type === "Invoke" || sent.type === "Duplicated");
      if (sent.type === "Sent") assert.deepEqual(sent.payload, ev.payload);
      // From the send's side it is the same message, pointing back. (An
      // Invoke is also a request: its Return is related too.)
      const back = involved(model, m.sentIndex);
      assert.equal(back.message, at.message);
      if (sent.type === "Invoke") assert.ok(back.related.includes(i));
      else assert.deepEqual(back.related, [i]);
      // Both ends' nodes are named, and the clients if one end is a client.
      const nodes = [ev.from, ev.to].filter((e) => "Node" in e).map((e) => e.Node);
      assert.deepEqual(at.nodes, [...new Set(nodes)].sort((a, b) => a - b));
      assert.equal(at.clients, [ev.from, ev.to].some((e) => "Client" in e));
      checked++;
    });
    assert.ok(checked > 100);
  }
});

test("a request's Invoke and Return name each other and the node it went to", () => {
  let checked = 0;
  raft.forEach(({ event: ev }, i) => {
    if (ev.type !== "Return") return;
    const at = involved(raftModel, i);
    const invoke = at.related.find((j) => raft[j].event.type === "Invoke");
    assert.deepEqual(raft[invoke].event.id, ev.id);
    assert.deepEqual(at.nodes, [raft[invoke].event.node]);
    assert.equal(at.clients, true);
    assert.ok(involved(raftModel, invoke).related.includes(i));
    checked++;
  });
  assert.ok(checked > 10);
});

test("a fault names its node or the nodes of the links it cuts", () => {
  // lock-service seed 11: n2 crashes at 1.953148 s.
  const crash = lock.findIndex(({ time, event }) => event.type === "Crash" && time === 1_953_148);
  assert.deepEqual(involved(lockModel, crash), { nodes: [2], clients: false, message: null, related: [] });
  const partition = raft.findIndex(({ event }) => event.type === "Partition");
  assert.notEqual(partition, -1);
  const ends = raft[partition].event.links.flat().filter((e) => "Node" in e).map((e) => e.Node);
  assert.ok(ends.length > 0);
  assert.deepEqual(involved(raftModel, partition).nodes, [...new Set(ends)].sort((a, b) => a - b));
  const violation = lock.length - 1;
  assert.deepEqual(involved(lockModel, violation), { nodes: [], clients: false, message: null, related: [] });
});
