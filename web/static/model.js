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

// An endpoint as a short key: "n3" for node 3, "c" for any client. The view
// draws all clients as one point, so they count as one endpoint here too.
export function endpointKey(e) {
  return "Node" in e ? `n${e.Node}` : "c";
}

const linkKey = (from, to) => `${endpointKey(from)}>${endpointKey(to)}`;

// Everything about a run that does not depend on the cursor, worked out once.
//
// messages: every message, in send order:
//   { from, to, payload, sent, sentIndex, end, endIndex, dropped, reason }
//   `from` and `to` are endpoint keys. `end` and `endIndex` are the time and
//   entry of its arrival or drop, or null if the trace ends first.
// markers: [{ index, time, type, event }] for every fault and the violation.
//
// How sends and arrivals pair up. The trace does not name messages, so they
// are matched first in, first out on each link (from, to):
// - `Sent` adds a message. A client request has no `Sent`: its `Invoke` is
//   the send.
// - `Duplicated` comes right after its `Sent` and adds a second copy of it.
// - `Delivered` takes the oldest message on the link with the same payload.
// - `Dropped` has no payload in the trace. A random drop comes right after its
//   `Sent` (the network lost it on the way in), so it takes the newest message
//   on the link. Any other drop (partition, destination down) happens on
//   arrival and takes the oldest message on the link.
// Each arrival takes exactly one message from its own link, so the number in
// flight on every link is always exact; only which of several look-alike
// messages arrived can be a guess.
export function buildModel(entries, nodeCount) {
  const messages = [];
  const markers = [];
  const queues = new Map(); // link key -> messages in flight, oldest first

  const queue = (key) => {
    if (!queues.has(key)) queues.set(key, []);
    return queues.get(key);
  };
  const send = (from, to, payload, time, index) => {
    const message = {
      from: endpointKey(from), to: endpointKey(to), payload,
      sent: time, sentIndex: index, end: null, endIndex: null, dropped: false, reason: null,
    };
    messages.push(message);
    queue(linkKey(from, to)).push(message);
  };
  const arrive = (message, time, index, reason = null) => {
    Object.assign(message, { end: time, endIndex: index, dropped: reason !== null, reason });
  };

  entries.forEach(({ time, event: ev }, index) => {
    if (FAULTS.has(ev.type) || ev.type === "Violation") {
      markers.push({ index, time, type: ev.type, event: ev });
    }
    switch (ev.type) {
      case "Sent":
        send(ev.from, ev.to, ev.payload, time, index);
        break;
      case "Invoke":
        // A request to a node that does not exist is never sent (sim.rs).
        if (ev.node < nodeCount) send({ Client: ev.id.client }, { Node: ev.node }, ev.request, time, index);
        break;
      case "Duplicated": {
        const q = queue(linkKey(ev.from, ev.to));
        const original = q[q.length - 1];
        if (original) send(ev.from, ev.to, original.payload, time, index);
        break;
      }
      case "Delivered": {
        const q = queue(linkKey(ev.from, ev.to));
        const payload = JSON.stringify(ev.payload);
        let at = q.findIndex((m) => JSON.stringify(m.payload) === payload);
        if (at === -1 && q.length > 0) at = 0; // never expected; keeps the counts exact
        if (at !== -1) arrive(q.splice(at, 1)[0], time, index);
        break;
      }
      case "Dropped": {
        const q = queue(linkKey(ev.from, ev.to));
        const message = ev.reason === "Random" ? q.pop() : q.shift();
        if (message) arrive(message, time, index, ev.reason);
        break;
      }
    }
  });

  return { entries, nodeCount, messages, markers };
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
          const key = linkKey(a, b);
          cuts.set(key, (cuts.get(key) ?? 0) + 1);
        }
        break;
      case "Heal":
        for (const [a, b] of ev.links) {
          const key = linkKey(a, b);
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
