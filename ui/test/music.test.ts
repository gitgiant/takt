import { test } from "node:test";
import assert from "node:assert/strict";
import {
  degreeOf,
  inScale,
  moveGroup,
  noteName,
  pitchOfDegree,
  pointInPolygon,
  quantize,
  slice,
  snap,
  snapFloor,
  snapToScale,
  transpose,
  transposeInScale,
  voiceOverflow,
} from "../src/music.ts";

const n = (id: number, pitch: number, start: number, length = 240) => ({ id, pitch, start, length, velocity: 100 });

test("snap", () => {
  assert.equal(snap(250, 240), 240);
  assert.equal(snap(370, 240), 480);
  assert.equal(snapFloor(479, 240), 240);
});

test("scales and names", () => {
  assert.equal(noteName(60), "C4");
  assert.equal(noteName(69), "A4");
  assert.ok(inScale(62, "D", "dorian"));
  assert.ok(inScale(71, "D", "dorian")); // B natural
  assert.ok(!inScale(70, "D", "dorian"));
  assert.ok(inScale(70, "Bb", "major"));
});

test("transpose refuses to leave the MIDI range", () => {
  assert.deepEqual(transpose([n(1, 60, 0)], 12)![0].pitch, 72);
  assert.equal(transpose([n(1, 120, 0)], 12), null);
});

test("slice", () => {
  const [l, r] = slice(n(1, 60, 0, 480), 240)!;
  assert.equal(l.length, 240);
  assert.deepEqual(r, { pitch: 60, start: 240, length: 240, velocity: 100 });
  assert.equal(slice(n(1, 60, 0, 480), 0), null);
  assert.equal(slice(n(1, 60, 0, 480), 480), null);
});

test("moveGroup keeps the group inside the clip and range", () => {
  const g = [n(1, 60, 0), n(2, 64, 960)];
  const left = moveGroup(g, -500, 0, 3840);
  assert.deepEqual(left.map((x) => x.start), [0, 960]);
  const right = moveGroup(g, 5000, 100, 3840);
  assert.deepEqual(right.map((x) => x.start), [2879, 3839]);
  assert.deepEqual(right.map((x) => x.pitch), [123, 127]);
});

test("quantize", () => {
  const q = quantize([n(1, 60, 130, 200), n(2, 60, 3830)], 240, 3840, true);
  assert.deepEqual(q.map((x) => [x.start, x.length]), [[240, 240], [3600, 240]]);
});

test("pointInPolygon", () => {
  const sq: [number, number][] = [[0, 0], [10, 0], [10, 10], [0, 10]];
  assert.ok(pointInPolygon(5, 5, sq));
  assert.ok(!pointInPolygon(15, 5, sq));
});

test("scale lock: snap, degrees, diatonic transpose", () => {
  assert.equal(snapToScale(61, "C", "major"), 60); // C# -> C (tie goes down)
  assert.equal(snapToScale(66, "C", "major"), 65); // F# -> F
  assert.equal(snapToScale(70, "C", "minor pentatonic"), 70);
  assert.equal(snapToScale(68, "C", "minor pentatonic"), 67); // Ab -> G
  assert.equal(pitchOfDegree(degreeOf(60, "C", "major"), "C", "major"), 60);
  assert.equal(degreeOf(62, "C", "major") - degreeOf(60, "C", "major"), 1);
  assert.equal(degreeOf(72, "C", "major") - degreeOf(60, "C", "major"), 7);
  // E up a third in C major is G; B up a step is C.
  assert.deepEqual(transposeInScale([n(1, 64, 0), n(2, 71, 0)], 2, "C", "major")!.map((x) => x.pitch), [67, 74]);
  assert.deepEqual(transposeInScale([n(1, 71, 0)], 1, "C", "major")!.map((x) => x.pitch), [72]);
  assert.deepEqual(transposeInScale([n(1, 62, 0)], -1, "D", "dorian")!.map((x) => x.pitch), [60]);
  assert.equal(transposeInScale([n(1, 127, 0)], 1, "C", "chromatic"), null);
});

test("voiceOverflow flags notes beyond the voice limit", () => {
  const mono = [n(1, 40, 0, 600), n(2, 43, 480, 480), n(3, 40, 960, 240), n(4, 48, 960, 240)];
  assert.deepEqual([...voiceOverflow(mono, 1)], [2, 4]);
  // Same pitch retriggers its own voice.
  assert.deepEqual([...voiceOverflow([n(1, 60, 0, 960), n(2, 60, 480, 240)], 1)], []);
  const chord = [0, 3, 7, 10, 14].map((d, i) => n(i + 1, 60 + d, 0, 960));
  assert.deepEqual([...voiceOverflow(chord, 4)], [5]);
  assert.deepEqual([...voiceOverflow([{ ...n(1, 60, 0), muted: true }, n(2, 62, 0)], 1)], []);
});
