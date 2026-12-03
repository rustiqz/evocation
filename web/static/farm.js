// The hunt farm's results, for the playground's farm panel (design 22, R8.3).
//
// No DOM here, so web/farm.test.mjs can test it in Node. The page calls
// `loadFarm(fetch)` once and draws what it returns.
//
// The live data is fetched from the data repository with a 5 s timeout. If
// that fails in any way (no network, an HTTP error, not JSON, or not the
// shape below), the bundled snapshot web/static/farm-snapshot.json is used
// and marked as such. If even that fails, the result is null: the panel says
// the data is unavailable and the rest of the page works as before.

export const FARM_URL = "https://raw.githubusercontent.com/rustiqz/evocation-data/main/farm.json";
export const SNAPSHOT_URL = "./farm-snapshot.json";
export const TIMEOUT_MS = 5000;

// GET `url` as JSON, giving up after `timeoutMs`.
async function getJson(fetchFn, url, timeoutMs) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  try {
    const response = await fetchFn(url, { signal: controller.signal, cache: "no-cache" });
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    return await response.json();
  } finally {
    clearTimeout(timer);
  }
}

// { farm, snapshot, error } or null. `farm` is checked by `validFarm`.
// `snapshot` is true when the bundled copy is shown; `error` then says why
// the live data was not used.
export async function loadFarm(fetchFn, { timeoutMs = TIMEOUT_MS, url = FARM_URL, snapshotUrl = SNAPSHOT_URL } = {}) {
  let error;
  try {
    return { farm: validFarm(await getJson(fetchFn, url, timeoutMs)), snapshot: false, error: null };
  } catch (e) {
    error = e.name === "AbortError" ? `no answer within ${timeoutMs / 1000} s` : String(e.message ?? e);
  }
  try {
    return { farm: validFarm(await getJson(fetchFn, snapshotUrl, timeoutMs)), snapshot: true, error };
  } catch {
    return null;
  }
}

const isCount = (n) => Number.isSafeInteger(n) && n >= 0;
const isTime = (t) => typeof t === "string" && !Number.isNaN(Date.parse(t));
const isName = (s) => typeof s === "string" && s.length > 0 && s.length <= 100;

// `value` if it has the shape design 22 gives farm.json, else throw. Fields
// the panel does not use are not checked.
export function validFarm(value) {
  const bad = (what) => {
    throw new Error(`farm.json: ${what}`);
  };
  if (typeof value !== "object" || value === null) bad("not an object");
  if (!isTime(value.updated_at)) bad("no updated_at");
  if (!Array.isArray(value.variants)) bad("no variants");
  for (const v of value.variants) {
    if (!isName(v?.app) || !isName(v?.variant)) bad("a variant without app or variant");
    if (!isCount(v.seeds_searched) || !isCount(v.failures)) bad(`${v.app} ${v.variant}: bad counts`);
    if (typeof v.by_invariant !== "object" || v.by_invariant === null) bad(`${v.app} ${v.variant}: no by_invariant`);
    if (!Object.values(v.by_invariant).every(isCount)) bad(`${v.app} ${v.variant}: bad by_invariant`);
    if (!Array.isArray(v.recent_finds)) bad(`${v.app} ${v.variant}: no recent_finds`);
    for (const f of v.recent_finds) {
      if (!isCount(f?.seed) || !isName(f.invariant) || !isTime(f.at)) bad(`${v.app} ${v.variant}: bad find`);
    }
  }
  return value;
}

// "updated 12 min ago" for an RFC 3339 time, as of `now` (milliseconds).
export function age(time, now) {
  const minutes = Math.max(0, Math.floor((now - Date.parse(time)) / 60_000));
  if (minutes < 1) return "updated just now";
  if (minutes < 60) return `updated ${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 48) return `updated ${hours} h ago`;
  return `updated ${Math.floor(hours / 24)} days ago`;
}

// Each variant's newest find, newest first: [{ app, variant, seed,
// invariant, at }]. One per variant, so the variant that hunted last does not
// fill the list.
export function recentFinds(farm) {
  const finds = farm.variants
    .filter((v) => v.recent_finds.length > 0)
    .map((v) => ({ app: v.app, variant: v.variant, ...v.recent_finds[0] }));
  finds.sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  return finds.map(({ app, variant, seed, invariant, at }) => ({ app, variant, seed, invariant, at }));
}
