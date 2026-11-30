import { test } from "node:test";
import assert from "node:assert/strict";
import { chordStamp, euclid, euclidNotes, humanize, invert, randomNotes, retrograde, rng, rotate, setChance, strum } from "../src/tools.ts";
import type { Note } from "../src/protocol.ts";

const n = (id: number, pitch: number, start: number, length = 240): Note => ({ id, pitch, start, length, velocity: 100 });
const C_MAJOR = { key: "C", scale: "major", lock: false };

test("euclid spreads pulses evenly", () => {
  const s = (p: boolean[]) => p.map((x) => (x ? "x" : ".")).join("");
  assert.equal(s(euclid(3, 8)), "x..x..x.");
  assert.equal(s(euclid(5, 8)), "x.xx.xx.");
  assert.equal(s(euclid(4, 16)), "x...x...x...x...");
  assert.equal(s(euclid(3, 8, 1)), "..x..x.x");
  assert.equal(s(euclid(0, 4)), "....");
  assert.deepEqual(euclid(3, 0), []);
  const e = euclidNotes({ pulses: 3, steps: 8, rotation: 0, step: 240, pitch: 36, velocity: 110, gate: 0.5 }, 3840);
  assert.deepEqual(e.add.map((x) => x.start), [0, 720, 1440, 1920, 2640, 3360]);
  assert.equal(e.add[0].length, 120);
});

test("invert mirrors; with the lock it stays in key", () => {
  assert.deepEqual(invert([n(1, 60, 0), n(2, 64, 0), n(3, 67, 0)], C_MAJOR).update.map((x) => x.pitch), [67, 63, 60]);
  assert.deepEqual(invert([n(1, 60, 0), n(2, 64, 0), n(3, 67, 0)], { ...C_MAJOR, lock: true }).update.map((x) => x.pitch), [67, 64, 60]);
  assert.deepEqual(invert([n(1, 60, 0), n(2, 62, 0), n(3, 67, 0)], { ...C_MAJOR, lock: true }).update.map((x) => x.pitch), [67, 65, 60]);
});

test("retrograde, rotate, strum", () => {
  assert.deepEqual(retrograde([n(1, 60, 0, 240), n(2, 62, 480, 480)]).update.map((x) => x.start), [720, 0]);
  assert.deepEqual(rotate([n(1, 60, 3600)], 480, 3840).update[0].start, 240);
  assert.deepEqual(rotate([n(1, 60, 0)], -240, 3840).update[0].start, 3600);
  const s = strum([n(1, 64, 0, 960), n(2, 60, 0, 960), n(3, 72, 960)], 30, false, 3840).update;
  assert.deepEqual(s.map((x) => [x.pitch, x.start, x.length]), [[60, 0, 960], [64, 30, 930]]);
});

test("chord stamp in key and by interval", () => {
  assert.deepEqual(chordStamp([n(1, 62, 0)], "triad", "C", "major").add.map((x) => x.pitch), [65, 69]);
  assert.deepEqual(chordStamp([n(1, 60, 0), n(2, 67, 0)], "power", "C", "major").add.map((x) => x.pitch), [74], "no duplicate on an existing note");
});

test("humanize and random are seeded", () => {
  const a = humanize([n(1, 60, 480)], 20, 10, 3840, 7).update[0];
  assert.deepEqual(humanize([n(1, 60, 480)], 20, 10, 3840, 7).update[0], a);
  assert.ok(Math.abs(a.start - 480) <= 20 && Math.abs(a.velocity - 100) <= 10);
  const r = randomNotes({ density: 0.5, lo: 60, hi: 72, step: 240, key: "C", scale: "major", seed: 3, gate: 1 }, 3840).add;
  assert.ok(r.length > 2 && r.length < 16);
  assert.ok(r.every((x) => [60, 62, 64, 65, 67, 69, 71, 72].includes(x.pitch)));
  const x = rng(1);
  assert.ok(x() !== x());
});

test("chance is 1-100", () => {
  assert.deepEqual(setChance([n(1, 60, 0)], 0).update[0].chance, 1);
  assert.deepEqual(setChance([n(1, 60, 0)], 250).update[0].chance, 100);
});
