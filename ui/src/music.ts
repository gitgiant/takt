// Pure helpers: grid, scales and note edits. No DOM.

import { PPQ, type Note } from "./protocol.ts";

export const BAR = PPQ * 4;

export const SNAPS: { label: string; ticks: number }[] = [
  { label: "None", ticks: 1 },
  { label: "1/64", ticks: PPQ / 16 },
  { label: "1/32", ticks: PPQ / 8 },
  { label: "1/32T", ticks: PPQ / 12 },
  { label: "1/16", ticks: PPQ / 4 },
  { label: "1/16T", ticks: PPQ / 6 },
  { label: "1/8", ticks: PPQ / 2 },
  { label: "1/8T", ticks: PPQ / 3 },
  { label: "1/4", ticks: PPQ },
  { label: "1/2", ticks: PPQ * 2 },
  { label: "Bar", ticks: BAR },
];

/** Round to the nearest grid line. */
export function snap(tick: number, grid: number): number {
  return Math.round(tick / grid) * grid;
}
/** Grid line at or before `tick`. */
export function snapFloor(tick: number, grid: number): number {
  return Math.floor(tick / grid) * grid;
}

export const KEYS = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

export const SCALES: Record<string, number[]> = {
  major: [0, 2, 4, 5, 7, 9, 11],
  minor: [0, 2, 3, 5, 7, 8, 10],
  dorian: [0, 2, 3, 5, 7, 9, 10],
  phrygian: [0, 1, 3, 5, 7, 8, 10],
  lydian: [0, 2, 4, 6, 7, 9, 11],
  mixolydian: [0, 2, 4, 5, 7, 9, 10],
  locrian: [0, 1, 3, 5, 6, 8, 10],
  "harmonic minor": [0, 2, 3, 5, 7, 8, 11],
  "melodic minor": [0, 2, 3, 5, 7, 9, 11],
  "major pentatonic": [0, 2, 4, 7, 9],
  "minor pentatonic": [0, 3, 5, 7, 10],
  blues: [0, 3, 5, 6, 7, 10],
  chromatic: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
};

export function keyIndex(key: string): number {
  const flats: Record<string, string> = { Db: "C#", Eb: "D#", Gb: "F#", Ab: "G#", Bb: "A#" };
  const i = KEYS.indexOf(flats[key] ?? key);
  return i < 0 ? 0 : i;
}

export function inScale(pitch: number, key: string, scale: string): boolean {
  const steps = SCALES[scale] ?? SCALES.chromatic;
  return steps.includes((((pitch - keyIndex(key)) % 12) + 12) % 12);
}

export function isBlackKey(pitch: number): boolean {
  return [1, 3, 6, 8, 10].includes(pitch % 12);
}

/** C4 = 60, FL Studio naming. */
export function noteName(pitch: number): string {
  return `${KEYS[pitch % 12]}${Math.floor(pitch / 12) - 1}`;
}

export const clampPitch = (p: number) => Math.max(0, Math.min(127, p));
export const clampVel = (v: number) => Math.max(1, Math.min(127, Math.round(v)));

/** Transpose notes; refuses (returns null) if any note would leave 0-127. */
export function transpose(notes: Note[], semis: number): Note[] | null {
  const out = notes.map((n) => ({ ...n, pitch: n.pitch + semis }));
  return out.every((n) => n.pitch >= 0 && n.pitch <= 127) ? out : null;
}

/** Split a note at `tick`; null if the cut is not strictly inside it. */
export function slice(n: Note, tick: number): [Note, Omit<Note, "id">] | null {
  if (tick <= n.start || tick >= n.start + n.length) return null;
  const left = { ...n, length: tick - n.start };
  const { id: _id, ...rest } = n;
  const right = { ...rest, start: tick, length: n.start + n.length - tick };
  return [left, right];
}

/**
 * Move/resize/copy a group of notes by a delta, clamped so the whole group
 * stays inside the clip and the MIDI range (the group keeps its shape).
 */
export function moveGroup(notes: Note[], dTick: number, dPitch: number, clipLen: number): Note[] {
  if (notes.length === 0) return [];
  const minStart = Math.min(...notes.map((n) => n.start));
  const maxStart = Math.max(...notes.map((n) => n.start));
  const minP = Math.min(...notes.map((n) => n.pitch));
  const maxP = Math.max(...notes.map((n) => n.pitch));
  const dt = Math.max(-minStart, Math.min(clipLen - 1 - maxStart, dTick));
  const dp = Math.max(-minP, Math.min(127 - maxP, dPitch));
  return notes.map((n) => ({ ...n, start: n.start + dt, pitch: n.pitch + dp }));
}

export function resizeGroup(notes: Note[], dLen: number, minLen: number): Note[] {
  return notes.map((n) => ({ ...n, length: Math.max(minLen, n.length + dLen) }));
}

/** Quantize note starts (and optionally ends) to the grid. */
export function quantize(notes: Note[], grid: number, clipLen: number, ends = false): Note[] {
  return notes.map((n) => {
    const snapped = snap(n.start, grid);
    const start = Math.min(snapped, snapFloor(clipLen - 1, grid));
    const length = ends ? Math.max(grid, snap(n.start + n.length, grid) - snapped) : n.length;
    return { ...n, start, length };
  });
}

/** Even-odd point-in-polygon, for lasso selection. */
export function pointInPolygon(x: number, y: number, poly: [number, number][]): boolean {
  let inside = false;
  for (let i = 0, j = poly.length - 1; i < poly.length; j = i++) {
    const [xi, yi] = poly[i];
    const [xj, yj] = poly[j];
    if (yi > y !== yj > y && x < ((xj - xi) * (y - yi)) / (yj - yi) + xi) inside = !inside;
  }
  return inside;
}

// ---- scale lock ----

function steps(scale: string): number[] {
  return SCALES[scale] ?? SCALES.chromatic;
}

/** Nearest pitch in the scale; ties go down. */
export function snapToScale(pitch: number, key: string, scale: string): number {
  for (let d = 0; d < 12; d++) {
    if (pitch - d >= 0 && inScale(pitch - d, key, scale)) return pitch - d;
    if (d > 0 && pitch + d <= 127 && inScale(pitch + d, key, scale)) return pitch + d;
  }
  return pitch;
}

/** Scale degree index of an in-scale pitch, counted from pitch 0 upward. */
export function degreeOf(pitch: number, key: string, scale: string): number {
  const s = steps(scale);
  const rel = pitch - keyIndex(key);
  const oct = Math.floor(rel / 12);
  const pc = ((rel % 12) + 12) % 12;
  let i = s.findIndex((x) => x >= pc);
  if (i < 0) i = s.length - 1;
  if (s[i] > pc) i -= 1; // out-of-scale pitches count as the degree below
  return oct * s.length + i;
}

export function pitchOfDegree(degree: number, key: string, scale: string): number {
  const s = steps(scale);
  const oct = Math.floor(degree / s.length);
  const i = ((degree % s.length) + s.length) % s.length;
  return keyIndex(key) + oct * 12 + s[i];
}

/** Move by scale degrees (diatonic transpose); null if any note leaves 0-127. */
export function transposeInScale(notes: Note[], degrees: number, key: string, scale: string): Note[] | null {
  const out = notes.map((n) => ({
    ...n,
    pitch: pitchOfDegree(degreeOf(snapToScale(n.pitch, key, scale), key, scale) + degrees, key, scale),
  }));
  return out.every((n) => n.pitch >= 0 && n.pitch <= 127) ? out : null;
}

// ---- device limits ----

/**
 * Notes that start while the device already has every voice busy (the note
 * the synth would steal for, or drop). Same-pitch retriggers reuse their
 * voice. Muted notes take no voice. Mirrors `profile::fit_notes` in the daemon.
 */
export function voiceOverflow(notes: Note[], voices: number): Set<number> {
  const sorted = notes.filter((n) => !n.muted).sort((a, b) => a.start - b.start || a.pitch - b.pitch || a.id - b.id);
  const over = new Set<number>();
  let active: Note[] = [];
  for (const n of sorted) {
    active = active.filter((a) => a.start + a.length > n.start && a.pitch !== n.pitch);
    if (active.length >= voices) over.add(n.id);
    active.push(n);
  }
  return over;
}

export function outOfRange(pitch: number, range: [number, number]): boolean {
  return pitch < range[0] || pitch > range[1];
}
