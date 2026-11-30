// Canvas piano roll with FL Studio-style tools. Edits are previewed locally
// as an overlay and sent to the daemon on mouse-up; the overlay is dropped
// once the daemon's state reaches the revision that applied the edit.

import { PPQ, type Ack, type CcEvent, type Clip, type Command, type Device, type NewNote, type Note } from "./protocol.ts";
import {
  BAR,
  clampPitch,
  clampVel,
  degreeOf,
  inScale,
  isBlackKey,
  moveGroup,
  noteName,
  outOfRange,
  pointInPolygon,
  quantize,
  resizeGroup,
  slice,
  snap,
  snapFloor,
  snapToScale,
  transpose,
  transposeInScale,
  voiceOverflow,
} from "./music.ts";

export type Tool = "draw" | "paint" | "select" | "slice" | "mute" | "delete";

/** What the lane under the notes shows and edits. */
export type Lane = { kind: "velocity" } | { kind: "chance" } | { kind: "cc"; cc: number; name: string };

export interface RollHost {
  clip(): Clip | null;
  send(cmd: Command): Promise<Ack>;
  rev(): number;
  grid(): number;
  tool(): Tool;
  playhead(): number | null;
  audition(pitch: number, velocity: number): void;
  status(text: string): void;
  /** Profile of the clip's device, for range shading and voice-limit flags. */
  device(): Device | null;
  /** Other tracks' clips, drawn as looping ghost notes. */
  ghosts(): { notes: Note[]; lengthTicks: number }[];
  scaleLock(): boolean;
  /** Notes being recorded into this clip right now. */
  take(): Note[] | null;
  /** The previewed AI candidate: the clip as it would be after keeping. */
  candidate(): Note[] | null;
  lane(): Lane;
}

const KEYS_W = 64;
const RULER_H = 24;
const VEL_H = 96;
const EDGE_PX = 6;

const C = {
  bg: "#1d2328",
  rowBlack: "#192025",
  rowOut: "#151a1e",
  line: "#262e34",
  beat: "#2f3940",
  bar: "#44525c",
  note: "#7fd08a",
  noteSel: "#f2a65a",
  noteMuted: "#4f5b61",
  noteBorder: "#0e1316",
  text: "#c8d2d8",
  dim: "#7d8a92",
  keyWhite: "#d9dee1",
  keyBlack: "#2a3136",
  playhead: "#ff6b6b",
  marquee: "rgba(242,166,90,0.18)",
  beyond: "rgba(0,0,0,0.35)",
  blocked: "rgba(0,0,0,0.45)",
  ghost: "#8fb4d8",
  warn: "#ff6b6b",
  take: "#ff8f8f",
  candidate: "#b59cf2",
};

type Overlay = { replace: Map<number, Note>; remove: Set<number>; add: NewNote[] };

type Drag =
  | {
      kind: "move";
      origin: Note[]; // notes being moved (id -1 = new note)
      startTick: number;
      startPitch: number;
      anchorStart: number; // start of the grabbed note, for snapping
      anchorPitch: number; // pitch of the grabbed note, for scale lock
      mode: "update" | "copy" | "create";
      dt: number;
      dp: number;
    }
  | { kind: "resize"; origin: Note[]; startTick: number; anchorEnd: number; dl: number }
  | { kind: "marquee"; x0: number; y0: number; x1: number; y1: number; additive: boolean }
  | { kind: "lasso"; pts: [number, number][]; additive: boolean }
  | { kind: "paint"; added: NewNote[]; pitch: number }
  | { kind: "erase"; ids: Set<number> }
  | { kind: "velocity"; field: "velocity" | "chance"; changes: Map<number, number> }
  | { kind: "cc"; cc: number; erase: boolean; points: Map<number, number>; last: number | null; lastV: number }
  | { kind: "pan"; x: number; y: number; scrollX: number; topPitch: number };

export class PianoRoll {
  private ctx: CanvasRenderingContext2D;
  private w = 0;
  private h = 0;
  private ppt = 0.12; // pixels per tick
  private scrollX = 0; // ticks
  private topPitch = 84;
  private keyH = 14;
  selection = new Set<number>();
  lastLength = PPQ / 4;
  private drag: Drag | null = null;
  /** A CC lane write in flight, shown until the daemon has it. */
  private ccPending: { clip: string; cc: number; events: CcEvent[] } | null = null;
  private overlay: Overlay | null = null;
  private overlayRev = Infinity; // drop overlay when state rev >= this
  private dirty = true;
  private hoverCursor = "default";
  private sized = false;

  private canvas: HTMLCanvasElement;
  private host: RollHost;

  constructor(canvas: HTMLCanvasElement, host: RollHost) {
    this.canvas = canvas;
    this.host = host;
    this.ctx = canvas.getContext("2d")!;
    new ResizeObserver(() => this.resize()).observe(canvas);
    canvas.addEventListener("pointerdown", (e) => this.down(e));
    canvas.addEventListener("pointermove", (e) => this.move(e));
    canvas.addEventListener("pointerup", (e) => this.up(e));
    canvas.addEventListener("contextmenu", (e) => e.preventDefault());
    canvas.addEventListener("wheel", (e) => this.wheel(e), { passive: false });
    const frame = () => {
      if (this.dirty || this.host.playhead() != null) this.draw();
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  }

  invalidate() {
    this.dirty = true;
  }

  /** Called on every daemon state message. */
  stateChanged() {
    if (this.overlay && this.host.rev() >= this.overlayRev) {
      this.overlay = null;
      this.overlayRev = Infinity;
    }
    const clip = this.host.clip();
    if (clip) {
      const ids = new Set(clip.notes.map((n) => n.id));
      for (const id of this.selection) if (!ids.has(id)) this.selection.delete(id);
    }
    this.dirty = true;
  }

  // ---- geometry ----

  private get gridBottom() {
    return this.h - VEL_H;
  }
  private tickToX(t: number) {
    return KEYS_W + (t - this.scrollX) * this.ppt;
  }
  private xToTick(x: number) {
    return (x - KEYS_W) / this.ppt + this.scrollX;
  }
  private pitchToY(p: number) {
    return RULER_H + (this.topPitch - p) * this.keyH;
  }
  private yToPitch(y: number) {
    return Math.max(0, Math.min(127, this.topPitch - Math.floor((y - RULER_H) / this.keyH)));
  }

  private resize() {
    const r = this.canvas.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    this.w = r.width;
    this.h = r.height;
    this.canvas.width = Math.round(r.width * dpr);
    this.canvas.height = Math.round(r.height * dpr);
    this.ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    if (!this.sized && this.h > 0) {
      this.sized = true;
      this.centerOn(60);
    }
    this.dirty = true;
  }

  // ---- notes as displayed (daemon state + local overlay) ----

  private notes(): Note[] {
    const clip = this.host.clip();
    if (!clip) return [];
    let notes = clip.notes;
    const o = this.overlay;
    if (o) {
      notes = notes.filter((n) => !o.remove.has(n.id)).map((n) => o.replace.get(n.id) ?? n);
      notes = notes.concat(o.add.map((n, i) => ({ ...n, id: -1 - i })));
    }
    const d = this.drag;
    if (d?.kind === "move") {
      const moved = this.moved(d);
      if (d.mode === "update") {
        const m = new Map(moved.map((n) => [n.id, n]));
        notes = notes.map((n) => m.get(n.id) ?? n);
      } else {
        notes = notes.concat(moved.map((n, i) => ({ ...n, id: -100 - i })));
      }
    } else if (d?.kind === "resize") {
      const m = new Map(resizeGroup(d.origin, d.dl, this.minLen()).map((n) => [n.id, n]));
      notes = notes.map((n) => m.get(n.id) ?? n);
    } else if (d?.kind === "paint") {
      notes = notes.concat(d.added.map((n, i) => ({ ...n, id: -100 - i })));
    } else if (d?.kind === "erase") {
      notes = notes.filter((n) => !d.ids.has(n.id));
    } else if (d?.kind === "velocity") {
      notes = notes.map((n) => (d.changes.has(n.id) ? { ...n, [d.field]: d.changes.get(n.id)! } : n));
    }
    return notes;
  }

  private moved(d: Extract<Drag, { kind: "move" }>): Note[] {
    const clip = this.host.clip();
    const len = clip?.lengthTicks ?? BAR;
    if (!clip || !this.host.scaleLock() || d.dp === 0) return moveGroup(d.origin, d.dt, d.dp, len);
    // Scale lock: move by scale degrees, so the group stays in key.
    const { key, scale } = clip;
    const from = degreeOf(snapToScale(d.anchorPitch, key, scale), key, scale);
    const to = degreeOf(snapToScale(clampPitch(d.anchorPitch + d.dp), key, scale), key, scale);
    const base = moveGroup(d.origin, d.dt, 0, len);
    return (to !== from && transposeInScale(base, to - from, key, scale)) || base;
  }

  private lockPitch(p: number): number {
    const clip = this.host.clip();
    return clip && this.host.scaleLock() ? snapToScale(p, clip.key, clip.scale) : p;
  }

  private minLen() {
    return Math.max(1, Math.min(this.host.grid(), PPQ / 16));
  }

  private hit(x: number, y: number): { note: Note; edge: boolean } | null {
    if (y < RULER_H || y >= this.gridBottom || x < KEYS_W) return null;
    const pitch = this.yToPitch(y);
    const tick = this.xToTick(x);
    const ns = this.notes().filter((n) => n.id >= 0 && n.pitch === pitch && tick >= n.start && tick < n.start + n.length);
    if (ns.length === 0) return null;
    const note = ns[ns.length - 1];
    const right = this.tickToX(note.start + note.length);
    return { note, edge: right - x <= EDGE_PX && right - this.tickToX(note.start) > EDGE_PX * 2 };
  }

  // ---- sending edits ----

  private async commit(cmd: Command, ov: Overlay, after?: (ack: Ack) => void) {
    this.overlay = ov;
    this.overlayRev = Infinity;
    this.dirty = true;
    const ack = await this.host.send(cmd);
    if (ack.ok && ack.rev != null) {
      this.overlayRev = ack.rev;
      if (this.host.rev() >= ack.rev) this.overlay = null;
    } else {
      this.overlay = null;
    }
    after?.(ack);
    this.dirty = true;
  }

  private clipId() {
    return this.host.clip()?.clip ?? "";
  }

  private addNotes(notes: NewNote[], select = true) {
    if (notes.length === 0) return;
    const ov: Overlay = { replace: new Map(), remove: new Set(), add: notes };
    void this.commit({ op: "addNotes", clip: this.clipId(), notes }, ov, (ack) => {
      if (select && ack.ok && ack.ids) this.selection = new Set(ack.ids);
    });
  }

  private updateNotes(notes: Note[]) {
    if (notes.length === 0) return;
    const ov: Overlay = { replace: new Map(notes.map((n) => [n.id, n])), remove: new Set(), add: [] };
    void this.commit({ op: "updateNotes", clip: this.clipId(), notes }, ov);
  }

  private deleteNotes(ids: number[]) {
    if (ids.length === 0) return;
    for (const id of ids) this.selection.delete(id);
    const ov: Overlay = { replace: new Map(), remove: new Set(ids), add: [] };
    void this.commit({ op: "deleteNotes", clip: this.clipId(), ids }, ov);
  }

  private selectedNotes(): Note[] {
    return (this.host.clip()?.notes ?? []).filter((n) => this.selection.has(n.id));
  }

  // ---- commands used by keyboard shortcuts ----

  deleteSelection() {
    this.deleteNotes([...this.selection]);
  }
  selectAll() {
    this.selection = new Set((this.host.clip()?.notes ?? []).map((n) => n.id));
    this.dirty = true;
  }
  clearSelection() {
    this.selection.clear();
    this.dirty = true;
  }
  transposeSelection(semis: number) {
    const clip = this.host.clip();
    const t =
      clip && this.host.scaleLock() && Math.abs(semis) === 1
        ? transposeInScale(this.selectedNotes(), semis, clip.key, clip.scale)
        : transpose(this.selectedNotes(), semis);
    if (t) this.updateNotes(t);
    else this.host.status("transpose would leave the MIDI range");
  }
  quantizeSelection() {
    const sel = this.selectedNotes();
    const notes = sel.length ? sel : (this.host.clip()?.notes ?? []);
    this.updateNotes(quantize(notes, this.host.grid(), this.host.clip()?.lengthTicks ?? BAR));
  }
  nudgeSelection(dir: number) {
    const clip = this.host.clip();
    if (!clip) return;
    this.updateNotes(moveGroup(this.selectedNotes(), dir * this.host.grid(), 0, clip.lengthTicks));
  }
  centerOn(pitch: number) {
    const rows = Math.floor((this.gridBottom - RULER_H) / this.keyH);
    this.topPitch = Math.min(127, Math.max(rows - 1, Math.round(pitch + rows / 2)));
    this.dirty = true;
  }

  // ---- pointer handling ----

  private down(e: PointerEvent) {
    const clip = this.host.clip();
    if (!clip) return;
    this.canvas.setPointerCapture(e.pointerId);
    const { x, y } = this.pos(e);
    const tool = this.host.tool();
    const grid = this.host.grid();

    if (e.button === 1) {
      this.drag = { kind: "pan", x, y, scrollX: this.scrollX, topPitch: this.topPitch };
      return;
    }
    // Keyboard: audition.
    if (x < KEYS_W && y >= RULER_H && y < this.gridBottom) {
      this.host.audition(this.yToPitch(y), 100);
      return;
    }
    // Lane: velocity, chance or a CC.
    if (y >= this.gridBottom) {
      const lane = this.host.lane();
      if (lane.kind === "cc") {
        this.drag = { kind: "cc", cc: lane.cc, erase: e.button === 2, points: new Map(), last: null, lastV: 0 };
        this.ccAt(x, y);
      } else {
        this.drag = { kind: "velocity", field: lane.kind, changes: new Map() };
        this.velocityAt(x, y);
      }
      return;
    }
    if (y < RULER_H) return;

    const hit = this.hit(x, y);
    const tick = this.xToTick(x);
    const pitch = this.yToPitch(y);

    // Right button deletes (drag to delete several), in every tool.
    if (e.button === 2) {
      this.drag = { kind: "erase", ids: new Set(hit ? [hit.note.id] : []) };
      this.dirty = true;
      return;
    }
    // Ctrl-drag: marquee in any tool. Select tool: marquee, or lasso with Alt.
    if (e.ctrlKey || (tool === "select" && !hit)) {
      const additive = e.shiftKey;
      if (!additive) this.selection.clear();
      this.drag = e.altKey
        ? { kind: "lasso", pts: [[x, y]], additive }
        : { kind: "marquee", x0: x, y0: y, x1: x, y1: y, additive };
      this.dirty = true;
      return;
    }

    if (tool === "delete") {
      this.drag = { kind: "erase", ids: new Set(hit ? [hit.note.id] : []) };
      return;
    }
    if (tool === "mute") {
      if (hit) {
        const targets = this.selection.has(hit.note.id) ? this.selectedNotes() : [hit.note];
        const muted = !hit.note.muted;
        this.updateNotes(targets.map((n) => ({ ...n, muted })));
      }
      return;
    }
    if (tool === "slice") {
      if (hit) {
        const cut = grid > 1 ? snap(tick, grid) : Math.round(tick);
        const parts = slice(hit.note, cut);
        if (parts) {
          const ov: Overlay = { replace: new Map([[parts[0].id, parts[0]]]), remove: new Set(), add: [parts[1]] };
          void this.commit(
            {
              op: "batch",
              cmds: [
                { op: "updateNotes", clip: clip.clip, notes: [parts[0]] },
                { op: "addNotes", clip: clip.clip, notes: [parts[1]] },
              ],
            },
            ov,
          );
        }
      }
      return;
    }

    if (hit) {
      this.host.audition(hit.note.pitch, hit.note.velocity);
      if (!this.selection.has(hit.note.id)) {
        if (!e.shiftKey || hit.edge) this.selection.clear();
        this.selection.add(hit.note.id);
      }
      const group = this.selectedNotes();
      this.lastLength = hit.note.length;
      if (hit.edge) {
        this.drag = { kind: "resize", origin: group, startTick: tick, anchorEnd: hit.note.start + hit.note.length, dl: 0 };
      } else {
        this.drag = {
          kind: "move",
          origin: group,
          startTick: tick,
          startPitch: pitch,
          anchorStart: hit.note.start,
          anchorPitch: hit.note.pitch,
          mode: e.shiftKey ? "copy" : "update",
          dt: 0,
          dp: 0,
        };
      }
      this.dirty = true;
      return;
    }

    // Empty space with draw/paint: create a note.
    this.selection.clear();
    const start = Math.max(0, Math.min(snapFloor(tick, grid), clip.lengthTicks - 1));
    const p = this.lockPitch(pitch);
    const n: NewNote = { pitch: p, start, length: this.lastLength, velocity: 100 };
    this.host.audition(p, 100);
    if (tool === "paint") {
      this.drag = { kind: "paint", added: [n], pitch: p };
    } else {
      this.drag = {
        kind: "move",
        origin: [{ ...n, id: -1 }],
        startTick: tick,
        startPitch: pitch,
        anchorStart: start,
        anchorPitch: p,
        mode: "create",
        dt: 0,
        dp: 0,
      };
    }
    this.dirty = true;
  }

  private move(e: PointerEvent) {
    const { x, y } = this.pos(e);
    const d = this.drag;
    const grid = this.host.grid();
    if (!d) {
      const hit = this.hit(x, y);
      const tool = this.host.tool();
      const cursor =
        x < KEYS_W || y < RULER_H
          ? "default"
          : y >= this.gridBottom
            ? "ns-resize"
            : hit?.edge && (tool === "draw" || tool === "paint" || tool === "select")
              ? "ew-resize"
              : hit && tool === "slice"
                ? "col-resize"
                : hit && tool !== "delete" && tool !== "mute"
                  ? "move"
                  : tool === "delete"
                    ? "not-allowed"
                    : "crosshair";
      if (cursor !== this.hoverCursor) this.canvas.style.cursor = this.hoverCursor = cursor;
      return;
    }
    const tick = this.xToTick(x);
    switch (d.kind) {
      case "pan":
        this.scrollX = Math.max(0, d.scrollX - (x - d.x) / this.ppt);
        this.topPitch = Math.max(20, Math.min(127, Math.round(d.topPitch + (y - d.y) / this.keyH)));
        break;
      case "move": {
        const rawStart = d.anchorStart + (tick - d.startTick);
        const target = grid > 1 && !e.altKey ? snap(rawStart, grid) : Math.round(rawStart);
        const dp = this.yToPitch(y) - d.startPitch;
        if (target - d.anchorStart !== d.dt || dp !== d.dp) {
          const before = d.origin.length === 1 ? this.moved(d)[0].pitch : -1;
          d.dt = target - d.anchorStart;
          d.dp = dp;
          const after = d.origin.length === 1 ? this.moved(d)[0].pitch : -1;
          if (after !== before) this.host.audition(after, d.origin[0].velocity);
        }
        break;
      }
      case "resize": {
        const rawEnd = d.anchorEnd + (tick - d.startTick);
        const end = grid > 1 && !e.altKey ? snap(rawEnd, grid) : Math.round(rawEnd);
        d.dl = end - d.anchorEnd;
        break;
      }
      case "marquee":
        d.x1 = x;
        d.y1 = y;
        break;
      case "lasso":
        d.pts.push([x, y]);
        break;
      case "paint": {
        const clip = this.host.clip();
        if (!clip) break;
        const step = Math.max(this.lastLength, grid);
        const start = snapFloor(Math.max(0, tick), step);
        if (start < clip.lengthTicks && !d.added.some((n) => n.start === start) && !this.occupied(d.pitch, start)) {
          d.added.push({ pitch: d.pitch, start, length: this.lastLength, velocity: 100 });
        }
        break;
      }
      case "erase": {
        const hit = this.hit(x, y);
        if (hit) d.ids.add(hit.note.id);
        break;
      }
      case "velocity":
        this.velocityAt(x, y);
        break;
      case "cc":
        this.ccAt(x, y);
        break;
    }
    this.dirty = true;
  }

  private occupied(pitch: number, start: number) {
    return (this.host.clip()?.notes ?? []).some((n) => n.pitch === pitch && n.start === start);
  }

  private up(e: PointerEvent) {
    const d = this.drag;
    this.drag = null;
    if (this.canvas.hasPointerCapture(e.pointerId)) this.canvas.releasePointerCapture(e.pointerId);
    if (!d) return;
    switch (d.kind) {
      case "move": {
        const moved = this.moved(d);
        if (d.mode === "create" || d.mode === "copy") {
          this.addNotes(moved.map(({ id: _id, ...n }) => n), d.mode === "copy");
        } else if (d.dt !== 0 || d.dp !== 0) {
          this.updateNotes(moved);
        }
        break;
      }
      case "resize":
        if (d.dl !== 0) {
          const r = resizeGroup(d.origin, d.dl, this.minLen());
          if (r.length === 1) this.lastLength = r[0].length;
          this.updateNotes(r);
        }
        break;
      case "marquee": {
        const [x0, x1] = [Math.min(d.x0, d.x1), Math.max(d.x0, d.x1)];
        const [y0, y1] = [Math.min(d.y0, d.y1), Math.max(d.y0, d.y1)];
        for (const n of this.host.clip()?.notes ?? []) {
          const nx0 = this.tickToX(n.start);
          const nx1 = this.tickToX(n.start + n.length);
          const ny0 = this.pitchToY(n.pitch);
          if (nx1 >= x0 && nx0 <= x1 && ny0 + this.keyH >= y0 && ny0 <= y1) this.selection.add(n.id);
        }
        break;
      }
      case "lasso":
        for (const n of this.host.clip()?.notes ?? []) {
          const cx = this.tickToX(n.start) + 2;
          const cy = this.pitchToY(n.pitch) + this.keyH / 2;
          if (pointInPolygon(cx, cy, d.pts)) this.selection.add(n.id);
        }
        break;
      case "paint":
        this.addNotes(d.added, false);
        break;
      case "erase":
        this.deleteNotes([...d.ids]);
        break;
      case "velocity": {
        const byId = new Map((this.host.clip()?.notes ?? []).map((n) => [n.id, n]));
        const notes = [...d.changes].flatMap(([id, v]) => {
          const n = byId.get(id);
          return n ? [{ ...n, [d.field]: v }] : [];
        });
        this.updateNotes(notes);
        break;
      }
      case "cc": {
        const clip = this.host.clip();
        if (!clip || !d.points.size) break;
        const events = this.ccShown(clip, d.cc);
        this.ccPending = { clip: clip.clip, cc: d.cc, events };
        void this.host.send({ op: "setCc", clip: clip.clip, cc: d.cc, events }).then(() => {
          this.ccPending = null;
          this.dirty = true;
        });
        break;
      }
      case "pan":
        break;
    }
    this.dirty = true;
  }

  /** Lane value at height `y`, 0-1. */
  private laneFrac(y: number) {
    return Math.max(0, Math.min(1, (this.h - 4 - y) / (VEL_H - 12)));
  }

  /** Draw (or with the right button, erase) CC points on the grid along the drag. */
  private ccAt(x: number, y: number) {
    const d = this.drag;
    const clip = this.host.clip();
    if (d?.kind !== "cc" || !clip) return;
    const grid = Math.max(PPQ / 16, this.host.grid());
    const t = Math.max(0, Math.min(clip.lengthTicks - 1, snapFloor(this.xToTick(x), grid)));
    const v = Math.round(this.laneFrac(y) * 127);
    // Fill the steps skipped by a fast drag, ramping between the two values.
    const from = d.last ?? t;
    const [a, b] = from <= t ? [from, t] : [t, from];
    for (let s = a; s <= b; s += grid) {
      const f = b === a ? 1 : (s - from) / (t - from);
      d.points.set(s, d.erase ? -1 : Math.round(d.last == null ? v : d.lastV + (v - d.lastV) * f));
    }
    d.last = t;
    d.lastV = v;
  }

  /** CC events for `cc` as shown: the clip's, a pending write, or the drag on top. */
  private ccShown(clip: Clip, cc: number): CcEvent[] {
    const base = this.ccPending?.clip === clip.clip && this.ccPending.cc === cc ? this.ccPending.events : clip.cc.filter((e) => e.cc === cc);
    const d = this.drag;
    if (d?.kind !== "cc" || d.cc !== cc) return base;
    const m = new Map(base.map((e) => [e.tick, e.value]));
    for (const [t, v] of d.points) {
      if (v < 0) m.delete(t);
      else m.set(t, v);
    }
    return [...m].sort((p, q) => p[0] - q[0]).map(([tick, value]) => ({ cc, tick, value }));
  }

  private velocityAt(x: number, y: number) {
    const d = this.drag;
    if (d?.kind !== "velocity") return;
    const v = d.field === "chance" ? Math.max(1, Math.round(this.laneFrac(y) * 100)) : clampVel(this.laneFrac(y) * 127);
    const clip = this.host.clip();
    if (!clip) return;
    const near = clip.notes.filter((n) => Math.abs(this.tickToX(n.start) - x) <= 4);
    const sel = near.filter((n) => this.selection.has(n.id));
    for (const n of sel.length ? sel : near) d.changes.set(n.id, v);
  }

  private wheel(e: WheelEvent) {
    e.preventDefault();
    const { x } = this.pos(e);
    if (e.ctrlKey) {
      const t = this.xToTick(x);
      this.ppt = Math.max(0.01, Math.min(2, this.ppt * (e.deltaY < 0 ? 1.15 : 1 / 1.15)));
      this.scrollX = Math.max(0, t - (x - KEYS_W) / this.ppt);
    } else if (e.altKey) {
      this.keyH = Math.max(6, Math.min(32, this.keyH + (e.deltaY < 0 ? 1 : -1)));
    } else if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      const dx = e.shiftKey ? e.deltaY : e.deltaX;
      this.scrollX = Math.max(0, this.scrollX + dx / this.ppt);
    } else {
      this.topPitch = Math.max(20, Math.min(127, this.topPitch - Math.sign(e.deltaY) * 3));
    }
    this.dirty = true;
  }

  private pos(e: MouseEvent) {
    const r = this.canvas.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  }

  // ---- drawing ----

  private draw() {
    this.dirty = false;
    const { ctx, w, h } = this;
    const clip = this.host.clip();
    ctx.fillStyle = C.bg;
    ctx.fillRect(0, 0, w, h);
    if (!clip) {
      ctx.fillStyle = C.dim;
      ctx.font = "14px system-ui, sans-serif";
      ctx.fillText("Waiting for the daemon...", KEYS_W + 16, RULER_H + 24);
      return;
    }
    const gb = this.gridBottom;
    const bottomPitch = this.yToPitch(gb - 1);

    // Rows.
    ctx.save();
    ctx.beginPath();
    ctx.rect(KEYS_W, RULER_H, w - KEYS_W, gb - RULER_H);
    ctx.clip();
    const range = this.host.device()?.noteRange ?? null;
    for (let p = this.topPitch; p >= bottomPitch; p--) {
      const y = this.pitchToY(p);
      if (range && outOfRange(p, range)) {
        ctx.fillStyle = C.rowOut;
        ctx.fillRect(KEYS_W, y, w - KEYS_W, this.keyH);
        ctx.fillStyle = C.blocked;
        ctx.fillRect(KEYS_W, y, w - KEYS_W, this.keyH);
      } else if (!inScale(p, clip.key, clip.scale)) {
        ctx.fillStyle = C.rowOut;
        ctx.fillRect(KEYS_W, y, w - KEYS_W, this.keyH);
      } else if (isBlackKey(p)) {
        ctx.fillStyle = C.rowBlack;
        ctx.fillRect(KEYS_W, y, w - KEYS_W, this.keyH);
      }
      ctx.fillStyle = p % 12 === 0 ? C.beat : C.line;
      ctx.fillRect(KEYS_W, y + this.keyH - 1, w - KEYS_W, 1);
    }
    this.drawGridLines(RULER_H, gb);
    // Beyond the clip end.
    const endX = this.tickToX(clip.lengthTicks);
    if (endX < w) {
      ctx.fillStyle = C.beyond;
      ctx.fillRect(Math.max(KEYS_W, endX), RULER_H, w - endX, gb - RULER_H);
    }

    this.drawGhosts(clip, bottomPitch);

    // Notes.
    const notes = this.notes();
    const device = this.host.device();
    const over = device ? voiceOverflow(notes, device.voices) : new Set<number>();
    const cand = this.host.candidate();
    // While a candidate is previewed the clip's own notes step back.
    const dim = cand ? 0.3 : 1;
    ctx.font = `${Math.min(11, this.keyH - 3)}px system-ui, sans-serif`;
    ctx.textBaseline = "middle";
    for (const n of notes) {
      const x0 = this.tickToX(n.start);
      const x1 = this.tickToX(n.start + n.length);
      if (x1 < KEYS_W || x0 > w || n.pitch > this.topPitch || n.pitch < bottomPitch) continue;
      const y = this.pitchToY(n.pitch);
      const sel = this.selection.has(n.id) || n.id <= -100;
      // Notes that only sometimes play are fainter.
      ctx.globalAlpha = (0.55 + (n.velocity / 127) * 0.45) * dim * (0.35 + 0.65 * ((n.chance ?? 100) / 100));
      ctx.fillStyle = n.muted ? C.noteMuted : sel ? C.noteSel : C.note;
      ctx.fillRect(x0 + 0.5, y + 0.5, Math.max(2, x1 - x0 - 1), this.keyH - 1);
      ctx.globalAlpha = dim;
      const bad = !n.muted && (over.has(n.id) || (range != null && outOfRange(n.pitch, range)));
      ctx.strokeStyle = bad ? C.warn : C.noteBorder;
      ctx.lineWidth = bad ? 2 : 1;
      ctx.strokeRect(x0 + 0.5, y + 0.5, Math.max(2, x1 - x0 - 1), this.keyH - 1);
      ctx.lineWidth = 1;
      if (x1 - x0 > 26 && this.keyH >= 10) {
        ctx.fillStyle = C.noteBorder;
        ctx.fillText(noteName(n.pitch), x0 + 4, y + this.keyH / 2);
      }
      ctx.globalAlpha = 1;
    }

    // AI candidate preview.
    for (const n of cand ?? []) {
      const x0 = this.tickToX(n.start);
      const x1 = this.tickToX(n.start + n.length);
      if (n.muted || x1 < KEYS_W || x0 > w || n.pitch > this.topPitch || n.pitch < bottomPitch) continue;
      const y = this.pitchToY(n.pitch);
      ctx.globalAlpha = 0.35 + (n.velocity / 127) * 0.4;
      ctx.fillStyle = C.candidate;
      ctx.fillRect(x0 + 0.5, y + 0.5, Math.max(2, x1 - x0 - 1), this.keyH - 1);
      ctx.globalAlpha = 1;
      ctx.strokeStyle = C.candidate;
      ctx.strokeRect(x0 + 0.5, y + 0.5, Math.max(2, x1 - x0 - 1), this.keyH - 1);
    }

    // Notes being recorded.
    for (const n of this.host.take() ?? []) {
      const x0 = this.tickToX(n.start);
      const x1 = this.tickToX(n.start + n.length);
      if (x1 < KEYS_W || x0 > w || n.pitch > this.topPitch || n.pitch < bottomPitch) continue;
      ctx.fillStyle = C.take;
      ctx.fillRect(x0 + 0.5, this.pitchToY(n.pitch) + 0.5, Math.max(2, x1 - x0 - 1), this.keyH - 1);
    }

    // Marquee / lasso.
    const d = this.drag;
    if (d?.kind === "marquee") {
      ctx.fillStyle = C.marquee;
      ctx.strokeStyle = C.noteSel;
      const rx = Math.min(d.x0, d.x1);
      const ry = Math.min(d.y0, d.y1);
      ctx.fillRect(rx, ry, Math.abs(d.x1 - d.x0), Math.abs(d.y1 - d.y0));
      ctx.strokeRect(rx + 0.5, ry + 0.5, Math.abs(d.x1 - d.x0), Math.abs(d.y1 - d.y0));
    } else if (d?.kind === "lasso" && d.pts.length > 1) {
      ctx.fillStyle = C.marquee;
      ctx.strokeStyle = C.noteSel;
      ctx.beginPath();
      ctx.moveTo(d.pts[0][0], d.pts[0][1]);
      for (const [px, py] of d.pts) ctx.lineTo(px, py);
      ctx.closePath();
      ctx.fill();
      ctx.stroke();
    }
    ctx.restore();

    this.drawVelocity(notes, clip);
    this.drawRuler(clip);
    this.drawKeys(clip, bottomPitch);
    this.drawPlayhead(clip);
  }

  /** Other tracks' notes, looped at their own clip length (polymeter shows). */
  private drawGhosts(clip: Clip, bottomPitch: number) {
    const { ctx, w } = this;
    const right = Math.min(w, this.tickToX(clip.lengthTicks));
    ctx.fillStyle = C.ghost;
    ctx.strokeStyle = C.ghost;
    for (const g of this.host.ghosts()) {
      const len = g.lengthTicks;
      if (len <= 0) continue;
      for (let k = Math.max(0, Math.floor(this.scrollX / len) - 1); this.tickToX(k * len) < right; k++) {
        for (const n of g.notes) {
          if (n.muted || n.pitch > this.topPitch || n.pitch < bottomPitch) continue;
          const x0 = this.tickToX(k * len + n.start);
          const x1 = Math.min(right, this.tickToX(k * len + n.start + n.length));
          if (x1 < KEYS_W || x0 >= right) continue;
          const y = this.pitchToY(n.pitch);
          ctx.globalAlpha = 0.16;
          ctx.fillRect(x0 + 0.5, y + 0.5, Math.max(2, x1 - x0 - 1), this.keyH - 1);
          ctx.globalAlpha = 0.5;
          ctx.strokeRect(x0 + 0.5, y + 0.5, Math.max(2, x1 - x0 - 1), this.keyH - 1);
        }
      }
    }
    ctx.globalAlpha = 1;
  }

  private drawGridLines(y0: number, y1: number) {
    const { ctx, w } = this;
    const grid = this.host.grid();
    // Pick the finest line spacing that stays >= 8 px apart.
    let step = grid > 1 ? grid : PPQ / 4;
    while (step * this.ppt < 8) step *= 2;
    const first = Math.floor(this.scrollX / step) * step;
    for (let t = first; this.tickToX(t) < w; t += step) {
      const x = Math.round(this.tickToX(t)) + 0.5;
      if (x < KEYS_W) continue;
      ctx.fillStyle = t % BAR === 0 ? C.bar : t % PPQ === 0 ? C.beat : C.line;
      ctx.fillRect(x, y0, 1, y1 - y0);
    }
  }

  private drawVelocity(notes: Note[], clip: Clip) {
    const { ctx, w, h } = this;
    const top = this.gridBottom;
    ctx.fillStyle = "#14191c";
    ctx.fillRect(0, top, w, VEL_H);
    ctx.fillStyle = C.bar;
    ctx.fillRect(0, top, w, 1);
    ctx.save();
    ctx.beginPath();
    ctx.rect(KEYS_W, top, w - KEYS_W, VEL_H);
    ctx.clip();
    this.drawGridLines(top + 1, h);
    const endX = this.tickToX(clip.lengthTicks);
    if (endX < w) {
      ctx.fillStyle = C.beyond;
      ctx.fillRect(Math.max(KEYS_W, endX), top, w - endX, VEL_H);
    }
    const lane = this.host.lane();
    if (lane.kind === "cc") {
      this.drawCc(clip, lane.cc, top);
      ctx.restore();
      this.laneLabel(`CC ${lane.cc} ${lane.name}`, top);
      return;
    }
    const chance = lane.kind === "chance";
    for (const n of notes) {
      const x = this.tickToX(n.start);
      if (x < KEYS_W - 4 || x > w) continue;
      const bh = chance ? ((n.chance ?? 100) / 100) * (VEL_H - 12) : (n.velocity / 127) * (VEL_H - 12);
      const sel = this.selection.has(n.id) || n.id <= -100;
      ctx.fillStyle = n.muted ? C.noteMuted : sel ? C.noteSel : C.note;
      ctx.fillRect(x, h - 4 - bh, 2, bh);
      ctx.beginPath();
      ctx.arc(x + 1, h - 4 - bh, 3, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
    this.laneLabel(chance ? "Chance %" : "Velocity", top);
  }

  private laneLabel(text: string, top: number) {
    const { ctx } = this;
    ctx.fillStyle = C.dim;
    ctx.font = "11px system-ui, sans-serif";
    ctx.textBaseline = "top";
    let line = "";
    let y = top + 8;
    // Wrap into the keyboard column.
    for (const word of text.split(" ")) {
      if (ctx.measureText(`${line} ${word}`).width > KEYS_W - 12 && line) {
        ctx.fillText(line, 8, y);
        y += 13;
        line = word;
      } else line = line ? `${line} ${word}` : word;
    }
    ctx.fillText(line, 8, y);
  }

  /** A CC lane: values hold until the next point, looping like the clip. */
  private drawCc(clip: Clip, cc: number, top: number) {
    const { ctx, w, h } = this;
    const events = this.ccShown(clip, cc);
    const yOf = (v: number) => h - 4 - (v / 127) * (VEL_H - 12);
    if (!events.length) {
      ctx.fillStyle = C.dim;
      ctx.font = "11px system-ui, sans-serif";
      ctx.textBaseline = "middle";
      ctx.fillText("Drag to draw values on the grid; right-drag erases", KEYS_W + 10, top + VEL_H / 2);
      return;
    }
    ctx.strokeStyle = C.ghost;
    ctx.fillStyle = "rgba(143,180,216,0.15)";
    ctx.beginPath();
    // Before the first point the last value carries over from the previous loop.
    let v = events[events.length - 1].value;
    ctx.moveTo(KEYS_W, yOf(v));
    for (const e of events) {
      const x = this.tickToX(e.tick);
      ctx.lineTo(x, yOf(v));
      ctx.lineTo(x, yOf(e.value));
      v = e.value;
    }
    const endX = Math.min(w, this.tickToX(clip.lengthTicks));
    ctx.lineTo(endX, yOf(v));
    ctx.stroke();
    ctx.lineTo(endX, h - 4);
    ctx.lineTo(KEYS_W, h - 4);
    ctx.closePath();
    ctx.fill();
    ctx.fillStyle = C.ghost;
    for (const e of events) {
      const x = this.tickToX(e.tick);
      if (x < KEYS_W - 4 || x > w) continue;
      ctx.beginPath();
      ctx.arc(x, yOf(e.value), 2.5, 0, Math.PI * 2);
      ctx.fill();
    }
  }

  private drawRuler(clip: Clip) {
    const { ctx, w } = this;
    ctx.fillStyle = "#12171a";
    ctx.fillRect(0, 0, w, RULER_H);
    ctx.font = "11px system-ui, sans-serif";
    ctx.textBaseline = "middle";
    let barStep = 1;
    while (barStep * BAR * this.ppt < 40) barStep *= 2;
    const firstBar = Math.floor(this.scrollX / BAR);
    for (let b = firstBar; this.tickToX(b * BAR) < w; b++) {
      const x = this.tickToX(b * BAR);
      if (x < KEYS_W - 1) continue;
      ctx.fillStyle = C.bar;
      ctx.fillRect(Math.round(x), RULER_H - 8, 1, 8);
      if (b % barStep === 0) {
        ctx.fillStyle = b * BAR < clip.lengthTicks ? C.text : C.dim;
        ctx.fillText(String(b + 1), x + 4, RULER_H / 2);
      }
    }
    const endX = this.tickToX(clip.lengthTicks);
    if (endX >= KEYS_W && endX <= w) {
      ctx.fillStyle = C.noteSel;
      ctx.fillRect(Math.round(endX) - 1, 0, 2, RULER_H);
    }
    ctx.fillStyle = C.bar;
    ctx.fillRect(0, RULER_H - 1, w, 1);
  }

  private drawKeys(clip: Clip, bottomPitch: number) {
    const { ctx } = this;
    ctx.save();
    ctx.beginPath();
    ctx.rect(0, RULER_H, KEYS_W, this.gridBottom - RULER_H);
    ctx.clip();
    ctx.font = `${Math.min(10, this.keyH - 3)}px system-ui, sans-serif`;
    ctx.textBaseline = "middle";
    const range = this.host.device()?.noteRange ?? null;
    for (let p = this.topPitch; p >= bottomPitch; p--) {
      const y = this.pitchToY(p);
      const black = isBlackKey(p);
      ctx.fillStyle = black ? C.keyBlack : C.keyWhite;
      ctx.fillRect(0, y, KEYS_W, this.keyH);
      if (range && outOfRange(p, range)) {
        ctx.fillStyle = C.blocked;
        ctx.fillRect(0, y, KEYS_W, this.keyH);
      }
      ctx.fillStyle = "#9aa4aa";
      ctx.fillRect(0, y + this.keyH - 1, KEYS_W, 1);
      if (inScale(p, clip.key, clip.scale)) {
        ctx.fillStyle = C.note;
        ctx.fillRect(KEYS_W - 4, y + 1, 3, this.keyH - 2);
      }
      if (p % 12 === 0 && this.keyH >= 9) {
        ctx.fillStyle = "#30393f";
        ctx.fillText(noteName(p), 6, y + this.keyH / 2);
      }
    }
    ctx.restore();
    ctx.fillStyle = "#12171a";
    ctx.fillRect(0, 0, KEYS_W, RULER_H);
  }

  private drawPlayhead(clip: Clip) {
    const tick = this.host.playhead();
    if (tick == null) return;
    const x = this.tickToX(tick % clip.lengthTicks);
    if (x < KEYS_W || x > this.w) return;
    this.ctx.fillStyle = C.playhead;
    this.ctx.fillRect(Math.round(x), 0, 2, this.h);
  }
}
