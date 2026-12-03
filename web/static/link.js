// Shareable links (R7.6, design 21): the run on show, kept in the URL's hash.
//
//   #app=raft-kv&variant=correct&seed=7&swarm=1&t=1500000
//   #app=raft-kv&variant=figure-8&file=figure-8&t=2161000
//
// A pure module: no DOM, so web/link.test.mjs can test it in Node. The page
// parses the hash once the app and scenario lists are loaded, and writes it
// back after every run and cursor move.
//
// A link, parsed or to be written:
//   { app, variant, swarm, seed, file, t }
//   app, variant: names from list_apps
//   swarm:        the "Swarm mode" checkbox (it only changes what a seed means)
//   seed:         a decimal string (seeds are u64; JavaScript numbers are not)
//                 or null
//   file:         a gallery scenario's `name` or null; never with `seed`
//   t:            the cursor, in microseconds of virtual time, or null (the
//                 page then lands where a run normally lands)
//
// Opening a link must never give a broken page. Every value that is missing,
// malformed or unknown falls back to its default and adds a line to
// `problems`, which the page shows.

const KEYS = ["app", "variant", "seed", "file", "swarm", "t"];
const U64_MAX = 18446744073709551615n;

// The link of a fresh page: the first app, its first (default) variant,
// nothing run.
export function defaultLink(catalogue) {
  const app = catalogue.apps[0];
  return { app: app.name, variant: app.variants[0], swarm: false, seed: null, file: null, t: null };
}

// The hash for `link`, with the leading "#". Keys in a fixed order; `t`
// only with a seed or a file, `swarm` only when on.
export function formatLink({ app, variant, swarm, seed, file, t }) {
  const parts = [["app", app], ["variant", variant]];
  if (seed !== null) parts.push(["seed", seed]);
  else if (file !== null) parts.push(["file", file]);
  if (swarm) parts.push(["swarm", "1"]);
  if (t !== null && (seed !== null || file !== null)) parts.push(["t", String(t)]);
  return "#" + parts.map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("&");
}

// Parse `hash` (with or without its "#") against what this build of the site
// knows: catalogue = { apps: [{ name, variants }], scenarios: [{ app,
// variant, name }] }. Returns { link, problems }; `link` is always valid.
export function parseLink(hash, catalogue) {
  const link = defaultLink(catalogue);
  const problems = [];
  const text = hash.startsWith("#") ? hash.slice(1) : hash;
  if (text === "") return { link, problems };

  // Each key at most once; anything else is reported and ignored.
  const given = new Map(); // key -> every value given for it
  for (const [key, value] of new URLSearchParams(text)) {
    if (!KEYS.includes(key)) problems.push(`unknown key "${key}", ignored`);
    else given.set(key, [...(given.get(key) ?? []), value]);
  }
  const values = new Map();
  for (const [key, all] of given) {
    if (all.length > 1) problems.push(`"${key}" is given more than once, ignored`);
    else values.set(key, all[0]);
  }
  const get = (key) => values.get(key);

  // swarm: "1" or "0".
  const swarm = get("swarm");
  if (swarm === "1") link.swarm = true;
  else if (swarm !== undefined && swarm !== "0") problems.push(`swarm must be 1 or 0, not "${swarm}"; swarm mode is off`);

  // The source: a seed or a gallery file, not both.
  let seed = get("seed");
  let file = get("file");
  if (seed !== undefined && file !== undefined) {
    problems.push("a link has a seed or a file, not both; neither is run");
    seed = file = undefined;
  }
  if (seed !== undefined) {
    const raw = seed;
    seed = parseSeed(raw);
    if (seed === null) problems.push(`seed must be a whole number from 0 to ${U64_MAX}, not "${raw}"; nothing is run`);
  }

  const app = get("app");
  const variant = get("variant");
  if (file !== undefined) {
    // A gallery file names its own app and variant.
    const item = catalogue.scenarios.find((s) => s.name === file);
    if (!item) {
      problems.push(`unknown scenario file "${file}"; nothing is run`);
    } else {
      if ((app !== undefined && app !== item.app) || (variant !== undefined && variant !== item.variant)) {
        problems.push(`scenario ${item.name} belongs to ${item.app} (${item.variant}); that is used`);
      }
      if (link.swarm) {
        problems.push("swarm mode applies to seeds, not scenario files; it is off");
        link.swarm = false;
      }
      Object.assign(link, { app: item.app, variant: item.variant, file: item.name });
    }
  } else {
    // A seed means nothing without a known app and variant: if either is
    // bad, the page shows the defaults and runs nothing.
    let known = true;
    const chosen = app === undefined ? catalogue.apps[0] : catalogue.apps.find((a) => a.name === app);
    if (!chosen) {
      problems.push(`unknown app "${app}"; showing ${link.app}`);
      known = false;
    } else {
      link.app = chosen.name;
      link.variant = chosen.variants[0];
      if (variant !== undefined && !chosen.variants.includes(variant)) {
        problems.push(`unknown variant "${variant}" of ${chosen.name}; showing ${link.variant}`);
        known = false;
      } else if (variant !== undefined) {
        link.variant = variant;
      }
    }
    if (typeof seed === "string") {
      if (known) link.seed = seed;
      else problems.push(`seed ${seed} is not run`);
    }
  }

  // t: microseconds, only meaningful with something to run.
  const t = get("t");
  if (t !== undefined && (link.seed !== null || link.file !== null)) {
    if (/^[0-9]{1,15}$/.test(t)) link.t = Number(t);
    else problems.push(`t must be a time in whole microseconds, not "${t}"; ignored`);
  }
  return { link, problems };
}

// A u64 seed as its canonical decimal string ("007" -> "7"), or null.
function parseSeed(text) {
  if (!/^[0-9]{1,20}$/.test(text)) return null;
  const n = BigInt(text);
  return n <= U64_MAX ? n.toString() : null;
}
