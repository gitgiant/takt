// Offline generative tools (no API): transform the selection (or the whole
// clip) or generate notes. Each returns an edit applied as one undo step.

import { clampPitch, clampVel, pitchOfDegree, degreeOf, snapToScale } from "./music.ts";
import type { NewNote, Note } from "./protocol.ts";

export interface Edit {
  /** Changed notes, same ids. */
  update: Note[];
  add: NewNote[];
  remove: number[];
}

const none = (): Edit => ({ update: [], add: [], remove: [] });

/** Small seeded PRNG (mulberry32), so a seed gives the same result again. */
export function rng(seed: number): () => number {
  let a = seed >>> 0 || 1;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export interface Scale {
  key: string;
  scale: string;
  /** Keep results in key. */
  lock: boolean;
}

/** Mirror pitches around the middle of their range (in scale with the lock). */
export function invert(notes: Note[], s: Scale): Edit {
  if (!notes.length) return none();
  const lo = Math.min(...notes.map((n) => n.pitch));
  const hi = Math.max(...notes.map((n) => n.pitch));
  if (s.lock) {
    const dlo = degreeOf(snapToScale(lo, s.key, s.scale), s.key, s.scale);
    const dhi = degreeOf(snapToScale(hi, s.key, s.scale), s.key, s.scale);
    return {
      ...none(),
      update: notes.map((n) => ({ ...n, pitch: clampPitch(pitchOfDegree(dlo + dhi - degreeOf(snapToScale(n.pitch, s.key, s.scale), s.key, s.scale), s.key, s.scale)) })),
    };
  }
  return { ...none(), update: notes.map((n) => ({ ...n, pitch: clampPitch(lo + hi - n.pitch) })) };
}

/** Play the notes backwards within the span they cover. */
export function retrograde(notes: Note[]): Edit {
  if (!notes.length) return none();
  const a = Math.min(...notes.map((n) => n.start));
  const b = Math.max(...notes.map((n) => n.start + n.length));
  return { ...none(), update: notes.map((n) => ({ ...n, start: Math.max(0, a + b - n.start - n.length) })) };
}

/** Shift notes by `ticks` (negative: earlier), wrapping around the clip. */
export function rotate(notes: Note[], ticks: number, clipLen: number): Edit {
  return { ...none(), update: notes.map((n) => ({ ...n, start: (((n.start + ticks) % clipLen) + clipLen) % clipLen })) };
}

/** Random timing (+-`timing` ticks) and velocity (+-`velocity`) offsets. */
export function humanize(notes: Note[], timing: number, velocity: number, clipLen: number, seed: number): Edit {
  const r = rng(seed);
  const off = (amt: number) => Math.round((r() * 2 - 1) * amt);
  return {
    ...none(),
    update: notes.map((n) => ({
      ...n,
      start: Math.max(0, Math.min(clipLen - 1, n.start + off(timing))),
      velocity: clampVel(n.velocity + off(velocity)),
    })),
  };
}

/** Spread notes that start together, `ticks` apart, low to high (or high to low). */
export function strum(notes: Note[], ticks: number, down: boolean, clipLen: number): Edit {
  const byStart = new Map<number, Note[]>();
  for (const n of notes) byStart.set(n.start, [...(byStart.get(n.start) ?? []), n]);
  const update: Note[] = [];
  for (const group of byStart.values()) {
    if (group.length < 2) continue;
    group.sort((a, b) => (down ? b.pitch - a.pitch : a.pitch - b.pitch));
    group.forEach((n, i) => {
      const start = Math.min(clipLen - 1, n.start + i * ticks);
      // Keep the end where it was, so the chord still releases together.
      update.push({ ...n, start, length: Math.max(1, n.start + n.length - start) });
    });
  }
  return { ...none(), update };
}

export const CHORDS: { id: string; label: string; inScale: boolean; steps: number[] }[] = [
  { id: "triad", label: "Triad in key", inScale: true, steps: [2, 4] },
  { id: "seventh", label: "7th in key", inScale: true, steps: [2, 4, 6] },
  { id: "sus", label: "Sus4 in key", inScale: true, steps: [3, 4] },
  { id: "major", label: "Major", inScale: false, steps: [4, 7] },
  { id: "minor", label: "Minor", inScale: false, steps: [3, 7] },
  { id: "power", label: "Power (5th)", inScale: false, steps: [7] },
  { id: "octave", label: "Octave", inScale: false, steps: [12] },
];

/** Stack a chord on each note: scale degrees above it, or fixed intervals. */
export function chordStamp(notes: Note[], chord: string, key: string, scale: string): Edit {
  const c = CHORDS.find((x) => x.id === chord);
  if (!c) return none();
  const add: NewNote[] = [];
  const taken = new Set(notes.map((n) => `${n.start}:${n.pitch}`));
  for (const n of notes) {
    const root = degreeOf(snapToScale(n.pitch, key, scale), key, scale);
    for (const s of c.steps) {
      const pitch = c.inScale ? pitchOfDegree(root + s, key, scale) : n.pitch + s;
      if (pitch > 127 || taken.has(`${n.start}:${pitch}`)) continue;
      taken.add(`${n.start}:${pitch}`);
      add.push({ pitch, start: n.start, length: n.length, velocity: clampVel(n.velocity * 0.9) });
    }
  }
  return { ...none(), add };
}

/** Euclidean rhythm (Bjorklund): `pulses` hits spread over `steps`, rotated left. */
export function euclid(pulses: number, steps: number, rotation = 0): boolean[] {
  if (steps <= 0) return [];
  const k = Math.max(0, Math.min(steps, Math.round(pulses)));
  let a: number[][] = Array.from({ length: k }, () => [1]);
  let b: number[][] = Array.from({ length: steps - k }, () => [0]);
  while (b.length > 1 && a.length > 0) {
    const m = Math.min(a.length, b.length);
    const joined = a.slice(0, m).map((x, i) => x.concat(b[i]));
    const rest = a.length > m ? a.slice(m) : b.slice(m);
    a = joined;
    b = rest;
  }
  const out = [...a.flat(), ...b.flat()].map((x) => x === 1);
  const r = ((Math.round(rotation) % steps) + steps) % steps;
  return out.map((_, i) => out[(i + r) % steps]);
}

export interface EuclidOpts {
  pulses: number;
  steps: number;
  rotation: number;
  /** Ticks per step. */
  step: number;
  pitch: number;
  velocity: number;
  /** Note length as a fraction of a step. */
  gate: number;
}

/** Euclidean hits repeated over the clip. */
export function euclidNotes(o: EuclidOpts, clipLen: number): Edit {
  const pattern = euclid(o.pulses, o.steps, o.rotation);
  const add: NewNote[] = [];
  const len = Math.max(1, Math.round(o.step * o.gate));
  for (let t = 0, i = 0; t < clipLen; t += o.step, i++) {
    if (pattern[i % pattern.length]) add.push({ pitch: clampPitch(o.pitch), start: t, length: len, velocity: clampVel(i % pattern.length === 0 ? o.velocity : o.velocity * 0.85) });
  }
  return { ...none(), add };
}

export interface RandomOpts {
  /** Chance (0-1) of a note on each step. */
  density: number;
  lo: number;
  hi: number;
  step: number;
  key: string;
  scale: string;
  seed: number;
  /** Note length in steps. */
  gate: number;
}

/** Random notes in key and range, one step grid at a time. */
export function randomNotes(o: RandomOpts, clipLen: number): Edit {
  const r = rng(o.seed);
  const [lo, hi] = [Math.min(o.lo, o.hi), Math.max(o.lo, o.hi)];
  const pool: number[] = [];
  for (let p = lo; p <= hi; p++) if (snapToScale(p, o.key, o.scale) === p) pool.push(p);
  if (!pool.length) return none();
  const add: NewNote[] = [];
  for (let t = 0; t < clipLen; t += o.step) {
    if (r() >= o.density) continue;
    add.push({ pitch: pool[Math.floor(r() * pool.length)], start: t, length: Math.max(1, Math.round(o.step * o.gate)), velocity: clampVel(70 + r() * 50) });
  }
  return { ...none(), add };
}

/** Per-step probability: each note plays this percent of the times round. */
export function setChance(notes: Note[], chance: number): Edit {
  const c = Math.max(1, Math.min(100, Math.round(chance)));
  return { ...none(), update: notes.map((n) => ({ ...n, chance: c })) };
}
