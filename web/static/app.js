// The playground page. It never touches the wasm module itself: every call
// goes to worker.js, so the page stays responsive during a hunt or a shrink.
//
// Two rules from the design (section 16):
// - A scenario is an opaque string. It is only ever passed back to the worker
//   as received, never parsed and re-serialized (that would round u64 seeds).
// - All text is set with textContent, never innerHTML.

import { age, loadFarm, recentFinds } from "./farm.js";
import { alignedIndex, compareRuns } from "./compare.js";
import { KINDS, changeKind, faultsJson, firstDifference, newRow, toRow } from "./faults.js";
import { formatLink, parseLink } from "./link.js";
import { buildModel, clusterAt, indexAt, involved } from "./model.js";
import { entryForStop, storySteps } from "./tour.js";
import {
  DEFAULT_WORKBENCH,
  enterSecret,
  keepNodeInRange,
  matchesFilter,
  resolveTheme,
  selectNode,
  selectTab,
  toggleTheme,
} from "./workbench.js";

const $ = (id) => document.getElementById(id);

// The shell state is deliberately separate from simulation state. Its reducer
// lives in workbench.js, where Node tests cover tabs, themes and the hidden
// candlelight shortcut without needing a browser.
let workbench = {
  ...DEFAULT_WORKBENCH,
  candlelight: sessionStorage.getItem("evocation-candlelight") === "true",
};
const themePreference = matchMedia("(prefers-color-scheme: light)");
let theme = resolveTheme(localStorage.getItem("evocation-theme"), themePreference.matches);

function applyTheme() {
  document.documentElement.dataset.theme = theme;
  document.documentElement.dataset.candlelight = String(workbench.candlelight);
  const next = theme === "dark" ? "light" : "dark";
  $("theme-toggle").textContent = theme === "dark" ? "☀" : "☾";
  $("theme-toggle").title = `Use ${next} theme`;
  $("theme-toggle").setAttribute("aria-label", `Use ${next} theme`);
}

function showLeftTab(tab) {
  workbench = selectTab(workbench, "left", tab);
  for (const button of document.querySelectorAll("[data-left-tab]")) {
    button.classList.toggle("active", button.dataset.leftTab === workbench.leftTab);
  }
  for (const pane of document.querySelectorAll("[data-left-pane]")) {
    pane.hidden = pane.dataset.leftPane !== workbench.leftTab;
  }
}

function showRightTab(tab) {
  workbench = selectTab(workbench, "right", tab);
  for (const button of document.querySelectorAll("[data-right-tab]")) {
    button.classList.toggle("active", button.dataset.rightTab === workbench.rightTab);
  }
  for (const pane of document.querySelectorAll("[data-right-pane]")) {
    pane.hidden = pane.dataset.rightPane !== workbench.rightTab;
  }
}

function filterEvents() {
  const query = $("event-filter").value;
  for (const row of $("timeline").children) {
    row.classList.toggle("filter-hidden", !matchesFilter(row.textContent, query));
  }
}

applyTheme();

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
    // A call that threw (a wasm trap: a panic, or out of memory) leaves the
    // wasm instance unsafe to use again: start over with a fresh worker.
    if (data.fatal) return dropWorker(new Error(`${reply.error}. The simulator stopped; the next action starts a new one`), job);
    if ("error" in reply) job.reject(new Error(reply.error));
    else job.resolve(reply.ok);
  };
  // The worker itself died (it could not load, or an error escaped it).
  worker.onerror = (e) => {
    e.preventDefault();
    dropWorker(new Error(`the simulator failed (${e.message || "it could not load"}); the next action starts a new one`));
  };
}

// Drop a broken worker and fail every job it had (`job` too, if its reply
// already left `pending`). The next call starts a fresh worker, as Stop
// does. Not at once: a worker that cannot even load would fail again
// straight away, over and over.
function dropWorker(error, job = null) {
  worker.terminate();
  worker = null;
  job?.reject(error);
  failAll(error);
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
    if (!worker) startWorker(); // the last one broke (see dropWorker)
    worker.postMessage({ id, op, args });
  });
}

// Stop whatever runs: a worker cannot be interrupted, so replace it.
function stopWorker() {
  worker?.terminate();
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

// The story on show: { item, run, stops, stop }. `run` is the run it belongs
// to: its steps only move the timeline while that run is the one shown.
// `stops` are its timed steps, { line, time, li }, and `stop` the one the
// guided tour is on (-1 before the first).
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
  $("tour").hidden = true;
  $("scenario").value = "";
}

async function doScenario() {
  const index = $("scenario").value;
  if (index === "") return clearStory();
  await showScenario(scenarios[Number(index)]);
}

// Show a gallery scenario: its story, then its run in the timeline.
async function showScenario(item) {
  // Set the app and variant the scenario is for, as if picked by hand.
  $("app").value = item.app;
  chooseApp();
  $("variant").value = item.variant;
  $("scenario").value = String(scenarios.indexOf(item)); // chooseApp cleared it

  const cli = `evocation replay --app ${item.app} --variant ${item.variant} --file ${item.path}`;
  const [title, expected] = item.comment;
  setText("story-title", title);
  setText("story-expected", expected ?? "");
  setText("story-cli", cli);
  const stops = [];
  $("story").replaceChildren(...storySteps(item.comment).map(({ line, time }) => {
    if (time === null) return el("li", null, line);
    const k = stops.length;
    const button = el("button", null, line);
    button.type = "button";
    button.addEventListener("click", () => goToStop(k));
    const li = el("li", null, button);
    stops.push({ line, time, li });
    return li;
  }));
  $("story-panel").hidden = false;

  await runSource(item, item.scenario, `scenario ${item.name}`, cli,
    { fromGallery: true, link: { file: item.name } });
  story = { item, run, stops, stop: -1 };
  renderTour();
}

// The guided tour (R7.5): go to stop `k` of the story. The cursor moves to
// the first entry at or after the step's time, so the cluster view, the
// event list and the node table all show that moment, and the tour bar
// above them says which step it is.
function goToStop(k) {
  if (!story || story.run !== run || k < 0 || k >= story.stops.length) return;
  pause();
  story.stop = k;
  select(entryForStop(run.entries, story.stops[k].time));
  story.stops.forEach(({ li }, i) => li.classList.toggle("current", i === k));
  renderTour();
  $("tour").scrollIntoView({ block: "start", behavior: "smooth" });
}

function renderTour() {
  const shown = story !== null && story.run === run && story.stops.length > 0;
  $("tour").hidden = !shown;
  if (!shown) return;
  const { stops, stop } = story;
  setText("tour-step", stop < 0
    ? `Guided tour: ${stops.length} steps. Next goes to the first.`
    : `Step ${stop + 1} of ${stops.length}`);
  setText("tour-text", stop < 0 ? story.item.comment[0] : stops[stop].line);
  $("tour-prev").disabled = stop <= 0;
  $("tour-next").disabled = stop >= stops.length - 1;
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
  shownLink = null;
  clearEditor();
  $("shrink-panel").hidden = true;
  $("side").hidden = true;
  $("run-panel").hidden = true;
  $("center-empty").hidden = false;
  $("side-open").disabled = true;
  setText("hunt-status", "Checks seeds in order and stops at the lowest failing one.");
  setText("seed-status", "");
  showError(null);
  clearShrink();
}

// ----- busy state: one job at a time -----

const ACTIONS = ["hunt", "run", "shrink", "replay-shrunk", "app", "variant", "scenario", "swarm",
  "edit-run", "edit-reset", "edit-add", "side-variant", "side-open"];

function setBusy(busy) {
  for (const id of ACTIONS) $(id).disabled = busy;
  $("edit-shrink").disabled = busy || !edited; // nothing to shrink before an edit runs
  $("side-run").disabled = busy || $("side-variant").options.length === 0; // no other variant
  $("side-open").disabled = busy || !run;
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
    `evocation run ${seedArgs(app, variant, seed, swarm)}`, { swarm, link: { seed, swarm } });
}

// ----- run -----

// The run on show: what `run` returned plus its `app`, `variant` and the
// view state. `index` is the selected entry and `time` the cursor's
// virtual time in microseconds: the entry's own time after a click, anything
// between two entries during playback. `model` is model.js's view of it,
// `focus` what the selected entry involves (model.js `involved`) and `view`
// the cluster as last drawn. `diverge` is the entry where it first differs
// from the run it was edited from (null if it was not, or is the same).
// `side` is the same scenario on another variant (see Side by side), or null.
let run = null; // { app, variant, scenario, entries, outcome, summary, index, time, model, focus, view, diverge, side }

async function doRun() {
  const { app, variant, swarm } = target();
  const seed = $("seed").value.trim();
  // The shrink panel belongs to one seed; running another one hides it.
  if (shrunk && (shrunk.seed !== seed || shrunk.swarm !== swarm)) clearShrink();
  await runSource({ app, variant }, seed, seedLabel(seed, swarm),
    `evocation run ${seedArgs(app, variant, seed, swarm)}`, { swarm, link: { seed, swarm } });
}

// Run `source`, a seed string or a scenario string (both go to the worker as
// is), for an explicit app and variant, and show it in the timeline. `swarm`
// is for seeds only. Any other run than a gallery scenario's takes the story
// off the page. `link` is what a shareable link needs to rebuild the run
// (`{ seed, swarm }` or `{ file }`); without it (a shrunk or edited
// scenario) the URL keeps only the app, variant and swarm flag. `previous`
// is the trace of the run an edited scenario came from: the new run lands
// on the first entry where they differ, and that entry is marked.
async function runSource({ app, variant }, source, label, cli,
  { fromGallery = false, swarm = false, link = null, previous = null } = {}) {
  if (!fromGallery) clearStory();
  status("seed-status", `running ${label}...`, true);
  const result = await call("run", [app, variant, source, swarm]);
  status("seed-status", "");
  pause();
  const last = result.entries.length - 1;
  const differs = previous === null ? null : firstDifference(previous, result.entries);
  run = {
    ...result, app, variant, index: 0, time: 0, focus: null, view: null,
    model: buildModel(result.entries, result.summary.nodes),
    diverge: differs === null ? null : Math.min(differs, last),
    side: null,
  };
  shownLink = link && { app, variant, swarm: false, seed: null, file: null, ...link };
  const violation = result.outcome.kind === "violation";
  setText("run-title", `${app} (${variant}), ${label}: ${result.summary.nodes} nodes, ` +
    `${result.summary.faults.length} faults, deadline ${seconds(result.summary.deadline)}`);
  setText("run-outcome", describeOutcome(result.outcome));
  $("run-outcome").className = violation ? "violation-text" : "";
  setText("run-hash", result.trace_hash);
  setText("run-count", String(result.entries.length));
  setText("run-cli", cli);
  renderDivergence(previous, differs);
  fillSide();
  $("to-violation").disabled = !violation;
  $("slider").max = String(Math.max(0, result.entries.length - 1));
  $("scrubber").max = String(endTime());
  renderMarkers();
  renderLegend();
  $("center-empty").hidden = true;
  $("run-panel").hidden = false;
  $("side-open").disabled = false;
  $("seed-summon").dataset.source = label;
  const bat = $("violation-bat");
  bat.classList.remove("fly");
  if (violation && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
    // Restart the one-shot animation for this run only.
    void bat.offsetWidth;
    bat.classList.add("fly");
  }
  // Land on the first difference after an edit, else on the failure: that
  // is what there is to see.
  select(run.diverge ?? (violation ? result.outcome.event_index : 0));
  fillEditor();
  renderTour();
  writeLink();
}

// ----- shrink -----

// The last shrink result: { app, variant, seed, swarm, label, cliArgs,
// scenario }. It keeps its own app, variant, source and label, so its labels
// and replay never depend on what the inputs show now. `seed` is null for an
// edited scenario. `scenario` is an opaque string.
let shrunk = null;

function clearShrink() {
  shrunk = null;
  $("shrink-panel").hidden = true;
  setDownload($("download-shrunk"), null);
}

// Point a download link at a scenario string (exactly as Rust wrote it, so
// the CLI can replay it), or at nothing.
function setDownload(link, scenario) {
  if (link.href.startsWith("blob:")) URL.revokeObjectURL(link.href);
  if (scenario === null) link.removeAttribute("href");
  else link.href = URL.createObjectURL(new Blob([scenario + "\n"], { type: "application/json" }));
}

async function doShrink() {
  const { app, variant, swarm } = target();
  const seed = $("seed").value.trim();
  await shrinkSource({ app, variant, seed, swarm, source: seed, label: seedLabel(seed, swarm),
    cliArgs: seedArgs(app, variant, seed, swarm) });
}

// Shrink the last valid edited scenario.
async function doShrinkEdited() {
  if (!edited) return;
  const { app, variant, scenario } = edited;
  await shrinkSource({ app, variant, seed: null, swarm: false, source: scenario, label: "edited scenario",
    cliArgs: `--app ${app} --variant ${variant} --file edited.json` });
}

async function shrinkSource({ app, variant, seed, swarm, source, label, cliArgs }) {
  clearShrink(); // never leave an older result up, even if this one fails
  status("seed-status", `shrinking ${label}...`, true);
  const began = performance.now();
  const result = await call("shrink", [app, variant, source, swarm]);
  const took = ((performance.now() - began) / 1000).toFixed(1);
  status("seed-status", "");
  shrunk = { app, variant, seed, swarm, label, cliArgs, scenario: result.scenario };

  const { before, after } = result;
  setText("shrink-summary", `${label} shrunk in ${took} s: ` +
    `faults ${before.faults.length} -> ${after.faults.length}, ` +
    `deadline ${seconds(before.deadline)} -> ${seconds(after.deadline)}. ` +
    `Still fails: ${describeOutcome(result.outcome_after)}`);
  setText("faults-before-title", `Faults before (${before.faults.length})`);
  setText("faults-after-title", `Faults after (${after.faults.length})`);
  const list = (faults) => faults.map((f) => el("li", null, describeFault(f)));
  $("faults-before").replaceChildren(...list(before.faults));
  $("faults-after").replaceChildren(...list(after.faults));

  setDownload($("download-shrunk"), shrunk.scenario);
  setText("shrink-cli", `evocation shrink ${cliArgs}`);
  $("shrink-panel").hidden = false;
  $("shrink-panel").scrollIntoView({ block: "nearest", behavior: "smooth" });
}

async function doReplayShrunk() {
  if (!shrunk) return;
  const { app, variant, label, scenario } = shrunk;
  await runSource({ app, variant }, scenario, `shrunk scenario of ${label}`,
    `evocation replay --app ${app} --variant ${variant} --file min.json`);
}

// ----- fault editing (R7.8, design 21) -----

// The form's rows (faults.js), filled from the run on show after every run.
let rows = [];
// The last valid edited scenario: { app, variant, scenario }. A rejected
// edit leaves it, and the run on show, as they were.
let edited = null;

function clearEditor() {
  rows = [];
  edited = null;
  setDownload($("download-edited"), null);
  $("edit-panel").hidden = true;
  $("edit-shrink").disabled = true;
  setText("edit-status", "");
}

// Start the form over from the run on show's faults. Its status line was
// about the run before.
function fillEditor() {
  setText("edit-status", "");
  try {
    rows = run.summary.faults.map(toRow);
  } catch (e) {
    rows = [];
    showError(e);
  }
  setText("edit-base", `${run.app} (${run.variant}): ${rows.length} faults, ` +
    `nodes 0 to ${run.summary.nodes - 1}, deadline ${seconds(run.summary.deadline)}. ` +
    "Times and durations are in microseconds of virtual time.");
  renderEditor();
  $("edit-panel").hidden = false;
  showLeftTab(workbench.leftTab);
}

// One form row per fault: time, kind, one box per field, Remove. The boxes
// stay usable during a job: a running edit already took its copy of them.
function renderEditor() {
  const input = (label, value, onInput, size = 9) => {
    const box = el("input");
    box.value = value;
    box.size = size;
    box.inputMode = "numeric";
    box.addEventListener("input", () => onInput(box.value));
    return el("label", null, `${label} `, box);
  };
  $("edit-faults").replaceChildren(...rows.map((row, i) => {
    const kind = el("select");
    for (const k of Object.keys(KINDS)) kind.append(el("option", null, k));
    kind.value = row.kind;
    kind.addEventListener("change", () => {
      rows[i] = changeKind(rows[i], kind.value);
      renderEditor();
    });
    const remove = el("button", null, "Remove");
    remove.type = "button";
    remove.addEventListener("click", () => {
      rows.splice(i, 1);
      renderEditor();
    });
    const fields = KINDS[row.kind].map(({ name, type }) =>
      input(name, row.fields[name], (v) => { row.fields[name] = v; }, type === "nodes" ? 12 : 9));
    return el("li", "row", input("at", row.at, (v) => { row.at = v; }, 10), kind, ...fields, remove);
  }));
  if (rows.length === 0) $("edit-faults").replaceChildren(el("li", "muted", "no faults"));
}

function addFault() {
  if (!run) return;
  rows.push(newRow($("edit-kind").value, Math.floor(run.time)));
  renderEditor();
}

// Check the edit in Rust (edit_faults), then run it. If Rust rejects it,
// the error shows and nothing else changes: the run on show, the last valid
// edited scenario and the form (so the mistake can be fixed) all stay.
async function doRunEdited() {
  const base = run;
  if (!base) return;
  status("edit-status", "checking the edit...", true);
  const result = await call("edit_faults", [base.scenario, faultsJson(rows)]);
  const { app, variant } = base;
  await runSource({ app, variant }, result.scenario, "edited scenario",
    `evocation replay --app ${app} --variant ${variant} --file edited.json`, { previous: base.entries });
  edited = { app, variant, scenario: result.scenario };
  setDownload($("download-edited"), edited.scenario);
  const where = run.diverge === null ? "the trace is the same as before"
    : `the run first differs at entry ${run.diverge} (${seconds(run.entries[run.diverge].time)})`;
  status("edit-status", `ran the edited scenario (${result.summary.faults.length} faults): ${where}.`);
}

// The line under the run's title that says where an edited run first
// differs from the one before it.
function renderDivergence(previous, differs) {
  const line = $("run-diverge");
  line.hidden = previous === null;
  $("to-diverge").disabled = run.diverge === null;
  if (previous === null) return;
  if (differs === null) {
    setText("diverge-text", "Same trace as the run before the edit.");
  } else if (differs >= run.entries.length) {
    setText("diverge-text", `This run ends at entry ${run.entries.length - 1}; ` +
      `the run before the edit went on to entry ${previous.length - 1}.`);
  } else {
    setText("diverge-text", `First differs from the run before the edit at entry ${differs}, ` +
      `${seconds(run.entries[differs].time)} (marked).`);
  }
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
  scheduleLink();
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
  scheduleLink();
}

// The time of the last entry: where the timeline ends.
function endTime() {
  return run.entries[run.entries.length - 1].time;
}

// One row of an event list. Rows about the selected entry's message or
// request (its send and arrival, or its Invoke and Return) are marked.
function entryRow(i, entry, extraClass) {
  if (run.focus.related.includes(i)) extraClass = `${extraClass} related`.trim();
  if (i === run.diverge) extraClass = `${extraClass} diverge`.trim();
  if (i === run.side?.markA) extraClass = `${extraClass} side-diff`.trim();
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
  run.focus = involved(run.model, index);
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
  filterEvents();

  renderNodes();
  renderMessages();
  renderSide();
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
  const named = run.focus.nodes;
  workbench = keepNodeInRange(workbench, nodes.length);
  $("node-tabs").replaceChildren(...nodes.map((node, id) => {
    const button = el("button", `node-tab${id === workbench.node ? " active" : ""}`, `n${id}`);
    button.type = "button";
    button.setAttribute("aria-pressed", String(id === workbench.node));
    if (node.down) button.title = `n${id}, crashed`;
    else if (node.paused) button.title = `n${id}, paused`;
    button.addEventListener("click", () => {
      workbench = selectNode(workbench, id, nodes.length);
      renderNodes();
    });
    return button;
  }));
  const id = workbench.node;
  $("nodes").replaceChildren(nodeCard(id, nodes[id], named.includes(id)));
}

// A node's card. `marked`: the selected entry involves it.
function nodeCard(id, { state, down, paused }, marked) {
  const role = state?.role ? ` ${state.role}` : "";
  const title = el("div", "name", `n${id}${role}`);
  if (down) title.append(el("span", "flag", "down"));
  if (paused) title.append(el("span", "flag", "paused"));
  const card = el("div", `node${down ? " down" : ""}${marked ? " involved" : ""}`, title);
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
  setText("cluster-clock", seconds(Math.floor(run.time)));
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
  // After an edit: where the new run first differs from the old one.
  if (run.diverge !== null) {
    const { time } = run.entries[run.diverge];
    const label = `${seconds(time)}: first difference from the run before the edit`;
    const marker = el("button", "marker diverge");
    marker.type = "button";
    marker.title = label;
    marker.setAttribute("aria-label", label);
    marker.style.left = `${(time / end) * 100}%`;
    marker.addEventListener("click", () => select(run.diverge));
    $("markers").append(marker);
  }
  // Side by side: where the other variant's run first differs.
  if (run.side?.markA != null) {
    const { time } = run.entries[run.side.markA];
    const label = `${seconds(time)}: first difference from ${run.side.variant}`;
    const marker = el("button", "marker side-diff");
    marker.type = "button";
    marker.title = label;
    marker.setAttribute("aria-label", label);
    marker.style.left = `${(time / end) * 100}%`;
    marker.addEventListener("click", () => select(run.side.markA));
    $("markers").append(marker);
  }
}

// ----- side by side (R7.4, design 21) -----

// How many entries each side-by-side window shows on each side of its own.
const SIDE_WINDOW = 12;

// After every run: the variants it can be compared with, and no comparison.
function fillSide() {
  const others = apps.find((a) => a.name === run.app)?.variants.filter((v) => v !== run.variant) ?? [];
  fillSelect($("side-variant"), others);
  $("side-run").disabled = others.length === 0;
  setText("side-status", others.length === 0 ? "this app has no other variant" : "");
  setDownload($("download-side"), null);
  $("side-body").hidden = true;
}

// Run the scenario on show on the chosen variant and compare the traces.
// The scenario string goes back to Rust as it came, so seeds, gallery files,
// shrunk and edited scenarios all compare the same way.
async function doSide() {
  const base = run;
  const variant = $("side-variant").value;
  if (!base || !variant) return;
  status("side-status", `running the same scenario on ${variant}...`, true);
  const result = await call("run", [base.app, variant, base.scenario, false]);
  status("side-status", "");
  pause();
  const compared = compareRuns(base.entries, result.entries);
  base.side = { variant, entries: result.entries, outcome: result.outcome, hash: result.trace_hash, ...compared };
  setText("side-a-title", `${base.variant} (on show): ${base.entries.length} entries, hash ${base.trace_hash}`);
  setText("side-a-outcome", describeOutcome(base.outcome));
  $("side-a-outcome").className = base.outcome.kind === "violation" ? "violation-text" : "";
  setText("side-b-title", `${variant}: ${result.entries.length} entries, hash ${result.trace_hash}`);
  setText("side-b-outcome", describeOutcome(result.outcome));
  $("side-b-outcome").className = result.outcome.kind === "violation" ? "violation-text" : "";
  setText("side-text", sideSummary(base, base.side));
  $("to-side-diff").disabled = compared.differs === null;
  setText("side-cli", `evocation replay --app ${base.app} --variant ${variant} --file scenario.json`);
  setDownload($("download-side"), base.scenario);
  $("side-body").hidden = false;
  renderMarkers();
  // Land on the difference: that is what there is to see.
  select(compared.markA ?? base.index);
  $("side").scrollIntoView({ block: "nearest", behavior: "smooth" });
}

// One line on where the two runs part.
function sideSummary(a, { variant, entries, differs }) {
  if (differs === null) return `Same trace on ${a.variant} and ${variant}.`;
  const at = (trace, name) => differs < trace.length
    ? `${name} #${differs} ${describeEvent(trace[differs].event)}`
    : `${name} has ended (its last entry is #${trace.length - 1})`;
  const time = differs < a.entries.length ? a.entries[differs].time : entries[differs].time;
  const agree = differs === 0 ? "The runs differ from the first entry" :
    `The runs agree on entries 0 to ${differs - 1} and first differ at entry ${differs}`;
  return `${agree}, ${seconds(time)}: ${at(a.entries, a.variant)}; ${at(entries, variant)}.`;
}

// The two windows follow the cursor (compare.js alignedIndex), with the
// difference outlined in both. Clicking a row moves the cursor there: the
// same entry up to the difference, the same time after it.
function renderSide() {
  const side = run.side;
  if (!side) return;
  const fill = (list, entries, at, mark, onClick) => {
    const from = Math.max(0, at - SIDE_WINDOW);
    const to = Math.min(entries.length, at + SIDE_WINDOW + 1);
    const rows = [];
    let current;
    for (let i = from; i < to; i++) {
      const cls = [i === at ? "current" : "", i === mark ? "side-diff" : ""].join(" ").trim();
      const row = el("li", cls, el("span", "index", `#${i}`), el("span", "time", seconds(entries[i].time)),
        describeEvent(entries[i].event));
      if (entries[i].event.type === "Violation") row.classList.add("violation");
      row.addEventListener("click", () => onClick(i));
      if (i === at) current = row;
      rows.push(row);
    }
    $(list).replaceChildren(...rows);
    $(list).scrollTop = current.offsetTop - ($(list).clientHeight - current.offsetHeight) / 2;
  };
  fill("side-a", run.entries, run.index, side.markA, select);
  const other = alignedIndex(side.differs, run.index, side.entries, run.time);
  fill("side-b", side.entries, other, side.markB, (i) => {
    if (side.differs === null || i <= side.differs) select(i);
    else setTime(side.entries[i].time);
  });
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

// Messages travel from one endpoint's edge to the other's, never through the
// node circles. Node groups are also drawn after messages, so labels remain
// readable over in-flight dots and drop flashes.
function messagePoint(from, to, progress, side, count) {
  const a = place(from, count);
  const b = place(to, count);
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const length = Math.hypot(dx, dy) || 1;
  const radius = (key) => key === "c" ? 10 : NODE + 3;
  const usable = Math.max(0, length - radius(from) - radius(to));
  const distance = radius(from) + Math.max(0, Math.min(1, progress)) * usable;
  return along(a, b, distance / length, side);
}

// The selected entry's nodes, clients and message are marked (R7.3): a ring
// around each node and the clients, its message's link drawn in the
// selection colour, and the message itself larger if still in flight.
function renderCluster() {
  const count = run.summary.nodes;
  const view = clusterAt(run.model, run.time, run.index, FLASH_SECONDS * speed());
  run.view = view;
  const { focus } = run;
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
  if (focus.message !== null) {
    const m = run.model.messages[focus.message];
    const p = at(m.from);
    const q = at(m.to);
    parts.push(svg("line", { class: "selected-link", x1: p.x, y1: p.y, x2: q.x, y2: q.y }));
  }

  // Messages and drops sit below endpoint shapes and labels. Their path begins
  // and ends at endpoint edges, so paused and crashed outlines stay clear too.
  for (const m of view.inFlight) {
    const p = messagePoint(m.from, m.to, m.progress, 5, count);
    const selected = m.id === focus.message;
    const dot = svg("circle", {
      class: `msg${m.end === null ? " unfinished" : ""}${selected ? " selected" : ""}`,
      cx: p.x, cy: p.y, r: selected ? 6 : 4,
    });
    dot.append(svg("title", {}, `${m.from} -> ${m.to} ${compact(m.payload)}`));
    parts.push(dot);
  }
  const flash = FLASH_SECONDS * speed();
  for (const m of view.drops) {
    const progress = m.reason === "Random" ? 0 : 1;
    const p = messagePoint(m.from, m.to, progress, 5, count);
    const fade = flash > 0 ? 1 - (run.time - m.end) / flash : 1;
    const dot = svg("circle", { class: "drop", cx: p.x, cy: p.y, r: 7, opacity: Math.max(0.2, fade).toFixed(2) });
    dot.append(svg("title", {}, `${m.from} -> ${m.to} dropped (${m.reason})`));
    parts.push(dot);
  }

  // Draw clients and nodes last so their labels always sit above message dots.
  const c = at("c");
  if (focus.clients) parts.push(svg("rect", { class: "ring", x: c.x - 11, y: c.y - 11, width: 22, height: 22 }));
  parts.push(svg("rect", { class: "client", x: c.x - 6, y: c.y - 6, width: 12, height: 12 }));
  parts.push(svg("text", { class: "sub", x: c.x, y: c.y + 22 }, "clients"));
  for (const node of view.nodes) {
    const p = at(`n${node.id}`);
    const group = svg("g", { class: `node ${node.status}`, "data-node": node.id });
    // The role goes in an attribute, never a class name: it is app text.
    if (node.role !== null) group.setAttribute("data-role", String(node.role));
    // The ring stays outside the group, so the role colours never fill it.
    if (focus.nodes.includes(node.id)) parts.push(svg("circle", { class: "ring", cx: p.x, cy: p.y, r: NODE + 5 }));
    group.append(svg("circle", { cx: p.x, cy: p.y, r: NODE }));
    group.append(svg("text", { class: "name", x: p.x, y: p.y }, `n${node.id}`));
    // Role and term (or why there is none) under the node.
    const role = node.status === "crashed" ? "crashed"
      : [node.role, node.term === null ? null : `t${node.term}`, node.status === "paused" ? "paused" : null]
        .filter((x) => x !== null).join(" ");
    group.append(svg("text", { class: "sub", x: p.x, y: p.y + NODE + 13 }, role));
    parts.push(group);
  }

  $("cluster").replaceChildren(...parts);
  setText("in-flight", `${view.inFlight.length} in flight` +
    (view.cut.length ? `, ${view.cut.length} link${view.cut.length === 1 ? "" : "s"} cut` : ""));
  renderHover();
}

// The node under the pointer (or last tapped), or null. Kept across
// redraws: playback replaces the SVG many times a second.
let hovered = null;

// Hovering a node shows its state at the cursor, as the cluster view has it.
function renderHover() {
  const box = $("node-hover");
  const node = hovered === null ? undefined : run?.view?.nodes[hovered];
  if (!node) {
    box.replaceChildren(el("span", "muted", "Hover over a node (or tap it) to see its state here."));
    return;
  }
  const status = { down: node.status === "crashed", paused: node.status === "paused" };
  box.replaceChildren(nodeCard(node.id, { state: node.state, ...status }, run.focus.nodes.includes(node.id)));
}

function hoverAt(target) {
  const group = target instanceof Element ? target.closest("g.node") : null;
  const id = group ? Number(group.dataset.node) : null;
  if (id === hovered) return;
  hovered = id;
  if (run) renderHover();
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

// ----- shareable links (R7.6, design 21) -----

// The run on show as a link ({ app, variant, swarm, seed, file }), if a link
// can rebuild it: a seed or a gallery file. Null for a shrunk scenario or
// when no run is on show; the URL then keeps only the inputs.
let shownLink = null;

function currentLink() {
  if (shownLink && run) return { ...shownLink, t: Math.floor(run.time) };
  const { app, variant, swarm } = target();
  return { app, variant, swarm, seed: null, file: null, t: null };
}

// Put the current link in the address bar. replaceState: moving the cursor
// must not add a history entry per step, and it fires no hashchange.
let linkTimer = null;
function writeLink() {
  clearTimeout(linkTimer);
  linkTimer = null;
  if (apps.length === 0) return;
  const hash = formatLink(currentLink());
  if (location.hash !== hash) history.replaceState(null, "", hash);
}

// The cursor moves every frame during playback: write at most every 300 ms.
function scheduleLink() {
  if (linkTimer === null) linkTimer = setTimeout(writeLink, 300);
}

// Open a link: set the inputs, run its seed or file, move the cursor. A bad
// value never breaks the page: parseLink falls back to the defaults, and
// the notice says what was wrong.
async function openLink(hash) {
  const { link, problems } = parseLink(hash, { apps, scenarios });
  showLinkNotice(problems);
  $("app").value = link.app;
  chooseApp();
  $("variant").value = link.variant;
  $("swarm").checked = link.swarm;
  if (link.file !== null) {
    await showScenario(scenarios.find((s) => s.name === link.file));
  } else if (link.seed !== null) {
    $("seed").value = link.seed;
    await doRun();
  }
  if (link.t !== null && run) {
    if (link.t > endTime()) {
      showLinkNotice([...problems, `t ${seconds(link.t)} is after the run's end; showing the end`]);
    }
    setTime(link.t);
  }
  writeLink();
}

function showLinkNotice(problems) {
  $("link-notice").hidden = problems.length === 0;
  $("link-problems").replaceChildren(...problems.map((p) => el("li", null, p)));
}

async function copyLink() {
  writeLink();
  try {
    await navigator.clipboard.writeText(location.href);
    setText("copy-status", "copied");
  } catch {
    setText("copy-status", "copy the address bar's URL instead");
  }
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
  for (const button of document.querySelectorAll("[data-left-tab]")) {
    button.addEventListener("click", () => showLeftTab(button.dataset.leftTab));
  }
  for (const button of document.querySelectorAll("[data-right-tab]")) {
    button.addEventListener("click", () => showRightTab(button.dataset.rightTab));
  }
  for (const button of document.querySelectorAll("[data-close-drawer]")) {
    button.addEventListener("click", () => { $(button.dataset.closeDrawer).hidden = true; });
  }
  $("side-open").addEventListener("click", () => {
    if (!run) return;
    $("side").hidden = false;
    $("side").scrollIntoView({ block: "nearest", behavior: "smooth" });
  });
  themePreference.addEventListener("change", ({ matches }) => {
    if (localStorage.getItem("evocation-theme") !== null) return;
    theme = resolveTheme(null, matches);
    applyTheme();
  });
  $("theme-toggle").addEventListener("click", () => {
    theme = toggleTheme(theme);
    localStorage.setItem("evocation-theme", theme);
    applyTheme();
  });
  $("event-filter").addEventListener("input", filterEvents);
  document.addEventListener("keydown", (e) => {
    workbench = enterSecret(workbench, e.key);
    document.documentElement.dataset.candlelight = String(workbench.candlelight);
    sessionStorage.setItem("evocation-candlelight", String(workbench.candlelight));
  });
  showLeftTab(workbench.leftTab);
  showRightTab(workbench.rightTab);
  $("side-open").disabled = true;

  $("app").addEventListener("change", () => {
    chooseApp();
    writeLink();
  });
  $("variant").addEventListener("change", () => {
    clearResults();
    writeLink();
  });
  // A seed means another scenario with swarm than without: an earlier
  // shrink result no longer matches the inputs.
  $("swarm").addEventListener("change", () => {
    clearShrink();
    writeLink();
  });
  $("scenario").addEventListener("change", () => job(doScenario, "seed-status"));
  $("hunt").addEventListener("click", () => {
    showLeftTab("hunt");
    job(doHunt, "hunt-status");
  });
  $("run").addEventListener("click", () => job(doRun, "seed-status"));
  $("shrink").addEventListener("click", () => job(doShrink, "seed-status"));
  $("replay-shrunk").addEventListener("click", () => job(doReplayShrunk, "seed-status"));
  $("edit-kind").replaceChildren(...Object.keys(KINDS).map((k) => el("option", null, k)));
  $("edit-add").addEventListener("click", addFault);
  $("edit-reset").addEventListener("click", () => {
    if (run) fillEditor();
    setText("edit-status", "");
  });
  $("edit-run").addEventListener("click", () => job(doRunEdited, "edit-status"));
  $("edit-shrink").addEventListener("click", () => job(doShrinkEdited, "seed-status"));
  $("to-diverge").addEventListener("click", () => run?.diverge != null && select(run.diverge));
  $("side-run").addEventListener("click", () => job(doSide, "side-status"));
  $("to-side-diff").addEventListener("click", () => run?.side?.markA != null && select(run.side.markA));
  // The running job's status lines then say "stopped" (see `job`).
  $("stop").addEventListener("click", stopWorker);

  $("tour-prev").addEventListener("click", () => story && goToStop(story.stop - 1));
  $("tour-next").addEventListener("click", () => story && goToStop(story.stop + 1));
  $("copy-link").addEventListener("click", copyLink);
  $("link-dismiss").addEventListener("click", () => showLinkNotice([]));
  // A link edited or pasted into the address bar of an open page.
  window.addEventListener("hashchange", () => {
    if (!$("stop").disabled) {
      showLinkNotice(["the link changed while a job was running, so it was not opened; stop the job, then open it again"]);
      return;
    }
    job(() => openLink(location.hash), "seed-status");
  });
  // Hovering (or tapping) a node in the cluster view shows its state.
  $("cluster").addEventListener("pointerover", (e) => hoverAt(e.target));
  $("cluster").addEventListener("pointerleave", () => hoverAt(null));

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
  // Drawn once the app list is in (it decides which finds can replay), and
  // without waiting for it: a link opens at once.
  farm.then(renderFarm);
  // Open the page's own link, if it has one.
  if (apps.length > 0 && location.hash.length > 1) await job(() => openLink(location.hash), "seed-status");
}

main();
