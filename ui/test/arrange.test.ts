import { test } from "node:test";
import assert from "node:assert/strict";
import { clipPlayhead, duplicateAfter, inRect, movePlacements, nextClipId, resizePlacements, sanitizeId, songEnd } from "../src/arrange.ts";
import type { Placement, Project, Track } from "../src/protocol.ts";

const BAR = 3840;
const track = (id: string): Track => ({ id, name: id, device: "generic", port: "", channel: 1, clip: "c", mute: false, solo: false, swing: 50 });
const tracks = [track("a"), track("b"), track("c")];
const pl = (id: number, t: string, start: number, length = BAR): Placement => ({ id, track: t, clip: "c", start, length });

test("songEnd rounds up to a bar", () => {
  assert.equal(songEnd([]), BAR);
  assert.equal(songEnd([pl(1, "a", BAR, 100)]), BAR * 2);
});

test("movePlacements clamps time and lanes for the whole group", () => {
  const sel = [pl(1, "a", BAR), pl(2, "b", BAR * 2)];
  assert.deepEqual(movePlacements(sel, -BAR * 5, 0, tracks).map((p) => p.start), [0, BAR]);
  assert.deepEqual(movePlacements(sel, 0, 5, tracks).map((p) => p.track), ["b", "c"]);
  assert.deepEqual(movePlacements(sel, 0, -1, tracks).map((p) => p.track), ["a", "b"]);
});

test("resize keeps a minimum", () => {
  assert.deepEqual(resizePlacements([pl(1, "a", 0)], -BAR * 2, 240).map((p) => p.length), [240]);
});

test("duplicateAfter copies the group a whole number of bars later", () => {
  const d = duplicateAfter([pl(1, "a", 0, BAR + 100), pl(2, "b", BAR, BAR)]);
  assert.deepEqual(d.map((p) => [p.id, p.track, p.start]), [[0, "a", BAR * 2], [0, "b", BAR * 3]]);
});

test("inRect finds overlapping placements on the lanes", () => {
  const ps = [pl(1, "a", 0), pl(2, "b", BAR), pl(3, "c", BAR * 3)];
  assert.deepEqual(inRect(ps, tracks, BAR * 2, BAR / 2, 2, 0).map((p) => p.id), [1, 2]);
});

test("clip ids", () => {
  assert.equal(sanitizeId(" Bass Line #1 "), "bass-line-1");
  assert.equal(nextClipId(["bass", "bass-2"], "bass"), "bass-3");
  assert.equal(nextClipId(["clip-1"], "clip-1"), "clip-2");
  assert.equal(nextClipId([], "!!"), "clip-2");
});

test("clipPlayhead finds the placement under the song position", () => {
  const p = {
    placements: [pl(1, "a", BAR * 2, BAR * 2)],
    clips: { c: { lengthTicks: BAR } },
  } as unknown as Project;
  assert.equal(clipPlayhead(p, "a", "c", BAR * 3 + 10), 10);
  assert.equal(clipPlayhead(p, "a", "c", BAR), null);
  assert.equal(clipPlayhead(p, "b", "c", BAR * 3), null);
});
