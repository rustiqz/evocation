// Side by side (R7.4, design 21): the same scenario run on two variants.
// Pure functions, tested in web/side.test.mjs; app.js draws the result.

import { firstDifference } from "./faults.js";
import { indexAt } from "./model.js";

// Compare the traces `a` (the run on show) and `b` (the other variant).
// `differs` is the first entry index where they differ, or null if they are
// the same. `markA` and `markB` are the entries to mark on each side: the
// difference itself, or a trace's last entry if the difference lies past
// its end (one trace is the start of the other).
export function compareRuns(a, b) {
  const differs = firstDifference(a, b);
  if (differs === null) return { differs, markA: null, markB: null };
  return { differs, markA: Math.min(differs, a.length - 1), markB: Math.min(differs, b.length - 1) };
}

// The entry of the other trace to show next to entry `index` (at virtual
// time `time`) of the run on show. Up to the difference it is the same
// index: before it the traces are the same entry for entry, and at it both
// windows show where they part. After it, it is the last entry at or before
// that time (0 if there is none).
export function alignedIndex(differs, index, other, time) {
  if (differs === null || index <= differs) return Math.min(index, other.length - 1);
  return Math.max(0, indexAt(other, time));
}
