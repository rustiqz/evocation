import test from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_WORKBENCH,
  enterSecret,
  keepNodeInRange,
  matchesFilter,
  resolveTheme,
  selectNode,
  selectTab,
  toggleTheme,
} from "./static/workbench.js";

test("workbench tabs accept only known panes", () => {
  const hunt = selectTab(DEFAULT_WORKBENCH, "left", "hunt");
  assert.equal(hunt.leftTab, "hunt");
  assert.equal(selectTab(hunt, "left", "unknown"), hunt);
  assert.equal(selectTab(hunt, "right", "messages").rightTab, "messages");
});

test("node selection remains within the current cluster", () => {
  const selected = selectNode(DEFAULT_WORKBENCH, 4, 5);
  assert.equal(selected.node, 4);
  assert.equal(selectNode(selected, 5, 5), selected);
  assert.equal(keepNodeInRange(selected, 3).node, 2);
});

test("typing boo toggles candlelight without retaining the secret", () => {
  let state = DEFAULT_WORKBENCH;
  for (const key of "xboo") state = enterSecret(state, key);
  assert.equal(state.candlelight, true);
  assert.equal(state.boo, "");
  for (const key of "BOO") state = enterSecret(state, key);
  assert.equal(state.candlelight, false);
});

test("theme follows the system until an explicit choice is stored", () => {
  assert.equal(resolveTheme(null, false), "dark");
  assert.equal(resolveTheme(null, true), "light");
  assert.equal(resolveTheme("light", false), "light");
  assert.equal(resolveTheme("dark", true), "dark");
  assert.equal(resolveTheme("other", true), "light");
  assert.equal(toggleTheme("dark"), "light");
});

test("event filter matches all case-insensitive terms", () => {
  assert.equal(matchesFilter("#577 n0 State commit 5", "N0 commit"), true);
  assert.equal(matchesFilter("#577 n0 State commit 5", "n4 commit"), false);
  assert.equal(matchesFilter("anything", "  "), true);
});
