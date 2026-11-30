// The playground page. It never touches the wasm module itself: every call
// goes to worker.js, so the page stays responsive during a hunt or a shrink.
//
// Two rules from the design (section 16):
// - A scenario is an opaque string. It is only ever passed back to the worker
//   as received, never parsed and re-serialized (that would round u64 seeds).
// - All text is set with textContent, never innerHTML.

const $ = (id) => document.getElementById(id);

// ----- talking to the worker -----

let worker;
let nextId = 0;
const pending = new Map(); // id -> { resolve, reject, onProgress }

function startWorker() {
  worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
  worker.onmessage = ({ data }) => {
    const job = pending.get(data.id);
    if (!job) return;
    if (data.progress) return job.onProgress?.(data.progress);
    pending.delete(data.id);
    const reply = JSON.parse(data.reply);
    if ("error" in reply) job.reject(new Error(reply.error));
    else job.resolve(reply.ok);
  };
  worker.onerror = (e) => {
    e.preventDefault();
    failAll(new Error(`the worker failed: ${e.message || "could not load"}`));
  };
}

// Rejection reason for jobs cut short by Stop: not an error to show.
class Stopped extends Error {}

function failAll(error) {
  for (const job of pending.values()) job.reject(error);
  pending.clear();
}

// Call a wrapper function in the worker; resolves with the `ok` value.
function call(op, args, onProgress) {
  return new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject, onProgress });
    worker.postMessage({ id, op, args });
  });
}

// Stop whatever runs: a worker cannot be interrupted, so replace it.
function stopWorker() {
  worker.terminate();
  failAll(new Stopped("stopped"));
  startWorker();
}

// ----- small DOM helpers (text only) -----

// el("li", "class", child, ...): strings become text nodes.
function el(tag, className, ...children) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  for (const child of children) {
    node.append(typeof child === "string" ? document.createTextNode(child) : child);
  }
  return node;
}

function setText(id, text) {
  $(id).textContent = text;
}

function showError(error) {
  const box = $("error");
  box.hidden = !error;
  box.textContent = error ? String(error.message ?? error) : "";
}

// ----- formatting -----

// Virtual time in seconds, to the microsecond, like the CLI.
function seconds(us) {
  if (typeof us === "string") return `${us} us`; // too big for a number: shown exactly
  const s = Math.floor(us / 1e6);
  return `${s}.${String(us % 1e6).padStart(6, "0")} s`;
}

function endpoint(e) {
  if (e && "Node" in e) return `n${e.Node}`;
  if (e && "Client" in e) return `c${e.Client}`;
  return JSON.stringify(e);
}

// A JSON value on one line, for payloads and timers.
const compact = (v) => JSON.stringify(v);

function describeOutcome(o) {
  switch (o.kind) {
    case "completed": return "completed, no invariant violated";
    case "event_limit": return "hit the event limit (a livelock?), counted as a failure";
    case "violation":
      return `violation of ${o.invariant} at ${seconds(o.time)} (trace entry ${o.event_index}): ${o.message}`;
    default: return compact(o);
  }
}

// Field names that hold a duration in microseconds.
const DURATIONS = new Set(["duration", "down_for", "after"]);

// A fault entry `{at, fault: {Kind: {...}}}` as one line.
function describeFault({ at, fault }) {
  const [kind, fields] = Object.entries(fault)[0];
  const parts = Object.entries(fields).map(([k, v]) =>
    `${k} ${DURATIONS.has(k) ? seconds(v) : compact(v)}`);
  return `at ${seconds(at)}: ${kind} ${parts.join(", ")}`;
}

// The node an entry is about (for the state "changed" mark), if any.
function entryNode(ev) {
  if ("node" in ev && typeof ev.node === "number") return ev.node;
  if (ev.type === "Delivered" && ev.to && "Node" in ev.to) return ev.to.Node;
  return null;
}

// One trace event as a line of text.
function describeEvent(ev) {
  const n = `n${ev.node}`;
  switch (ev.type) {
    case "Start": return `${n} starts`;
    case "Sent": return `${endpoint(ev.from)} -> ${endpoint(ev.to)} sent ${compact(ev.payload)}`;
    case "Delivered": return `${endpoint(ev.from)} -> ${endpoint(ev.to)} delivered ${compact(ev.payload)}`;
    case "Dropped": return `${endpoint(ev.from)} -> ${endpoint(ev.to)} dropped (${ev.reason})`;
    case "Duplicated": return `${endpoint(ev.from)} -> ${endpoint(ev.to)} duplicated`;
    case "Invoke": return `client op ${ev.id.op} -> n${ev.node}: ${compact(ev.request)}`;
    case "Return": return `client op ${ev.id.op} returns ${compact(ev.response)}`;
    case "TimerSet": return `${n} sets timer ${ev.id} for ${seconds(ev.after)}: ${compact(ev.timer)}`;
    case "TimerCancelled": return `${n} cancels timer ${ev.id}`;
    case "TimerFired": return `${n} timer ${ev.id} fires`;
    case "Crash": return `${n} CRASHES`;
    case "CrashLost": return `${n} loses ${ev.lost} unsynced disk ops (kept ${ev.kept})`;
    case "DiskWiped": return `${n} DISK WIPED`;
    case "DiskSnapshot": return `${n} disk snapshot taken`;
    case "DiskRolledBack": return `${n} DISK ROLLED BACK to its snapshot`;
    case "Restart": return `${n} restarts`;
    case "Pause": return `${n} is PAUSED`;
    case "Resume": return `${n} resumes`;
    case "Partition": return `partition: ${ev.links.length} links cut`;
    case "Heal": return `heal: ${ev.links.length} links restored`;
    case "ClockSkew": return `${n} clock jumps ${ev.jump_us} us, rate ${ev.rate_ppm} ppm`;
    case "NetChanged": return `network now ${compact(ev.config)}`;
    case "DiskChange": return `${n} disk ${ev.op} ${ev.key} (${ev.len} bytes)`;
    case "Fsync": return `${n} fsync`;
    case "FsyncLied": return `${n} fsync LIED: ${ev.unsaved} disk ops still unsaved`;
    case "LyingDiskStart": return `${n} disk starts LYING (fsync saves nothing)`;
    case "LyingDiskEnd": return `${n} disk is honest again`;
    case "SlowStart": return `${n} turns SLOW: its messages take ${ev.factor}x as long`;
    case "SlowEnd": return ev.factor > 1
      ? `${n} slow window ends; still ${ev.factor}x slow`
      : `${n} is back to normal speed`;
    case "Note": return `${n} note: ${ev.text}`;
    case "State": return `${n} state ${compact(ev.state)}`;
    case "Violation": return `VIOLATION of ${ev.invariant}: ${ev.message}`;
    default: return compact(ev);
  }
}

const NETWORK = new Set(["Sent", "Delivered", "Dropped", "Duplicated"]);

// ----- app and variant -----

let apps = [];

function currentApp() {
  return apps.find((a) => a.name === $("app").value);
}

function fillSelect(select, values) {
  select.replaceChildren(...values.map((v) => el("option", null, v)));
}

function chooseApp() {
  const app = currentApp();
  fillSelect($("variant"), app.variants);
  setText("app-description", app.description);
  clearResults();
}

// ----- scenario gallery -----

// From list_scenarios: [{app, variant, name, title, path, comment, scenario}].
// `scenario` is an opaque string, passed to `run` exactly as received.
let scenarios = [];

// The story on show: { item, run } where `run` is the run it belongs to.
// Its steps only move the timeline while that run is the one shown.
let story = null;

function fillScenarios() {
  const choose = el("option", null, "Choose a scenario...");
  choose.value = "";
  const options = scenarios.map((s, i) => {
    const option = el("option", null, `${s.name} (${s.app}, ${s.variant})`);
    option.value = String(i);
    return option;
  });
  $("scenario").replaceChildren(choose, ...options);
}

function clearStory() {
  story = null;
  $("story-panel").hidden = true;
  $("scenario").value = "";
}

// "2.161 s: ..." -> 2161000 (microseconds); null if the line has no time.
function stepTime(line) {
  const m = /^(\d+)\.(\d{3}) s: /.exec(line);
  return m ? Number(m[1]) * 1e6 + Number(m[2]) * 1e3 : null;
}

async function doScenario() {
  const index = $("scenario").value;
  if (index === "") return clearStory();
  const item = scenarios[Number(index)];
  // Set the app and variant the scenario is for, as if picked by hand.
  $("app").value = item.app;
  chooseApp();
  $("variant").value = item.variant;
  $("scenario").value = index; // chooseApp cleared it

  const cli = `evocation replay --app ${item.app} --variant ${item.variant} --file ${item.path}`;
  const [title, expected, ...steps] = item.comment;
  setText("story-title", title);
  setText("story-expected", expected ?? "");
  setText("story-cli", cli);
  $("story").replaceChildren(...steps.map((line) => {
    const time = stepTime(line);
    if (time === null) return el("li", null, line);
    const button = el("button", null, line);
    button.type = "button";
    button.addEventListener("click", () => showStep(button, time));
    return el("li", null, button);
  }));
  $("story-panel").hidden = false;

  await runSource(item, item.scenario, `scenario ${item.name}`, cli, true);
  story = { item, run };
}

// Select the first trace entry at or after `time` and bring it into view.
function showStep(button, time) {
  if (!story || story.run !== run) return;
  const at = run.entries.findIndex((e) => e.time >= time);
  select(at === -1 ? run.entries.length - 1 : at);
  for (const li of $("story").children) li.classList.remove("current");
  button.parentElement.classList.add("current");
  $("timeline").scrollIntoView({ block: "nearest", behavior: "smooth" });
}

function target() {
  return { app: $("app").value, variant: $("variant").value };
}

function clearResults() {
  clearStory();
  $("shrink-panel").hidden = true;
  $("run-panel").hidden = true;
  setText("hunt-status", "Checks seeds in order and stops at the lowest failing one.");
  setText("seed-status", "");
  showError(null);
  clearShrink();
}

// ----- busy state: one job at a time -----

const ACTIONS = ["hunt", "run", "shrink", "replay-shrunk", "app", "variant", "scenario"];

function setBusy(busy) {
  for (const id of ACTIONS) $(id).disabled = busy;
  $("stop").disabled = !busy;
}

// Status lines that show work in progress ("running seed 5..."). A failed or
// stopped job must not leave them behind.
const inProgress = new Set();

// Set a status line; `ongoing` marks it as work in progress.
function status(id, text, ongoing = false) {
  setText(id, text);
  if (ongoing) inProgress.add(id);
  else inProgress.delete(id);
}

// Run one job with the buttons locked. `line` is the job's own status line:
// it counts as in progress until the job gives it a final text. On failure
// the error box shows the message, and every line still in progress says the
// job failed or was stopped (a hunt keeps its result if only the run of the
// found seed fails).
async function job(work, line) {
  setBusy(true);
  showError(null);
  inProgress.add(line);
  try {
    await work();
  } catch (e) {
    const stopped = e instanceof Stopped;
    if (!stopped) showError(e);
    for (const id of inProgress) {
      setText(id, stopped ? "stopped" : `failed: ${e.message ?? e}`);
    }
  } finally {
    inProgress.clear();
    setBusy(false);
  }
}

// ----- hunt -----

async function doHunt() {
  const { app, variant } = target();
  const start = $("hunt-start").value.trim();
  const count = Number($("hunt-count").value.trim());
  if (!Number.isSafeInteger(count) || count < 1 || count > 1_000_000) {
    throw new Error("Seeds must be a whole number from 1 to 1000000");
  }
  clearShrink(); // a new hunt makes any earlier shrink result stale
  status("hunt-status", `hunting ${app} (${variant}) from seed ${start}...`, true);
  const began = performance.now();
  const result = await call("hunt", { app, variant, start, count }, ({ checked, next }) => {
    status("hunt-status", `checked ${checked} of ${count} seeds (next: ${next})...`, true);
  });
  const took = ((performance.now() - began) / 1000).toFixed(1);
  if (!result.found) {
    status("hunt-status", `no failure in ${count} seeds from ${start} (${took} s)`);
    return;
  }
  const { seed, outcome } = result.found;
  status("hunt-status", `lowest failing seed: ${seed} (${took} s). ${describeOutcome(outcome)}`);
  $("seed").value = seed;
  await runSource({ app, variant }, seed, `seed ${seed}`,
    `evocation run --app ${app} --variant ${variant} --seed ${seed}`);
}

// ----- run -----

let run = null; // { entries, outcome, summary, index }

async function doRun() {
  const { app, variant } = target();
  const seed = $("seed").value.trim();
  // The shrink panel belongs to one seed; running another one hides it.
  if (shrunk && shrunk.seed !== seed) clearShrink();
  await runSource({ app, variant }, seed, `seed ${seed}`,
    `evocation run --app ${app} --variant ${variant} --seed ${seed}`);
}

// Run `source`, a seed string or a scenario string (both go to the worker as
// is), for an explicit app and variant, and show it in the timeline. Any
// other run than a gallery scenario's takes the story off the page.
async function runSource({ app, variant }, source, label, cli, fromGallery = false) {
  if (!fromGallery) clearStory();
  status("seed-status", `running ${label}...`, true);
  const result = await call("run", [app, variant, source]);
  status("seed-status", "");
  run = { ...result, index: 0 };
  const violation = result.outcome.kind === "violation";
  setText("run-title", `${app} (${variant}), ${label}: ${result.summary.nodes} nodes, ` +
    `${result.summary.faults.length} faults, deadline ${seconds(result.summary.deadline)}`);
  setText("run-outcome", describeOutcome(result.outcome));
  $("run-outcome").className = violation ? "violation-text" : "";
  setText("run-hash", result.trace_hash);
  setText("run-count", String(result.entries.length));
  setText("run-cli", cli);
  $("to-violation").disabled = !violation;
  $("slider").max = String(Math.max(0, result.entries.length - 1));
  $("run-panel").hidden = false;
  // Land on the failure: that is what there is to see.
  select(violation ? result.outcome.event_index : 0);
}

// ----- shrink -----

// The last shrink result: { app, variant, seed, scenario }. It keeps its own
// app, variant and seed, so its labels and replay never depend on what the
// inputs show now. `scenario` is an opaque string.
let shrunk = null;

function clearShrink() {
  shrunk = null;
  $("shrink-panel").hidden = true;
  const link = $("download-shrunk");
  if (link.href.startsWith("blob:")) URL.revokeObjectURL(link.href);
  link.removeAttribute("href");
}

async function doShrink() {
  const { app, variant } = target();
  const seed = $("seed").value.trim();
  clearShrink(); // never leave an older result up, even if this one fails
  status("seed-status", `shrinking seed ${seed}...`, true);
  const began = performance.now();
  const result = await call("shrink", [app, variant, seed]);
  const took = ((performance.now() - began) / 1000).toFixed(1);
  status("seed-status", "");
  shrunk = { app, variant, seed, scenario: result.scenario };

  const { before, after } = result;
  setText("shrink-summary", `seed ${seed} shrunk in ${took} s: ` +
    `faults ${before.faults.length} -> ${after.faults.length}, ` +
    `deadline ${seconds(before.deadline)} -> ${seconds(after.deadline)}. ` +
    `Still fails: ${describeOutcome(result.outcome_after)}`);
  setText("faults-before-title", `Faults before (${before.faults.length})`);
  setText("faults-after-title", `Faults after (${after.faults.length})`);
  const list = (faults) => faults.map((f) => el("li", null, describeFault(f)));
  $("faults-before").replaceChildren(...list(before.faults));
  $("faults-after").replaceChildren(...list(after.faults));

  // The download is the exact string from Rust, so the CLI can replay it.
  const link = $("download-shrunk");
  link.href = URL.createObjectURL(new Blob([shrunk.scenario + "\n"], { type: "application/json" }));
  setText("shrink-cli", `evocation shrink --app ${app} --variant ${variant} --seed ${seed}`);
  $("shrink-panel").hidden = false;
}

async function doReplayShrunk() {
  if (!shrunk) return;
  const { app, variant, seed, scenario } = shrunk;
  await runSource({ app, variant }, scenario, `shrunk scenario of seed ${seed}`,
    `evocation replay --app ${app} --variant ${variant} --file min.json`);
}

// ----- timeline -----

// How many entries to show on each side of the selected one.
const WINDOW = 40;
const RECENT_MESSAGES = 25;

function select(index) {
  if (!run) return;
  const last = run.entries.length - 1;
  run.index = Math.max(0, Math.min(last, index));
  renderTimeline();
}

function entryRow(i, entry, extraClass) {
  const row = el("li", extraClass,
    el("span", "index", `#${i}`),
    el("span", "time", seconds(entry.time)),
    describeEvent(entry.event));
  if (entry.event.type === "Violation") row.classList.add("violation");
  row.addEventListener("click", () => select(i));
  return row;
}

function renderTimeline() {
  const { entries, index } = run;
  const entry = entries[index];
  $("slider").value = String(index);
  $("jump").value = String(index);
  setText("position", `entry ${index} of ${entries.length - 1}, time ${seconds(entry.time)}`);

  // A window of the event list around the selected entry.
  const from = Math.max(0, index - WINDOW);
  const to = Math.min(entries.length, index + WINDOW + 1);
  const rows = [];
  let current;
  for (let i = from; i < to; i++) {
    const row = entryRow(i, entries[i], i === index ? "current" : "");
    if (i === index) current = row;
    rows.push(row);
  }
  const list = $("timeline");
  list.replaceChildren(...rows);
  // Centre the selected row by scrolling the list only, never the page.
  // (The list is `position: relative`, so offsetTop is measured from it.)
  list.scrollTop = current.offsetTop - (list.clientHeight - current.offsetHeight) / 2;

  renderNodes();
  renderMessages();
}

// Rebuild every node from the trace up to the selected entry: the latest
// State event, nothing after a Crash, and whether it is paused.
function renderNodes() {
  const { entries, index, summary } = run;
  const nodes = Array.from({ length: summary.nodes }, () => ({ state: null, down: false, paused: false }));
  for (let i = 0; i <= index; i++) {
    const ev = entries[i].event;
    const node = nodes[ev.node];
    switch (ev.type) {
      case "State": node.state = ev.state; break;
      case "Crash": Object.assign(node, { state: null, down: true, paused: false }); break;
      case "Restart": node.down = false; break;
      case "Pause": node.paused = true; break;
      case "Resume": node.paused = false; break;
    }
  }
  const touched = entryNode(entries[index].event);
  $("nodes").replaceChildren(...nodes.map((node, id) => nodeCard(id, node, id === touched)));
}

function nodeCard(id, { state, down, paused }, changed) {
  const role = state?.role ? ` ${state.role}` : "";
  const title = el("div", "name", `n${id}${role}`);
  if (down) title.append(el("span", "flag", "down"));
  if (paused) title.append(el("span", "flag", "paused"));
  const card = el("div", `node${down ? " down" : ""}${changed ? " changed" : ""}`, title);
  if (state && typeof state === "object") {
    const fields = el("dl");
    for (const [key, value] of Object.entries(state)) {
      if (key === "role") continue;
      fields.append(el("dt", null, key), el("dd", null, compact(value)));
    }
    card.append(fields);
  } else if (state !== null) {
    card.append(el("div", null, compact(state)));
  } else if (!down) {
    card.append(el("div", "muted", "no state yet"));
  }
  return card;
}

// The most recent network events up to the selected entry, newest first.
function renderMessages() {
  const { entries, index } = run;
  const rows = [];
  for (let i = index; i >= 0 && rows.length < RECENT_MESSAGES; i--) {
    if (NETWORK.has(entries[i].event.type)) {
      rows.push(entryRow(i, entries[i], i === index ? "current" : ""));
    }
  }
  if (rows.length === 0) rows.push(el("li", "muted", "no messages yet"));
  $("messages").replaceChildren(...rows);
}

// ----- wiring -----

function wire() {
  $("app").addEventListener("change", chooseApp);
  $("variant").addEventListener("change", clearResults);
  $("scenario").addEventListener("change", () => job(doScenario, "seed-status"));
  $("hunt").addEventListener("click", () => job(doHunt, "hunt-status"));
  $("run").addEventListener("click", () => job(doRun, "seed-status"));
  $("shrink").addEventListener("click", () => job(doShrink, "seed-status"));
  $("replay-shrunk").addEventListener("click", () => job(doReplayShrunk, "seed-status"));
  // The running job's status lines then say "stopped" (see `job`).
  $("stop").addEventListener("click", stopWorker);

  $("first").addEventListener("click", () => select(0));
  $("prev").addEventListener("click", () => select(run.index - 1));
  $("next").addEventListener("click", () => select(run.index + 1));
  $("last").addEventListener("click", () => select(run.entries.length - 1));
  $("to-violation").addEventListener("click", () => {
    if (run?.outcome.kind === "violation") select(run.outcome.event_index);
  });
  $("slider").addEventListener("input", (e) => select(Number(e.target.value)));
  // A whole number jumps there (clamped to the trace); anything else is
  // undone, so the box always shows the selected entry.
  $("jump").addEventListener("change", (e) => {
    const text = e.target.value.trim();
    if (run && /^[0-9]+$/.test(text)) select(Number(text));
    else if (run) e.target.value = String(run.index);
  });
  // Arrow keys step through the timeline, except while typing.
  document.addEventListener("keydown", (e) => {
    if (!run || $("run-panel").hidden || e.target.matches("input, select, textarea")) return;
    if (e.key === "ArrowLeft") select(run.index - 1);
    else if (e.key === "ArrowRight") select(run.index + 1);
    else return;
    e.preventDefault();
  });
}

async function main() {
  startWorker();
  wire();
  setBusy(true);
  try {
    apps = await call("list_apps", []);
    scenarios = await call("list_scenarios", []);
    fillSelect($("app"), apps.map((a) => a.name));
    fillScenarios();
    chooseApp();
  } catch (e) {
    showError(e);
    return;
  } finally {
    setBusy(false);
  }
}

main();
