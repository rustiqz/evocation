// The playground page. It never touches the wasm module itself: every call
// goes to worker.js, so the page stays responsive during a hunt or a shrink.
//
// Two rules from the design (section 16):
// - A scenario is an opaque string. It is only ever passed back to the worker
//   as received, never parsed and re-serialized (that would round u64 seeds).
// - All text is set with textContent, never innerHTML.

import { age, loadFarm, recentFinds } from "./farm.js";
import { buildModel, clusterAt, indexAt } from "./model.js";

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

  await runSource(item, item.scenario, `scenario ${item.name}`, cli, { fromGallery: true });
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

// What the inputs ask for. `swarm` applies to seeds: a seed with it is a
// different scenario than without (design 15).
function target() {
  return { app: $("app").value, variant: $("variant").value, swarm: $("swarm").checked };
}

// A seed's label and the CLI arguments that rebuild its scenario.
const seedLabel = (seed, swarm) => `seed ${seed}${swarm ? ", swarm" : ""}`;
const seedArgs = (app, variant, seed, swarm) =>
  `--app ${app} --variant ${variant} --seed ${seed}${swarm ? " --swarm" : ""}`;

function clearResults() {
  pause();
  clearStory();
  $("shrink-panel").hidden = true;
  $("run-panel").hidden = true;
  setText("hunt-status", "Checks seeds in order and stops at the lowest failing one.");
  setText("seed-status", "");
  showError(null);
  clearShrink();
}

// ----- busy state: one job at a time -----

const ACTIONS = ["hunt", "run", "shrink", "replay-shrunk", "app", "variant", "scenario", "swarm"];

function setBusy(busy) {
  for (const id of ACTIONS) $(id).disabled = busy;
  for (const button of $("farm-finds").querySelectorAll("button")) button.disabled = busy;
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
  const { app, variant, swarm } = target();
  const start = $("hunt-start").value.trim();
  const count = Number($("hunt-count").value.trim());
  if (!Number.isSafeInteger(count) || count < 1 || count > 1_000_000) {
    throw new Error("Seeds must be a whole number from 1 to 1000000");
  }
  clearShrink(); // a new hunt makes any earlier shrink result stale
  const mode = swarm ? ", swarm" : "";
  status("hunt-status", `hunting ${app} (${variant}${mode}) from seed ${start}...`, true);
  const began = performance.now();
  const result = await call("hunt", { app, variant, start, count, swarm }, ({ checked, next }) => {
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
  await runSource({ app, variant }, seed, seedLabel(seed, swarm),
    `evocation run ${seedArgs(app, variant, seed, swarm)}`, { swarm });
}

// ----- run -----

// The run on show. `index` is the selected entry and `time` the cursor's
// virtual time in microseconds: the entry's own time after a click, anything
// between two entries during playback. `model` is model.js's view of it.
let run = null; // { entries, outcome, summary, index, time, model }

async function doRun() {
  const { app, variant, swarm } = target();
  const seed = $("seed").value.trim();
  // The shrink panel belongs to one seed; running another one hides it.
  if (shrunk && (shrunk.seed !== seed || shrunk.swarm !== swarm)) clearShrink();
  await runSource({ app, variant }, seed, seedLabel(seed, swarm),
    `evocation run ${seedArgs(app, variant, seed, swarm)}`, { swarm });
}

// Run `source`, a seed string or a scenario string (both go to the worker as
// is), for an explicit app and variant, and show it in the timeline. `swarm`
// is for seeds only. Any other run than a gallery scenario's takes the story
// off the page.
async function runSource({ app, variant }, source, label, cli, { fromGallery = false, swarm = false } = {}) {
  if (!fromGallery) clearStory();
  status("seed-status", `running ${label}...`, true);
  const result = await call("run", [app, variant, source, swarm]);
  status("seed-status", "");
  pause();
  run = { ...result, index: 0, time: 0, model: buildModel(result.entries, result.summary.nodes) };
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
  $("scrubber").max = String(endTime());
  renderMarkers();
  renderLegend();
  $("run-panel").hidden = false;
  // Land on the failure: that is what there is to see.
  select(violation ? result.outcome.event_index : 0);
}

// ----- shrink -----

// The last shrink result: { app, variant, seed, swarm, scenario }. It keeps
// its own app, variant, seed and swarm flag, so its labels and replay never depend on what the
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
  const { app, variant, swarm } = target();
  const seed = $("seed").value.trim();
  clearShrink(); // never leave an older result up, even if this one fails
  status("seed-status", `shrinking ${seedLabel(seed, swarm)}...`, true);
  const began = performance.now();
  const result = await call("shrink", [app, variant, seed, swarm]);
  const took = ((performance.now() - began) / 1000).toFixed(1);
  status("seed-status", "");
  shrunk = { app, variant, seed, swarm, scenario: result.scenario };

  const { before, after } = result;
  setText("shrink-summary", `${seedLabel(seed, swarm)} shrunk in ${took} s: ` +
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
  setText("shrink-cli", `evocation shrink ${seedArgs(app, variant, seed, swarm)}`);
  $("shrink-panel").hidden = false;
}

async function doReplayShrunk() {
  if (!shrunk) return;
  const { app, variant, seed, swarm, scenario } = shrunk;
  await runSource({ app, variant }, scenario, `shrunk scenario of ${seedLabel(seed, swarm)}`,
    `evocation replay --app ${app} --variant ${variant} --file min.json`);
}

// ----- timeline -----

// How many entries to show on each side of the selected one.
const WINDOW = 40;
const RECENT_MESSAGES = 25;

// Select one entry: the cursor moves to its time. Every pane follows, the
// time timeline included.
function select(index) {
  if (!run) return;
  const last = run.entries.length - 1;
  run.index = Math.max(0, Math.min(last, index));
  run.time = run.entries[run.index].time;
  renderTimeline();
}

// Move the cursor to a virtual time (the timeline, playback). The selected
// entry becomes the last one at or before it, so the event list follows.
function setTime(time) {
  if (!run) return;
  run.time = Math.max(0, Math.min(endTime(), time));
  const index = Math.max(0, indexAt(run.entries, run.time));
  if (index !== run.index) {
    run.index = index;
    renderTimeline(); // re-renders the cluster too
  } else {
    renderCursor();
  }
}

// The time of the last entry: where the timeline ends.
function endTime() {
  return run.entries[run.entries.length - 1].time;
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
  renderCursor();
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

// ----- playback -----

// Speeds are virtual time per real second. 1x plays 1 ms of virtual time
// each second, slow enough to follow one message (most take 1 to 200 ms).
const US_PER_SECOND = { 1: 1_000, 10: 10_000, 100: 100_000 };
// A dropped message flashes for this many real seconds at any speed.
const FLASH_SECONDS = 0.6;

let playing = null; // { last } (the previous frame's timestamp, ms) while playing

function speed() {
  return US_PER_SECOND[$("speed").value];
}

function play() {
  if (!run || playing) return;
  if (run.time >= endTime()) select(0); // at the end: play from the start
  playing = { last: null };
  setText("play", "Pause");
  requestAnimationFrame(tick);
}

function pause() {
  playing = null;
  setText("play", "Play");
}

// One animation frame: move the cursor by the real time since the last one.
function tick(now) {
  if (!playing) return;
  const elapsed = playing.last === null ? 0 : (now - playing.last) / 1000;
  playing.last = now;
  const time = run.time + elapsed * speed();
  if (time >= endTime()) pause();
  setTime(time);
  if (playing) requestAnimationFrame(tick);
}

// The timeline's thumb, the time readout and the cluster view.
function renderCursor() {
  $("scrubber").value = String(Math.floor(run.time));
  setText("clock", `${seconds(Math.floor(run.time))} of ${seconds(endTime())}`);
  renderCluster();
}

// One button above the timeline per fault and for the violation. Clicking
// one selects its event.
function renderMarkers() {
  const end = endTime() || 1;
  $("markers").replaceChildren(...run.model.markers.map(({ index, time, type, event }) => {
    const label = `${seconds(time)}: ${describeEvent(event)}`;
    const marker = el("button", `marker${type === "Violation" ? " violation" : ""}`);
    marker.type = "button";
    marker.title = label;
    marker.setAttribute("aria-label", label);
    marker.style.left = `${(time / end) * 100}%`;
    marker.addEventListener("click", () => select(index));
    return marker;
  }));
}

// ----- cluster view -----

const SVG = "http://www.w3.org/2000/svg";
const SIZE = 400; // the view box is SIZE x SIZE
const RING = 140; // radius of the circle the nodes sit on
const NODE = 24; // radius of a node

function svg(tag, attrs, text) {
  const node = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, String(v));
  if (text !== undefined) node.textContent = text;
  return node;
}

// Where an endpoint key ("n3", or "c" for the clients) is drawn: nodes on a
// circle starting at the top, the clients in the middle.
function place(key, count) {
  if (key === "c") return { x: SIZE / 2, y: SIZE / 2 };
  const angle = -Math.PI / 2 + (2 * Math.PI * Number(key.slice(1))) / count;
  return { x: SIZE / 2 + RING * Math.cos(angle), y: SIZE / 2 + RING * Math.sin(angle) };
}

// A point `f` of the way from a to b, moved `side` units to the right of the
// direction of travel, so messages each way on one link stay apart.
function along(a, b, f, side) {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const length = Math.hypot(dx, dy) || 1;
  return { x: a.x + dx * f - (dy / length) * side, y: a.y + dy * f + (dx / length) * side };
}

function renderCluster() {
  const count = run.summary.nodes;
  const view = clusterAt(run.model, run.time, run.index, FLASH_SECONDS * speed());
  const at = (key) => place(key, count);
  const parts = [];

  // Every link between two nodes, faint; cut links dashed red on top.
  for (let a = 0; a < count; a++) {
    for (let b = a + 1; b < count; b++) {
      const p = at(`n${a}`);
      const q = at(`n${b}`);
      parts.push(svg("line", { class: "link", x1: p.x, y1: p.y, x2: q.x, y2: q.y }));
    }
  }
  for (const [from, to] of view.cut) {
    const p = at(from);
    const q = at(to);
    const line = svg("line", { class: "cut", x1: p.x, y1: p.y, x2: q.x, y2: q.y });
    line.append(svg("title", {}, `${from} -> ${to} cut`));
    parts.push(line);
  }

  // The clients, then the nodes.
  const c = at("c");
  parts.push(svg("rect", { class: "client", x: c.x - 6, y: c.y - 6, width: 12, height: 12 }));
  parts.push(svg("text", { class: "sub", x: c.x, y: c.y + 22 }, "clients"));
  for (const node of view.nodes) {
    const p = at(`n${node.id}`);
    const group = svg("g", { class: `node ${node.status}` });
    // The role goes in an attribute, never a class name: it is app text.
    if (node.role !== null) group.setAttribute("data-role", String(node.role));
    group.append(svg("circle", { cx: p.x, cy: p.y, r: NODE }));
    group.append(svg("text", { class: "name", x: p.x, y: p.y }, `n${node.id}`));
    // Role and term (or why there is none) under the node.
    const role = node.status === "crashed" ? "crashed"
      : [node.role, node.term === null ? null : `t${node.term}`, node.status === "paused" ? "paused" : null]
        .filter((x) => x !== null).join(" ");
    group.append(svg("text", { class: "sub", x: p.x, y: p.y + NODE + 13 }, role));
    parts.push(group);
  }

  // Messages in flight move along their link; drops flash red where they
  // happened (at the sender for a random loss, at the receiver otherwise).
  for (const m of view.inFlight) {
    const p = along(at(m.from), at(m.to), m.progress, 5);
    const dot = svg("circle", { class: m.end === null ? "msg unfinished" : "msg", cx: p.x, cy: p.y, r: 4 });
    dot.append(svg("title", {}, `${m.from} -> ${m.to} ${compact(m.payload)}`));
    parts.push(dot);
  }
  const flash = FLASH_SECONDS * speed();
  for (const m of view.drops) {
    const p = along(at(m.from), at(m.to), m.reason === "Random" ? 0 : 1, 5);
    const fade = flash > 0 ? 1 - (run.time - m.end) / flash : 1;
    const dot = svg("circle", { class: "drop", cx: p.x, cy: p.y, r: 7, opacity: Math.max(0.2, fade).toFixed(2) });
    dot.append(svg("title", {}, `${m.from} -> ${m.to} dropped (${m.reason})`));
    parts.push(dot);
  }

  $("cluster").replaceChildren(...parts);
  setText("in-flight", `${view.inFlight.length} in flight` +
    (view.cut.length ? `, ${view.cut.length} link${view.cut.length === 1 ? "" : "s"} cut` : ""));
}

// The roles that occur in this run, as colour swatches under the view.
function renderLegend() {
  const roles = new Set();
  for (const { event } of run.entries) {
    if (event.type === "State" && event.state?.role != null) roles.add(String(event.state.role));
  }
  const item = (cls, text, role) => {
    const swatch = el("span", `swatch ${cls}`);
    if (role) swatch.dataset.role = role;
    return el("span", "item", swatch, text);
  };
  $("legend").replaceChildren(
    ...[...roles].map((r) => item("role", r, r)),
    item("crashed", "crashed"),
    item("paused", "paused"),
    item("msg", "message"),
    item("drop", "dropped"),
    item("cut", "cut link"));
}

// ----- the hunt farm panel (design 22, R8.3) -----

// Draw the farm's results. `loaded` is what loadFarm returned (null if
// neither the live data nor the snapshot could be read). Only app and
// variant names the page knows become clickable: the data comes from
// outside, and everything from it is shown with textContent.
function renderFarm(loaded) {
  if (!loaded) {
    status("farm-status", "The farm's results cannot be loaded right now. Everything else works as usual.");
    return;
  }
  const { farm, snapshot, error } = loaded;
  const total = (key) => farm.variants.reduce((sum, v) => sum + v[key], 0);
  const when = age(farm.updated_at, Date.now());
  const counts = `${total("seeds_searched").toLocaleString("en")} swarm seeds searched, ` +
    `${total("failures").toLocaleString("en")} failures`;
  const line = $("farm-status");
  if (snapshot) {
    line.replaceChildren(el("span", "snapshot", "Snapshot"),
      ` bundled with the site (the live data could not be fetched: ${error}). ` +
      `It was ${when.replace("updated ", "taken ")}: ${counts}.`);
  } else {
    line.textContent = `Live data, ${when}: ${counts}.`;
  }

  $("farm-table").replaceChildren(...farm.variants.map((v) => {
    const invariants = Object.entries(v.by_invariant).map(([name, n]) => `${name} ${n}`).join(", ");
    return el("tr", null,
      el("td", null, v.app), el("td", null, v.variant),
      el("td", "count", v.seeds_searched.toLocaleString("en")),
      el("td", "count", v.failures.toLocaleString("en")),
      el("td", "invariants", invariants || "none"));
  }));

  const known = (app, variant) => apps.some((a) => a.name === app && a.variants.includes(variant));
  const finds = recentFinds(farm);
  $("farm-finds").replaceChildren(...finds.map((f) => {
    const text = `${f.app} (${f.variant}) seed ${f.seed}, swarm: ${f.invariant}`;
    if (!known(f.app, f.variant)) return el("li", "muted", `${text} (not in this build of the site)`);
    const button = el("button", null, text);
    button.type = "button";
    button.disabled = !$("stop").disabled; // a job is running: wait for it
    button.title = `Runs evocation run ${seedArgs(f.app, f.variant, f.seed, true)}`;
    button.addEventListener("click", () => job(() => replayFind(f), "seed-status"));
    return el("li", null, button);
  }));
  if (finds.length === 0) $("farm-finds").replaceChildren(el("li", "muted", "no finds yet"));
  $("farm-body").hidden = false;
}

// Replay a farm find: set the inputs as if picked by hand, then run the seed
// in swarm mode.
async function replayFind({ app, variant, seed }) {
  $("app").value = app;
  chooseApp();
  $("variant").value = variant;
  $("swarm").checked = true;
  $("seed").value = String(seed);
  await doRun();
  $("run-panel").scrollIntoView({ block: "start", behavior: "smooth" });
}

// ----- wiring -----

function wire() {
  $("app").addEventListener("change", chooseApp);
  $("variant").addEventListener("change", clearResults);
  // A seed means another scenario with swarm than without: an earlier
  // shrink result no longer matches the inputs.
  $("swarm").addEventListener("change", clearShrink);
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
  // Playback and the time timeline: dragging moves the cursor, and with it
  // the event list, the node table and the cluster view.
  $("play").addEventListener("click", () => (playing ? pause() : play()));
  $("speed").addEventListener("change", () => run && renderCursor());
  $("scrubber").addEventListener("input", (e) => setTime(Number(e.target.value)));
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
  // Fetched alongside the wasm, never waited for: the rest of the page does
  // not depend on the farm.
  const farm = loadFarm(fetch).catch(() => null);
  setBusy(true);
  try {
    apps = await call("list_apps", []);
    scenarios = await call("list_scenarios", []);
    fillSelect($("app"), apps.map((a) => a.name));
    fillScenarios();
    chooseApp();
  } catch (e) {
    showError(e); // the farm panel still shows, with nothing to click
  } finally {
    setBusy(false);
  }
  renderFarm(await farm);
}

main();
