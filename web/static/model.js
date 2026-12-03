// The cluster at any point of a trace, for the cluster view (design section 21).
//
// A pure module: no DOM, no clock, no randomness. The page and the tests
// (web/model.test.mjs) use it the same way:
//
//   const model = buildModel(entries, nodeCount); // once per run
//   const view = clusterAt(model, time);          // as often as needed
//
// `entries` are trace entries `{ time, event }`, from `run` in the browser or
// from `evocation run --trace` (one JSON object per line).

// Event types that a scenario's faults produce. They become timeline markers.
// (CrashLost and FsyncLied are consequences of faults, not faults: a lying
// disk can log hundreds of them.)
export const FAULTS = new Set([
  "Crash", "Restart", "Pause", "Resume", "Partition", "Heal", "ClockSkew",
  "NetChanged", "DiskWiped", "DiskSnapshot", "DiskRolledBack",
  "LyingDiskStart", "LyingDiskEnd", "SlowStart", "SlowEnd",
]);

// An endpoint as a short key for drawing: "n3" for node 3, "c" for any
// client. The view draws all clients as one point.
export function endpointKey(e) {
  return "Node" in e ? `n${e.Node}` : "c";
}

// A link as drawn, between endpoint keys ("n1>n3"). Cut links use it.
const drawnLink = (from, to) => `${endpointKey(from)}>${endpointKey(to)}`;

// The link a message travels on, between real endpoints: each client is its
// own endpoint here ("c0", "c1"), or requests from different clients to one
// node would be mixed up.
const linkOf = (from, to) => {
  const end = (e) => ("Node" in e ? `n${e.Node}` : `c${e.Client}`);
  return `${end(from)}>${end(to)}`;
};

// Everything about a run that does not depend on the cursor, worked out once.
//
// messages: every message, in send order:
//   { id, from, to, payload, sent, sentIndex, end, endIndex, dropped, reason }
//   `id` is its place in this list. `from` and `to` are endpoint keys. `end` and `endIndex` are the time and
//   entry of its arrival or drop, or null if the trace ends first.
// markers: [{ index, time, type, event }] for every fault and the violation.
// messageAt: entry index -> id of the message sent, duplicated, delivered or
//   dropped there.
// requests: "client/op" -> { invoke, ret }, the entry indices of a client
//   request and of its answer (ret null if it never returns).
//
// How sends and arrivals pair up. The trace does not name messages, so they
// are matched on each link (from, to), oldest first:
// - `Sent` adds a message. A client request has no `Sent`: its `Invoke` is
//   the send.
// - `Duplicated` comes right after its `Sent` and adds a second copy of it.
// - `Delivered` takes the oldest message on the link with the same payload.
// - `Dropped` has no payload in the trace.
//   - A random drop comes right after its `Sent` (the network lost it on the
//     way in), so it takes the newest message on the link.
//   - A partition or destination-down drop happens on arrival. Network delays
//     reorder messages, and messages held at a paused node are delivered on
//     Resume, so the oldest message on the link is not always the one lost.
//     The drop takes the oldest message whose payload has more copies in
//     flight than later deliveries on the link still need (see `needs`), or
//     the oldest if there is none.
// Each arrival takes exactly one message from its own link, so the number in
// flight on every link is always exact.
export function buildModel(entries, nodeCount) {
  const markers = [];
  entries.forEach(({ time, event: ev }, index) => {
    if (FAULTS.has(ev.type) || ev.type === "Violation") {
      markers.push({ index, time, type: ev.type, event: ev });
    }
  });

  const steps = networkSteps(entries, nodeCount);
  const groups = needs(steps);
  const messages = [];
  const messageAt = new Map();
  const queues = new Map(); // link -> [{ message, group }] in flight, oldest first

  const arrive = (q, at, time, index, reason = null) => {
    const [{ message, group }] = q.splice(at, 1);
    group.inFlight--;
    Object.assign(message, { end: time, endIndex: index, dropped: reason !== null, reason });
    messageAt.set(index, message.id);
  };

  for (const step of steps) {
    const { index, link } = step;
    const { time } = entries[index];
    if (!queues.has(link)) queues.set(link, []);
    const q = queues.get(link);
    const group = step.group;
    switch (step.kind) {
      case "send": {
        const message = {
          id: messages.length, from: endpointKey(step.from), to: endpointKey(step.to), payload: step.payload,
          sent: time, sentIndex: index, end: null, endIndex: null, dropped: false, reason: null,
        };
        messages.push(message);
        messageAt.set(index, message.id);
        q.push({ message, group });
        group.seen++;
        group.inFlight++;
        break;
      }
      case "deliver": {
        group.seen++;
        let at = q.findIndex((m) => m.group === group);
        if (at === -1 && q.length > 0) at = 0; // never expected; keeps the counts exact
        if (at !== -1) arrive(q, at, time, index);
        break;
      }
      case "drop": {
        if (q.length === 0) break;
        let at = q.length - 1; // a random drop: the message just sent
        if (step.reason !== "Random") {
          at = q.findIndex((m) => m.group.inFlight > need(m.group));
          if (at === -1) at = 0;
        }
        arrive(q, at, time, index, step.reason);
        break;
      }
    }
  }

  const requests = new Map();
  entries.forEach(({ event: ev }, index) => {
    if (ev.type !== "Invoke" && ev.type !== "Return") return;
    const key = `${ev.id.client}/${ev.id.op}`;
    if (!requests.has(key)) requests.set(key, { invoke: null, ret: null });
    requests.get(key)[ev.type === "Invoke" ? "invoke" : "ret"] = index;
  });

  return { entries, nodeCount, messages, markers, messageAt, requests };
}

// What the entry at `index` is about, for the linked panes (R7.3):
//   nodes:   ids of the nodes it names, ascending
//   clients: whether it names a client
//   message: id of its message (see buildModel), or null
//   related: other entries about the same message (its send and its
//            arrival or drop) or request (its Invoke and Return), ascending
export function involved(model, index) {
  const ev = model.entries[index].event;
  const nodes = new Set();
  let clients = false;
  const related = new Set();
  const add = (e) => {
    if ("Node" in e) nodes.add(e.Node);
    else clients = true;
  };

  if (typeof ev.node === "number") nodes.add(ev.node);
  if (ev.from) add(ev.from);
  if (ev.to) add(ev.to);
  for (const [a, b] of ev.links ?? []) {
    add(a);
    add(b);
  }

  const message = model.messageAt.get(index) ?? null;
  if (message !== null) {
    const m = model.messages[message];
    related.add(m.sentIndex);
    if (m.endIndex !== null) related.add(m.endIndex);
  }
  if (ev.type === "Invoke" || ev.type === "Return") {
    clients = true;
    const { invoke, ret } = model.requests.get(`${ev.id.client}/${ev.id.op}`);
    related.add(invoke);
    if (ret !== null) related.add(ret);
    // A Return does not name the node; its request's Invoke does.
    if (invoke !== null) nodes.add(model.entries[invoke].event.node);
  }
  related.delete(index);
  related.delete(null);
  const ascending = (set) => [...set].sort((a, b) => a - b);
  // (A request to a node that does not exist names no node that is drawn.)
  return { nodes: ascending(nodes).filter((n) => n < model.nodeCount), clients, message, related: ascending(related) };
}

// The trace's network events, one step each, in order:
//   { index, kind: "send" | "deliver" | "drop", link, key, from, to, payload, reason }
// `key` is the payload as JSON, computed once per entry. A Duplicated step
// copies the payload of the latest send on its link (the Sent just before it).
function networkSteps(entries, nodeCount) {
  const steps = [];
  const latest = new Map(); // link -> { payload, key } of its latest send
  entries.forEach(({ event: ev }, index) => {
    switch (ev.type) {
      case "Sent":
      case "Invoke": {
        // A request to a node that does not exist is never sent (sim.rs).
        if (ev.type === "Invoke" && ev.node >= nodeCount) return;
        const from = ev.type === "Sent" ? ev.from : { Client: ev.id.client };
        const to = ev.type === "Sent" ? ev.to : { Node: ev.node };
        const payload = ev.type === "Sent" ? ev.payload : ev.request;
        const link = linkOf(from, to);
        const key = JSON.stringify(payload);
        latest.set(link, { payload, key });
        steps.push({ index, kind: "send", link, key, from, to, payload });
        break;
      }
      case "Duplicated": {
        const link = linkOf(ev.from, ev.to);
        const original = latest.get(link);
        if (original) steps.push({ index, kind: "send", link, from: ev.from, to: ev.to, ...original });
        break;
      }
      case "Delivered":
        steps.push({ index, kind: "deliver", link: linkOf(ev.from, ev.to), key: JSON.stringify(ev.payload) });
        break;
      case "Dropped":
        steps.push({ index, kind: "drop", link: linkOf(ev.from, ev.to), reason: ev.reason });
        break;
    }
  });
  return steps;
}

// How many copies of each payload on each link the rest of the trace needs.
//
// One group per (link, payload): its sends and deliveries in trace order.
// After the group's first k of them, `balance[k]` is deliveries minus sends.
// Later deliveries need as many copies in flight as the highest the balance
// still climbs from where it is: need = max over later k of
// balance[k] - balance[seen], at least 0. `highest[k]` is the highest
// balance from k on, so each lookup is O(1). Sets `step.group` on each send
// and delivery and returns the groups.
function needs(steps) {
  const groups = new Map(); // link + payload -> group
  for (const step of steps) {
    if (step.kind === "drop") continue;
    const id = `${step.link} ${step.key}`;
    if (!groups.has(id)) groups.set(id, { balance: [0], highest: null, seen: 0, inFlight: 0 });
    const group = groups.get(id);
    const { balance } = group;
    balance.push(balance[balance.length - 1] + (step.kind === "deliver" ? 1 : -1));
    step.group = group;
  }
  for (const group of groups.values()) {
    const { balance } = group;
    group.highest = new Array(balance.length);
    let high = -Infinity;
    for (let k = balance.length - 1; k >= 0; k--) {
      high = Math.max(high, balance[k]);
      group.highest[k] = high;
    }
  }
  return groups;
}

// Copies of a group's payload that later deliveries on its link still need.
function need(group) {
  const { balance, highest, seen } = group;
  if (seen + 1 >= balance.length) return 0;
  return Math.max(0, highest[seen + 1] - balance[seen]);
}

// The index of the last entry at or before `time`, or -1 if there is none.
// Entries are in time order, so this is a binary search.
export function indexAt(entries, time) {
  let lo = 0;
  let hi = entries.length; // answer is in [lo - 1, hi - 1]
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (entries[mid].time <= time) lo = mid + 1;
    else hi = mid;
  }
  return lo - 1;
}

// The cluster once entries 0..=index have happened, at virtual time `time`
// (microseconds). `index` defaults to the last entry at or before `time`; the
// page passes it explicitly when the cursor is on one of several entries with
// the same time. `flash` is how long (microseconds) a dropped message stays
// in `drops` after its drop.
//
// Returns:
//   nodes:    [{ id, status, role, term, state }], status "up", "crashed" or
//             "paused"; role, term and state come from the node's latest
//             State event since it last started (null before the first one)
//   cut:      [[from, to]] endpoint keys of the links cut right now
//   inFlight: messages sent but not yet arrived or dropped, each with
//             `progress`, the elapsed fraction of its trip (0 to 1)
//   drops:    dropped messages whose drop is at most `flash` before `time`
export function clusterAt(model, time, index = indexAt(model.entries, time), flash = 0) {
  const { entries, nodeCount, messages } = model;
  const nodes = Array.from({ length: nodeCount }, (_, id) => ({
    id, status: "up", role: null, term: null, state: null,
  }));
  const cuts = new Map(); // link key -> how many partitions cut it

  const forget = (node) => Object.assign(node, { role: null, term: null, state: null });
  for (let i = 0; i <= index; i++) {
    const ev = entries[i].event;
    const node = nodes[ev.node];
    switch (ev.type) {
      case "Start":
      case "Restart":
        node.status = "up";
        forget(node);
        break;
      case "Crash":
        node.status = "crashed";
        forget(node);
        break;
      case "Pause": node.status = "paused"; break;
      case "Resume": node.status = "up"; break;
      case "State":
        node.state = ev.state;
        node.role = ev.state?.role ?? null;
        node.term = ev.state?.term ?? null;
        break;
      // Partitions can overlap: a link is cut until every partition that cut
      // it has healed (net.rs counts them the same way).
      case "Partition":
        for (const [a, b] of ev.links) {
          const key = drawnLink(a, b);
          cuts.set(key, (cuts.get(key) ?? 0) + 1);
        }
        break;
      case "Heal":
        for (const [a, b] of ev.links) {
          const key = drawnLink(a, b);
          if ((cuts.get(key) ?? 0) <= 1) cuts.delete(key);
          else cuts.set(key, cuts.get(key) - 1);
        }
        break;
    }
  }

  const inFlight = [];
  const drops = [];
  for (const m of messages) {
    if (m.sentIndex > index) break; // send order: no later message is sent yet
    if (m.endIndex === null || m.endIndex > index) {
      inFlight.push({ ...m, progress: progress(m, time) });
    } else if (m.dropped && time - m.end <= flash) {
      drops.push(m);
    }
  }
  const cut = [...cuts.keys()].map((key) => key.split(">"));
  return { time, index, nodes, cut, inFlight, drops };
}

// How far along its trip a message is at `time`: 0 at the send, 1 at the
// arrival. A message with no arrival in the trace stays at 0.
function progress(m, time) {
  if (m.end === null || m.end <= m.sent) return 0;
  return Math.min(1, Math.max(0, (time - m.sent) / (m.end - m.sent)));
}
