import assert from "node:assert/strict";
import test from "node:test";

import { initialTheme, nextTheme } from "./static/theme.js";

test("the first visit follows the preferred color scheme", () => {
  assert.equal(initialTheme(null, true), "light");
  assert.equal(initialTheme(null, false), "dark");
});

test("a saved valid theme overrides the preferred color scheme", () => {
  assert.equal(initialTheme("dark", true), "dark");
  assert.equal(initialTheme("light", false), "light");
  assert.equal(initialTheme("unknown", true), "light");
});

test("the theme toggle switches between light and dark", () => {
  assert.equal(nextTheme("light"), "dark");
  assert.equal(nextTheme("dark"), "light");
});
