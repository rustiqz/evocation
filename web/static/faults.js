// The fault editor's data (R7.8, design 21). Pure: no DOM, tested in
// web/faults.test.mjs.
//
// The editor shows one row per fault, with one text box per field. A row is
//   { at, kind, fields: { name: text } }
// with every value kept as the text the user typed. `faultsJson` turns the
// rows into the JSON list the wrapper's `edit_faults` takes, writing digits
// exactly as typed: JavaScript never turns them into numbers, so nothing is
// rounded. Checking the faults is Rust's job (`check_fault` in
// web/src/lib.rs); anything that is not a whole number goes as a string, so
// Rust names it in its error.

// Field types: "node", "duration" (microseconds), "int" (any whole number,
// "-" allowed), "nodes" (a list of node ids, "0, 2").
const node = (name = "node") => ({ name, type: "node", initial: "0" });
const duration = (name) => ({ name, type: "duration", initial: "500000" });

// Every fault kind of core's `Fault`, with its fields in order. SetNet's
// `config` is flattened to `config.delay_min` and so on.
export const KINDS = {
  Crash: [node(), duration("down_for")],
  Pause: [node(), duration("duration")],
  Partition: [{ name: "group", type: "nodes", initial: "0" }, duration("duration")],
  CutLink: [node("from"), { name: "to", type: "node", initial: "1" }, duration("duration")],
  ClockSkew: [node(), { name: "jump_us", type: "int", initial: "0" }, { name: "rate_ppm", type: "int", initial: "1000000" }],
  SetNet: [
    { name: "config.delay_min", type: "duration", initial: "1000" },
    { name: "config.delay_max", type: "duration", initial: "20000" },
    { name: "config.drop_ppm", type: "int", initial: "0" },
    { name: "config.dup_ppm", type: "int", initial: "0" },
    duration("duration"),
  ],
  SlowNode: [node(), duration("duration"), { name: "factor", type: "int", initial: "10" }],
  Amnesia: [node(), duration("down_for")],
  LyingDisk: [node(), duration("duration")],
  DiskSnapshot: [node()],
  Rollback: [node(), duration("down_for")],
};

// A new row of `kind` at time `at` (microseconds), with the initial values.
export function newRow(kind, at) {
  const fields = {};
  for (const f of KINDS[kind]) fields[f.name] = f.initial;
  return { at: String(at), kind, fields };
}

// The same row as another kind: fields both kinds have keep their text.
export function changeKind(row, kind) {
  const next = newRow(kind, row.at);
  for (const name of Object.keys(next.fields)) {
    if (name in row.fields) next.fields[name] = row.fields[name];
  }
  return next;
}

// A fault from the wrapper (`summary.faults`: `{at, fault: {Kind: {...}}}`,
// numbers, or strings for integers too big for JavaScript) as a row.
export function toRow({ at, fault }) {
  const [kind, values] = Object.entries(fault)[0];
  if (!(kind in KINDS)) throw new Error(`unknown fault kind ${kind}`);
  const fields = {};
  for (const { name, type } of KINDS[kind]) {
    const value = name.split(".").reduce((v, key) => v?.[key], values);
    fields[name] = type === "nodes" ? value.join(", ") : String(value);
  }
  return { at: String(at), kind, fields };
}

// A typed value as JSON text: a whole number exactly as typed, anything
// else as a JSON string (which Rust then rejects by name).
function number(text) {
  const t = text.trim();
  return /^-?[0-9]+$/.test(t) ? t : JSON.stringify(t);
}

function list(text) {
  const items = text.split(/[\s,]+/).filter((s) => s !== "");
  return `[${items.map(number).join(",")}]`;
}

// The rows as the JSON text `edit_faults` takes, in row order.
export function faultsJson(rows) {
  return `[${rows.map(rowJson).join(",")}]`;
}

function rowJson({ at, kind, fields }) {
  const top = [];
  const config = [];
  for (const { name, type } of KINDS[kind]) {
    const value = type === "nodes" ? list(fields[name]) : number(fields[name]);
    if (name.startsWith("config.")) config.push(`"${name.slice(7)}":${value}`);
    else top.push(`"${name}":${value}`);
  }
  if (config.length > 0) top.unshift(`"config":{${config.join(",")}}`);
  return `{"at":${number(at)},"fault":{"${kind}":{${top.join(",")}}}}`;
}

// The index of the first trace entry where two runs differ, or null if the
// traces are the same. If one trace is the start of the other, it is the
// length of the shorter one: the first entry only one run has.
export function firstDifference(a, b) {
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; i++) {
    if (JSON.stringify(a[i]) !== JSON.stringify(b[i])) return i;
  }
  return a.length === b.length ? null : n;
}
