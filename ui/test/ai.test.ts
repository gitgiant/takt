import { test } from "node:test";
import assert from "node:assert/strict";
import { parseBars, parseRange, problem } from "../src/ai.ts";
import type { AiRequest, Clip, Track } from "../src/protocol.ts";

test("parseBars reads bars and ranges", () => {
  assert.deepEqual(parseBars(""), []);
  assert.deepEqual(parseBars("1, 3-4"), [1, 3, 4]);
  assert.deepEqual(parseBars("4-2 2"), [2, 3, 4]);
  assert.throws(() => parseBars("0"));
  assert.throws(() => parseBars("a"));
  assert.throws(() => parseBars("5", 4));
});

test("parseRange wants one stretch", () => {
  assert.equal(parseRange(" "), null);
  assert.deepEqual(parseRange("2"), [2, 2]);
  assert.deepEqual(parseRange("3-2"), [2, 3]);
  assert.throws(() => parseRange("1, 3"));
});

const clip: Clip = { clip: "a", device: "generic", lengthTicks: 3840, key: "C", scale: "major", bpm: 120, notes: [], cc: [] };
const track = (id: string, c: string): Track => ({ id, name: id, device: "generic", port: "", channel: 1, clip: c, mute: false, solo: false, swing: 50 });
const req = (r: Partial<AiRequest>): AiRequest => ({
  clip: "a", action: "vary", prompt: "", amount: 0.5, selection: [], count: 3, followUp: false,
  locks: { scale: false, rhythm: false, pitch: false, bars: [], notes: [] }, ...r,
});

test("problem mirrors the daemon's refusals", () => {
  const tracks = [track("t1", "a"), track("t2", "b")];
  assert.equal(problem(req({}), clip, tracks), null);
  assert.match(problem(req({ action: "generate" }), clip, tracks)!, /describe/);
  assert.equal(problem(req({ action: "generate", prompt: "bass" }), clip, tracks), null);
  assert.match(problem(req({ action: "counter", targetTrack: "t1" }), clip, tracks)!, /different/);
  assert.equal(problem(req({ action: "counter", targetTrack: "t2" }), clip, tracks), null);
  const both = { scale: false, rhythm: true, pitch: true, bars: [], notes: [] };
  assert.match(problem(req({ locks: both }), clip, tracks)!, /nothing to change/);
  const rhythm = { ...both, pitch: false };
  assert.match(problem(req({ locks: rhythm }), clip, tracks)!, /need notes/);
});
