import { test } from "node:test";
import assert from "node:assert/strict";
import { CARRIERS, GLOBAL_FIELDS, OP_FIELDS, freqLabel, getParam, globalParam, initVoice, opParam, patchId, setParam, voiceName } from "../src/patch.ts";

test("parameter numbers match the DX7 (and daemon/src/dx7.rs)", () => {
  assert.equal(OP_FIELDS.length, 21);
  assert.equal(GLOBAL_FIELDS.length, 19);
  assert.equal(opParam(0, 16), 121, "OP1 output level");
  assert.equal(opParam(5, 16), 16, "OP6 output level");
  assert.equal(globalParam(8), 134, "algorithm");
  assert.equal(CARRIERS.length, 32);
  assert.deepEqual(CARRIERS[31], [1, 2, 3, 4, 5, 6]);
});

test("get and set by parameter number, clamped", () => {
  const v = initVoice();
  assert.equal(getParam(v, 121), 99);
  assert.equal(getParam(v, 16), 0);
  let w = setParam(v, opParam(2, 2), 40); // OP3 EG R3
  assert.deepEqual(w.operators[2].egRates, [99, 99, 40, 99]);
  assert.deepEqual(v.operators[2].egRates, [99, 99, 99, 99], "original untouched");
  w = setParam(w, 134, 99);
  assert.equal(w.algorithm, 31);
  w = setParam(w, globalParam(5), 70); // pitch EG L2
  assert.deepEqual(w.pitchEgLevels, [50, 70, 50, 50]);
  assert.equal(setParam(w, opParam(0, 20), -4).operators[0].detune, 0);
});

test("frequency labels", () => {
  const op = initVoice().operators[0];
  assert.equal(freqLabel(op), "1.00");
  assert.equal(freqLabel({ ...op, freqCoarse: 0 }), "0.50");
  assert.equal(freqLabel({ ...op, freqCoarse: 3, freqFine: 50 }), "4.50");
  assert.equal(freqLabel({ ...op, oscMode: 1, freqCoarse: 2, freqFine: 0 }), "100 Hz");
  assert.equal(freqLabel({ ...op, oscMode: 1, freqCoarse: 3, freqFine: 0 }), "1.00 kHz");
});

test("names and ids", () => {
  assert.equal(voiceName("E.PIANO 1 long ✓"), "E.PIANO 1 ");
  assert.equal(patchId(["e-piano-1"], "E.PIANO 1"), "e-piano-1-2");
  assert.equal(patchId([], "!!"), "patch");
});
