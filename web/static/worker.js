// The Web Worker that owns the wasm module. Every call runs here, so a long
// hunt or shrink never freezes the page. The page stops a job by terminating
// this worker and starting a fresh one.
//
// Messages in:  { id, op: "list_apps" | "list_scenarios" | "run" | "shrink" | "edit_faults", args: [...] }
//               { id, op: "hunt", args: { app, variant, start, count, swarm } }
// `run` and `shrink` take [app, variant, source, swarm]; `edit_faults`
// takes [scenario, faults].
// Messages out: { id, progress: { checked, next } }   (hunt only)
//               { id, reply }   reply is the wrapper's JSON text, unparsed
//               { id, reply, fatal: true }   the call threw; replace the worker

import init, { list_apps, list_scenarios, run, shrink, hunt, edit_faults } from "./pkg/evocation_web.js";

// Seeds per wrapper call while hunting: small enough for frequent progress.
const CHUNK = 25;

const ready = init();
const simple = { list_apps, list_scenarios, run, shrink, edit_faults };

self.onmessage = async ({ data: { id, op, args } }) => {
  try {
    await ready;
    if (op === "hunt") {
      huntInChunks(id, args);
    } else {
      self.postMessage({ id, reply: simple[op](...args) });
    }
  } catch (e) {
    // The wrapper never throws: this is a failed load, a wasm trap (a panic
    // or out of memory) or a bug. Report it as the wrapper would, marked
    // fatal: after a trap the wasm instance must not be used again, so the
    // page replaces this worker.
    self.postMessage({ id, reply: JSON.stringify({ error: String(e) }), fatal: true });
  }
};

// Hunt `count` seeds from `start` (a decimal string), chunk by chunk, in order,
// so the first failure found is the lowest. Seeds stay strings throughout.
function huntInChunks(id, { app, variant, start, count, swarm }) {
  let next = start;
  let checked = 0;
  while (checked < count) {
    const n = Math.min(CHUNK, count - checked);
    const text = hunt(app, variant, next, n, swarm);
    const reply = JSON.parse(text);
    checked += n;
    // Done on an error, a failure, or after the very last seed there is.
    if (reply.error || reply.ok.found || reply.ok.next === null) {
      self.postMessage({ id, reply: text, checked });
      return;
    }
    next = reply.ok.next;
    self.postMessage({ id, progress: { checked, next } });
  }
  self.postMessage({ id, reply: JSON.stringify({ ok: { found: null, next } }), checked });
}
