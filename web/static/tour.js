// The guided tour of a gallery story (R7.5, design 21). Pure, tested in
// web/link.test.mjs.
//
// A gallery file's comment is: the title, the expected outcome, then one
// line per step that starts with its time, floored to the millisecond:
// "2.161 s: n1 crashes ...". Every such step is a tour stop.

// "2.161 s: ..." -> 2161000 (microseconds); null if the line has no time.
export function stepTime(line) {
  const m = /^(\d+)\.(\d{3}) s: /.exec(line);
  return m ? Number(m[1]) * 1e6 + Number(m[2]) * 1e3 : null;
}

// The steps of a comment: [{ line, time }], time null for an untimed line.
export function storySteps(comment) {
  return comment.slice(2).map((line) => ({ line, time: stepTime(line) }));
}

// The entry a stop at `time` shows: the first one at or after it, or the
// last entry if the trace ends first.
export function entryForStop(entries, time) {
  const at = entries.findIndex((e) => e.time >= time);
  return at === -1 ? entries.length - 1 : at;
}
