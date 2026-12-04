// Pure state helpers for the workbench shell. DOM wiring stays in app.js.

export const DEFAULT_WORKBENCH = Object.freeze({
  leftTab: "scenarios",
  rightTab: "events",
  node: 0,
  boo: "",
  candlelight: false,
});

const LEFT_TABS = new Set(["scenarios", "hunt", "farm", "faults"]);
const RIGHT_TABS = new Set(["events", "messages"]);

export function selectTab(state, side, tab) {
  if (side === "left" && LEFT_TABS.has(tab)) return { ...state, leftTab: tab };
  if (side === "right" && RIGHT_TABS.has(tab)) return { ...state, rightTab: tab };
  return state;
}

export function selectNode(state, node, count) {
  const next = Number(node);
  if (!Number.isInteger(next) || next < 0 || next >= count) return state;
  return { ...state, node: next };
}

export function keepNodeInRange(state, count) {
  if (count <= 0) return { ...state, node: 0 };
  return state.node < count ? state : { ...state, node: count - 1 };
}

export function enterSecret(state, key) {
  if (typeof key !== "string" || key.length !== 1) return state;
  const boo = `${state.boo}${key.toLowerCase()}`.slice(-3);
  if (boo === "boo") return { ...state, boo: "", candlelight: !state.candlelight };
  return { ...state, boo };
}

export function resolveTheme(saved, prefersLight = false) {
  if (saved === "light" || saved === "dark") return saved;
  return prefersLight ? "light" : "dark";
}

export function toggleTheme(theme) {
  return theme === "light" ? "dark" : "light";
}

export function matchesFilter(text, query) {
  const words = String(query).toLocaleLowerCase().trim().split(/\s+/).filter(Boolean);
  const haystack = String(text).toLocaleLowerCase();
  return words.every((word) => haystack.includes(word));
}
