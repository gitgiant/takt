// Playlist logic without the canvas: snapping, moving, resizing and
// duplicating placements, clip ids, and where a clip's playhead is.

import { BAR } from "./music.ts";
import { PPQ, type Placement, type Project, type Track } from "./protocol.ts";

export const PL_SNAPS = [
  { label: "Bar", ticks: BAR },
  { label: "Beat", ticks: PPQ },
  { label: "1/16", ticks: PPQ / 4 },
  { label: "None", ticks: 1 },
];

/** Longest song, as in the daemon: 1024 bars. */
export const MAX_SONG = BAR * 1024;

export const snapTick = (t: number, grid: number) => Math.max(0, Math.round(t / grid) * grid);
export const floorTick = (t: number, grid: number) => Math.max(0, Math.floor(t / grid) * grid);

/** End of the last placement rounded up to a bar, at least one bar. */
export function songEnd(placements: Placement[]): number {
  const end = Math.max(0, ...placements.map((p) => p.start + p.length));
  return Math.max(1, Math.ceil(end / BAR)) * BAR;
}

/**
 * Move a group by `dt` ticks and `dLane` lanes, clamped so every placement
 * stays at or after 0 and on an existing lane.
 */
export function movePlacements(sel: Placement[], dt: number, dLane: number, tracks: Track[]): Placement[] {
  if (!sel.length) return [];
  const lanes = sel.map((p) => tracks.findIndex((t) => t.id === p.track));
  const minStart = Math.min(...sel.map((p) => p.start));
  const maxEnd = Math.max(...sel.map((p) => p.start + p.length));
  const t = Math.max(-minStart, Math.min(MAX_SONG - maxEnd, dt));
  const lo = Math.min(...lanes);
  const hi = Math.max(...lanes);
  const l = lo < 0 ? 0 : Math.max(-lo, Math.min(tracks.length - 1 - hi, dLane));
  return sel.map((p, i) => ({
    ...p,
    start: p.start + t,
    track: lanes[i] < 0 ? p.track : tracks[lanes[i] + l].id,
  }));
}

/** Change lengths by `dl`, keeping each at least `min`. */
export function resizePlacements(sel: Placement[], dl: number, min: number): Placement[] {
  return sel.map((p) => ({ ...p, length: Math.max(min, Math.min(MAX_SONG - p.start, p.length + dl)) }));
}

/** Copies of the group placed right after it (Ctrl+B), without ids. */
export function duplicateAfter(sel: Placement[]): Placement[] {
  if (!sel.length) return [];
  const start = Math.min(...sel.map((p) => p.start));
  const end = Math.max(...sel.map((p) => p.start + p.length));
  const span = Math.ceil((end - start) / BAR) * BAR || end - start;
  return sel.filter((p) => p.start + span + p.length <= MAX_SONG).map((p) => ({ ...p, id: 0, start: p.start + span }));
}

/** Placements overlapping ticks [t0, t1) on lanes lane0..lane1. */
export function inRect(ps: Placement[], tracks: Track[], t0: number, t1: number, lane0: number, lane1: number): Placement[] {
  const [a, b] = [Math.min(t0, t1), Math.max(t0, t1)];
  const [la, lb] = [Math.min(lane0, lane1), Math.max(lane0, lane1)];
  return ps.filter((p) => {
    const lane = tracks.findIndex((t) => t.id === p.track);
    return lane >= la && lane <= lb && p.start < b && p.start + p.length > a;
  });
}

/** Lowercase a-z, 0-9, '-' and '_', as the daemon accepts for ids. */
export function sanitizeId(s: string): string {
  return s
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 64);
}

/** A free id like `bass-2` from `bass` or `bass-1`. */
export function nextClipId(existing: Iterable<string>, base: string): string {
  const taken = new Set(existing);
  const stem = sanitizeId(base).replace(/-\d+$/, "") || "clip";
  for (let n = 2; ; n++) {
    const id = `${stem}-${n}`;
    if (!taken.has(id)) return id;
  }
}

/**
 * Where `clip` is playing on `track` at song position `pos`: ticks into the
 * clip, or null when no placement of it covers `pos`.
 */
export function clipPlayhead(p: Project, track: string, clip: string, pos: number): number | null {
  const x = p.placements.find((x) => x.track === track && x.clip === clip && pos >= x.start && pos < x.start + x.length);
  const len = p.clips[clip]?.lengthTicks;
  return x && len ? (pos - x.start) % len : null;
}
