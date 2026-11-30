// Song playlist: one lane per track, clips placed and looped over time,
// markers and a loop region in the ruler. FL Studio conventions: click an
// empty lane to place the track's current clip, drag to move (Shift copies),
// drag the right edge to loop longer, right-click deletes, Ctrl-drag selects.
// Edits are previewed locally and sent on mouse-up, as in the piano roll.

import { MAX_SONG, duplicateAfter, floorTick, inRect, movePlacements, resizePlacements, snapTick, songEnd } from "./arrange.ts";
import { BAR } from "./music.ts";
import { PPQ, type Ack, type Clip, type Command, type Marker, type Placement, type Project, type Track } from "./protocol.ts";

export interface PlaylistHost {
  project(): Project | null;
  send(cmd: Command): Promise<Ack>;
  rev(): number;
  /** The track the editor shows. */
  track(): Track | null;
  /** Show this track's clip in the piano roll (selects the track too). */
  openClip(track: string, clip: string): void;
  selectTrack(track: string): void;
  /** Change only the given fields of a track. */
  editTrack(id: string, patch: Partial<Omit<Track, "id">>): void;
  grid(): number;
  /** Song position while the song plays, else null. */
  songPos(): number | null;
  /** Where Space starts the song. */
  playFrom(): number;
  setPlayFrom(tick: number): void;
  status(text: string, error?: boolean): void;
  /** The playlist was clicked: keyboard shortcuts go to it. */
  activate(): void;
  /** Written song sections not kept yet, drawn as ghosts over the lanes. */
  ghosts?(): { placements: Placement[]; clips: Record<string, Clip> } | null;
}

const HEAD_W = 132;
const MARK_H = 16;
const RULER_H = 38;
const EDGE_PX = 6;

const C = {
  bg: "#1d2328",
  laneAlt: "#1a2025",
  line: "#262e34",
  beat: "#2a333a",
  bar: "#44525c",
  text: "#c8d2d8",
  dim: "#7d8a92",
  head: "#161b1f",
  headSel: "#232b30",
  accent: "#f2a65a",
  playhead: "#ff6b6b",
  loop: "rgba(127,208,138,0.10)",
  loopEdge: "#7fd08a",
  marker: "#8fb4d8",
  marquee: "rgba(242,166,90,0.18)",
  beyond: "rgba(0,0,0,0.25)",
};

/** One hue per lane so clips read as tracks. */
const HUES = [140, 30, 205, 280, 350, 55, 175, 245];

type Drag =
  | { kind: "move"; origin: Placement[]; x0: number; lane0: number; dt: number; dl: number; copy: boolean; moved: boolean }
  | { kind: "resize"; origin: Placement[]; x0: number; dl: number }
  | { kind: "erase"; ids: Set<number> }
  | { kind: "marquee"; x0: number; y0: number; x1: number; y1: number; additive: boolean }
  | { kind: "ruler"; t0: number; t1: number; moved: boolean }
  | { kind: "marker"; marker: Marker; x0: number; tick: number; moved: boolean }
  | { kind: "pan"; x: number; y: number; scrollX: number; scrollY: number };

export class Playlist {
  private ctx: CanvasRenderingContext2D;
  private w = 0;
  private h = 0;
  private ppt = 0.02; // pixels per tick
  private scrollX = 0;
  private scrollY = 0; // pixels
  private laneH = 40;
  selection = new Set<number>();
  private drag: Drag | null = null;
  /** Local edit shown until the daemon's state reaches `rev`. */
  private pending: { rev: number; placements: Placement[] } | null = null;
  private dirty = true;
  private canvas: HTMLCanvasElement;
  private host: PlaylistHost;

  constructor(canvas: HTMLCanvasElement, host: PlaylistHost) {
    this.canvas = canvas;
    this.host = host;
    this.ctx = canvas.getContext("2d")!;
    new ResizeObserver(() => this.resize()).observe(canvas);
    canvas.addEventListener("pointerdown", (e) => this.down(e));
    canvas.addEventListener("pointermove", (e) => this.move(e));
    canvas.addEventListener("pointerup", (e) => this.up(e));
    canvas.addEventListener("dblclick", (e) => this.dblclick(e));
    canvas.addEventListener("contextmenu", (e) => e.preventDefault());
    canvas.addEventListener("wheel", (e) => this.wheel(e), { passive: false });
    const frame = () => {
      if (this.dirty || this.host.songPos() != null) this.draw();
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  }

  invalidate() {
    this.dirty = true;
  }

  stateChanged() {
    if (this.pending && this.host.rev() >= this.pending.rev) this.pending = null;
    const ids = new Set(this.host.project()?.placements.map((p) => p.id) ?? []);
    for (const id of this.selection) if (!ids.has(id)) this.selection.delete(id);
    this.dirty = true;
  }

  // ---- geometry ----

  private tracks(): Track[] {
    return this.host.project()?.tracks ?? [];
  }
  private tickToX(t: number) {
    return HEAD_W + (t - this.scrollX) * this.ppt;
  }
  private xToTick(x: number) {
    return (x - HEAD_W) / this.ppt + this.scrollX;
  }
  private laneY(i: number) {
    return RULER_H + i * this.laneH - this.scrollY;
  }
  private yToLane(y: number) {
    return Math.floor((y - RULER_H + this.scrollY) / this.laneH);
  }
  private pos(e: MouseEvent) {
    const r = this.canvas.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  }
  private resize() {
    const r = this.canvas.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    this.w = r.width;
    this.h = r.height;
    this.canvas.width = Math.round(r.width * dpr);
    this.canvas.height = Math.round(r.height * dpr);
    this.ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    this.dirty = true;
  }
  /** Bring a song position into view (e.g. while playing). */
  /** Scroll so `tick` is near the left edge, if it is off screen. */
  reveal(tick: number) {
    const x = this.tickToX(tick);
    if (x < HEAD_W || x > this.w - 80) {
      this.scrollX = Math.max(0, tick - BAR);
      this.dirty = true;
    }
  }

  follow(tick: number) {
    const x = this.tickToX(tick);
    if (x > this.w - 20 || x < HEAD_W) {
      this.scrollX = Math.max(0, tick - BAR);
      this.dirty = true;
    }
  }

  // ---- placements as displayed ----

  private placements(): Placement[] {
    let ps = this.pending?.placements ?? this.host.project()?.placements ?? [];
    const d = this.drag;
    if (d?.kind === "move" && d.moved) {
      const moved = movePlacements(d.origin, d.dt, d.dl, this.tracks());
      if (d.copy) ps = ps.concat(moved.map((p, i) => ({ ...p, id: -100 - i })));
      else {
        const m = new Map(moved.map((p) => [p.id, p]));
        ps = ps.map((p) => m.get(p.id) ?? p);
      }
    } else if (d?.kind === "resize") {
      const m = new Map(resizePlacements(d.origin, d.dl, this.minLen()).map((p) => [p.id, p]));
      ps = ps.map((p) => m.get(p.id) ?? p);
    } else if (d?.kind === "erase") {
      ps = ps.filter((p) => !d.ids.has(p.id));
    }
    return ps;
  }

  private minLen() {
    return Math.max(PPQ / 4, this.host.grid());
  }
  private snap(t: number) {
    return snapTick(t, this.host.grid());
  }

  private hit(x: number, y: number): { p: Placement; edge: boolean } | null {
    const lane = this.yToLane(y);
    const t = this.tracks()[lane];
    if (!t || x < HEAD_W) return null;
    const ps = this.placements().filter((p) => p.track === t.id);
    for (let i = ps.length - 1; i >= 0; i--) {
      const p = ps[i];
      const x0 = this.tickToX(p.start);
      const x1 = this.tickToX(p.start + p.length);
      if (x >= x0 && x <= x1) return { p, edge: x >= x1 - EDGE_PX && x1 - x0 > EDGE_PX * 2 };
    }
    return null;
  }

  private markerAt(x: number): Marker | null {
    for (const m of this.host.project()?.markers ?? []) {
      const mx = this.tickToX(m.tick);
      const w = Math.max(30, this.ctx.measureText(m.name || "marker").width + 12);
      if (x >= mx - 3 && x <= mx + w) return m;
    }
    return null;
  }

  // ---- commands ----

  private async commit(cmd: Command, preview: Placement[] | null) {
    if (preview) {
      this.pending = { rev: Infinity, placements: preview };
      this.dirty = true;
    }
    const ack = await this.host.send(cmd);
    if (!ack.ok || ack.rev == null || this.host.rev() >= ack.rev) this.pending = null;
    else if (this.pending) this.pending.rev = ack.rev;
    this.dirty = true;
    return ack;
  }

  deleteSelection() {
    if (!this.selection.size) return;
    const ids = [...this.selection];
    const base = this.host.project()?.placements ?? [];
    void this.commit({ op: "deletePlacements", ids }, base.filter((p) => !this.selection.has(p.id)));
    this.selection.clear();
  }
  selectAll() {
    this.selection = new Set(this.host.project()?.placements.map((p) => p.id) ?? []);
    this.dirty = true;
  }
  clearSelection() {
    this.selection.clear();
    this.dirty = true;
  }
  private selected(): Placement[] {
    return (this.host.project()?.placements ?? []).filter((p) => this.selection.has(p.id));
  }
  /** Ctrl+B: copy the selection right after itself and select the copies. */
  async duplicateSelection() {
    const copies = duplicateAfter(this.selected());
    if (!copies.length) return;
    const ack = await this.commit({ op: "addPlacements", placements: copies }, null);
    if (ack.ok && ack.ids) this.selection = new Set(ack.ids);
    this.dirty = true;
  }

  /** Add a marker at the play-from position. */
  async addMarker() {
    const p = this.host.project();
    if (!p) return;
    const tick = this.host.playFrom();
    const n = p.markers.length + 1;
    const name = prompt("Marker name", `Section ${n}`);
    if (name == null) return;
    await this.host.send({ op: "addMarker", marker: { id: 0, tick, name: name.trim().slice(0, 64) } });
  }

  // ---- input ----

  private down(e: PointerEvent) {
    const p = this.host.project();
    if (!p) return;
    this.host.activate();
    this.canvas.setPointerCapture(e.pointerId);
    const { x, y } = this.pos(e);
    if (e.button === 1) {
      this.drag = { kind: "pan", x, y, scrollX: this.scrollX, scrollY: this.scrollY };
      return;
    }

    // Ruler: markers on top, bars and loop below.
    if (y < RULER_H && x >= HEAD_W) {
      const m = y < MARK_H ? this.markerAt(x) : null;
      if (m) {
        if (e.button === 2) {
          void this.host.send({ op: "deleteMarker", id: m.id });
          return;
        }
        this.drag = { kind: "marker", marker: m, x0: x, tick: m.tick, moved: false };
        return;
      }
      if (e.button === 2) {
        if (p.loopRegion) void this.host.send({ op: "setLoop", region: null });
        return;
      }
      const t = this.snap(this.xToTick(x));
      this.drag = { kind: "ruler", t0: t, t1: t, moved: false };
      this.dirty = true;
      return;
    }

    // Track headers: select; M and S toggle.
    if (x < HEAD_W) {
      const t = this.tracks()[this.yToLane(y)];
      if (!t || y < RULER_H) return;
      const ly = y - this.laneY(this.yToLane(y));
      if (ly > this.laneH - 20 && x > HEAD_W - 48) {
        if (x < HEAD_W - 26) this.host.editTrack(t.id, { mute: !t.mute });
        else this.host.editTrack(t.id, { solo: !t.solo });
        return;
      }
      this.host.selectTrack(t.id);
      return;
    }

    const hit = this.hit(x, y);
    if (e.button === 2) {
      this.drag = { kind: "erase", ids: new Set(hit ? [hit.p.id] : []) };
      this.dirty = true;
      return;
    }
    if (e.ctrlKey || e.metaKey) {
      if (!e.shiftKey) this.selection.clear();
      this.drag = { kind: "marquee", x0: x, y0: y, x1: x, y1: y, additive: e.shiftKey };
      this.dirty = true;
      return;
    }
    if (hit) {
      if (!this.selection.has(hit.p.id)) this.selection = new Set([hit.p.id]);
      const group = this.selected();
      this.host.openClip(hit.p.track, hit.p.clip);
      if (hit.edge) {
        this.drag = { kind: "resize", origin: group, x0: x, dl: 0 };
      } else {
        this.drag = { kind: "move", origin: group, x0: x, lane0: this.yToLane(y), dt: 0, dl: 0, copy: e.shiftKey, moved: false };
      }
      this.dirty = true;
      return;
    }

    // Empty lane: place the track's current clip.
    const lane = this.yToLane(y);
    const t = this.tracks()[lane];
    if (!t) return;
    const clip = p.clips[t.clip];
    if (!clip) return;
    const start = floorTick(this.xToTick(x), this.host.grid());
    const placement: Placement = { id: 0, track: t.id, clip: t.clip, start, length: Math.min(clip.lengthTicks, MAX_SONG - start) };
    this.selection.clear();
    this.host.selectTrack(t.id);
    void this.commit({ op: "addPlacements", placements: [placement] }, [...p.placements, { ...placement, id: -1 }]).then((ack) => {
      if (ack.ok && ack.ids) this.selection = new Set(ack.ids);
    });
  }

  private move(e: PointerEvent) {
    const { x, y } = this.pos(e);
    const d = this.drag;
    if (!d) {
      const hit = this.hit(x, y);
      this.canvas.style.cursor =
        y < RULER_H ? (y < MARK_H && this.markerAt(x) ? "grab" : "text") : hit?.edge ? "ew-resize" : hit ? "move" : x > HEAD_W ? "copy" : "default";
      return;
    }
    switch (d.kind) {
      case "pan":
        this.scrollX = Math.max(0, d.scrollX - (x - d.x) / this.ppt);
        this.scrollY = this.clampScrollY(d.scrollY - (y - d.y));
        break;
      case "move": {
        const raw = (x - d.x0) / this.ppt;
        const g = e.altKey ? 1 : this.host.grid();
        d.dt = Math.round(raw / g) * g;
        d.dl = this.yToLane(y) - d.lane0;
        if (d.dt !== 0 || d.dl !== 0 || Math.abs(x - d.x0) > 3) d.moved = true;
        break;
      }
      case "resize": {
        const raw = (x - d.x0) / this.ppt;
        const g = e.altKey ? 1 : this.host.grid();
        d.dl = Math.round(raw / g) * g;
        break;
      }
      case "erase": {
        const hit = this.hit(x, y);
        if (hit) d.ids.add(hit.p.id);
        break;
      }
      case "marquee":
        d.x1 = x;
        d.y1 = y;
        break;
      case "ruler":
        d.t1 = this.snap(this.xToTick(x));
        if (d.t1 !== d.t0) d.moved = true;
        break;
      case "marker":
        d.tick = Math.max(0, Math.min(MAX_SONG - 1, this.snap(this.xToTick(x))));
        if (Math.abs(x - d.x0) > 3) d.moved = true;
        break;
    }
    this.dirty = true;
  }

  private up(_e: PointerEvent) {
    const d = this.drag;
    this.drag = null;
    if (!d) return;
    const p = this.host.project();
    if (!p) return;
    switch (d.kind) {
      case "move": {
        if (!d.moved) break;
        const moved = movePlacements(d.origin, d.dt, d.dl, this.tracks());
        if (d.copy) {
          const copies = moved.map((x) => ({ ...x, id: 0 }));
          void this.commit({ op: "addPlacements", placements: copies }, [...p.placements, ...moved.map((x, i) => ({ ...x, id: -100 - i }))]).then((ack) => {
            if (ack.ok && ack.ids) this.selection = new Set(ack.ids);
          });
        } else if (d.dt !== 0 || d.dl !== 0) {
          const m = new Map(moved.map((x) => [x.id, x]));
          void this.commit({ op: "updatePlacements", placements: moved }, p.placements.map((x) => m.get(x.id) ?? x));
        }
        break;
      }
      case "resize": {
        if (d.dl === 0) break;
        const sized = resizePlacements(d.origin, d.dl, this.minLen());
        const m = new Map(sized.map((x) => [x.id, x]));
        void this.commit({ op: "updatePlacements", placements: sized }, p.placements.map((x) => m.get(x.id) ?? x));
        break;
      }
      case "erase":
        if (d.ids.size) {
          for (const id of d.ids) this.selection.delete(id);
          void this.commit({ op: "deletePlacements", ids: [...d.ids] }, p.placements.filter((x) => !d.ids.has(x.id)));
        }
        break;
      case "marquee": {
        const found = inRect(p.placements, this.tracks(), this.xToTick(d.x0), this.xToTick(d.x1), this.yToLane(d.y0), this.yToLane(d.y1));
        for (const x of found) this.selection.add(x.id);
        break;
      }
      case "ruler":
        if (d.moved) {
          const [a, b] = [Math.min(d.t0, d.t1), Math.max(d.t0, d.t1)];
          void this.host.send({ op: "setLoop", region: [a, b] });
        } else {
          this.host.setPlayFrom(d.t0);
        }
        break;
      case "marker":
        if (d.moved) void this.host.send({ op: "updateMarker", marker: { ...d.marker, tick: d.tick } });
        else this.host.setPlayFrom(d.marker.tick);
        break;
    }
    this.dirty = true;
  }

  private dblclick(e: MouseEvent) {
    const { x, y } = this.pos(e);
    if (y >= MARK_H || x < HEAD_W) return;
    const m = this.markerAt(x);
    if (!m) return;
    const name = prompt("Rename marker", m.name);
    if (name != null) void this.host.send({ op: "updateMarker", marker: { ...m, name: name.trim().slice(0, 64) } });
  }

  private clampScrollY(v: number) {
    const max = Math.max(0, this.tracks().length * this.laneH - (this.h - RULER_H) + 8);
    return Math.max(0, Math.min(max, v));
  }

  private wheel(e: WheelEvent) {
    e.preventDefault();
    const { x } = this.pos(e);
    if (e.ctrlKey) {
      const t = this.xToTick(x);
      this.ppt = Math.max(0.002, Math.min(0.5, this.ppt * (e.deltaY < 0 ? 1.15 : 1 / 1.15)));
      this.scrollX = Math.max(0, t - (x - HEAD_W) / this.ppt);
    } else if (e.altKey) {
      this.laneH = Math.max(24, Math.min(96, this.laneH + (e.deltaY < 0 ? 4 : -4)));
      this.scrollY = this.clampScrollY(this.scrollY);
    } else if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      const dx = e.shiftKey ? e.deltaY : e.deltaX;
      this.scrollX = Math.max(0, this.scrollX + dx / this.ppt);
    } else {
      this.scrollY = this.clampScrollY(this.scrollY + e.deltaY);
    }
    this.dirty = true;
  }

  // ---- drawing ----

  private draw() {
    this.dirty = false;
    const { ctx, w, h } = this;
    const p = this.host.project();
    ctx.fillStyle = C.bg;
    ctx.fillRect(0, 0, w, h);
    if (!p) return;
    const tracks = p.tracks;
    const end = songEnd(p.placements);

    ctx.save();
    ctx.beginPath();
    ctx.rect(HEAD_W, RULER_H, w - HEAD_W, h - RULER_H);
    ctx.clip();
    // Lanes.
    tracks.forEach((_, i) => {
      const y = this.laneY(i);
      if (i % 2) {
        ctx.fillStyle = C.laneAlt;
        ctx.fillRect(HEAD_W, y, w - HEAD_W, this.laneH);
      }
      ctx.fillStyle = C.line;
      ctx.fillRect(HEAD_W, y + this.laneH - 1, w - HEAD_W, 1);
    });
    this.drawGrid(RULER_H, h);
    // Past the song end.
    const ex = this.tickToX(end);
    if (ex < w) {
      ctx.fillStyle = C.beyond;
      ctx.fillRect(Math.max(HEAD_W, ex), RULER_H, w - ex, h - RULER_H);
    }
    // Loop region.
    const lr = this.loopShown(p);
    if (lr) {
      ctx.fillStyle = C.loop;
      ctx.fillRect(this.tickToX(lr[0]), RULER_H, (lr[1] - lr[0]) * this.ppt, h - RULER_H);
    }
    // Markers as faint lines.
    ctx.fillStyle = C.marker;
    ctx.globalAlpha = 0.35;
    for (const m of this.markersShown(p)) ctx.fillRect(Math.round(this.tickToX(m.tick)), RULER_H, 1, h - RULER_H);
    ctx.globalAlpha = 1;

    for (const pl of this.placements()) this.drawPlacement(p, pl, tracks);
    const g = this.host.ghosts?.();
    if (g) for (const pl of g.placements) this.drawPlacement(p, pl, tracks, g.clips[pl.clip]);

    const d = this.drag;
    if (d?.kind === "marquee") {
      ctx.fillStyle = C.marquee;
      ctx.strokeStyle = C.accent;
      const rx = Math.min(d.x0, d.x1);
      const ry = Math.min(d.y0, d.y1);
      ctx.fillRect(rx, ry, Math.abs(d.x1 - d.x0), Math.abs(d.y1 - d.y0));
      ctx.strokeRect(rx + 0.5, ry + 0.5, Math.abs(d.x1 - d.x0), Math.abs(d.y1 - d.y0));
    }
    if (!tracks.length || !p.placements.length) {
      ctx.fillStyle = C.dim;
      ctx.font = "12px system-ui, sans-serif";
      ctx.fillText("Click a lane to place the track's current clip. Drag the ruler to set a loop.", HEAD_W + 12, RULER_H + this.laneH * Math.max(1, tracks.length) + 18);
    }
    ctx.restore();

    this.drawHeaders(tracks);
    this.drawRuler(p, end);
    this.drawPlayhead();
  }

  private loopShown(p: Project): [number, number] | null {
    const d = this.drag;
    if (d?.kind === "ruler" && d.moved) return [Math.min(d.t0, d.t1), Math.max(d.t0, d.t1)];
    return p.loopRegion ?? null;
  }

  private markersShown(p: Project): Marker[] {
    const d = this.drag;
    if (d?.kind === "marker" && d.moved) return p.markers.map((m) => (m.id === d.marker.id ? { ...m, tick: d.tick } : m));
    return p.markers;
  }

  private drawGrid(y0: number, y1: number) {
    const { ctx, w } = this;
    let step = PPQ;
    while (step * this.ppt < 10) step *= 2;
    const first = Math.floor(this.scrollX / step) * step;
    for (let t = first; this.tickToX(t) < w; t += step) {
      const x = Math.round(this.tickToX(t)) + 0.5;
      if (x < HEAD_W) continue;
      ctx.fillStyle = t % BAR === 0 ? C.bar : C.beat;
      ctx.fillRect(x, y0, 1, y1 - y0);
    }
  }

  /** With `ghostClip`, a written song section not kept yet (violet, over what is there). */
  private drawPlacement(p: Project, pl: Placement, tracks: Track[], ghostClip?: Clip) {
    const { ctx, w } = this;
    const lane = tracks.findIndex((t) => t.id === pl.track);
    if (lane < 0) return;
    const y = this.laneY(lane) + 2;
    const hgt = this.laneH - 5;
    const x0 = this.tickToX(pl.start);
    const x1 = this.tickToX(pl.start + pl.length);
    if (x1 < HEAD_W || x0 > w || y + hgt < RULER_H || y > this.h) return;
    const song = !!ghostClip;
    const hue = song ? 260 : HUES[lane % HUES.length];
    const sel = !song && (this.selection.has(pl.id) || pl.id <= -100);
    const ghost = !song && pl.id < 0;
    if (song) {
      // Hide what the section would replace.
      ctx.fillStyle = C.bg;
      ctx.fillRect(x0, y - 2, x1 - x0, this.laneH - 1);
    }
    ctx.globalAlpha = ghost ? 0.6 : 1;
    ctx.fillStyle = `hsl(${hue} 30% ${sel ? 30 : 22}%)`;
    ctx.fillRect(x0 + 0.5, y, Math.max(2, x1 - x0 - 1), hgt);
    ctx.strokeStyle = sel ? C.accent : `hsl(${hue} 45% 45%)`;
    ctx.lineWidth = sel ? 2 : 1;
    if (song) ctx.setLineDash([4, 3]);
    ctx.strokeRect(x0 + 0.5, y + 0.5, Math.max(2, x1 - x0 - 1), hgt - 1);
    ctx.setLineDash([]);
    ctx.lineWidth = 1;

    const clip = ghostClip ?? p.clips[pl.clip];
    if (clip && clip.lengthTicks > 0) {
      // Loop seams.
      ctx.fillStyle = `hsl(${hue} 45% 45%)`;
      for (let t = clip.lengthTicks; t < pl.length; t += clip.lengthTicks) {
        const sx = this.tickToX(pl.start + t);
        if (sx > HEAD_W && sx < w) ctx.fillRect(Math.round(sx), y + 2, 1, hgt - 4);
      }
      // Mini notes.
      const notes = clip.notes.filter((n) => !n.muted);
      if (notes.length && hgt > 18) {
        const lo = Math.min(...notes.map((n) => n.pitch));
        const hi = Math.max(...notes.map((n) => n.pitch));
        const top = y + 14;
        const span = hgt - 17;
        const rowH = Math.max(1, Math.min(3, span / Math.max(1, hi - lo + 1)));
        ctx.fillStyle = `hsl(${hue} 60% 65%)`;
        for (let k = 0; k * clip.lengthTicks < pl.length; k++) {
          const base = pl.start + k * clip.lengthTicks;
          if (this.tickToX(base) > w) break;
          for (const n of notes) {
            const s = k * clip.lengthTicks + n.start;
            if (s >= pl.length) continue;
            const e = Math.min(pl.length, s + n.length);
            const nx0 = Math.max(x0 + 1, this.tickToX(pl.start + s));
            const nx1 = Math.min(x1 - 1, this.tickToX(pl.start + e));
            if (nx1 < HEAD_W || nx0 > w) continue;
            const ny = top + (hi === lo ? span / 2 : ((hi - n.pitch) / (hi - lo)) * (span - rowH));
            ctx.fillRect(nx0, ny, Math.max(1, nx1 - nx0), rowH);
          }
        }
      }
    }
    // Label.
    ctx.save();
    ctx.beginPath();
    ctx.rect(Math.max(HEAD_W, x0), y, Math.max(0, x1 - Math.max(HEAD_W, x0) - 2), hgt);
    ctx.clip();
    ctx.fillStyle = C.text;
    ctx.font = "11px system-ui, sans-serif";
    ctx.textBaseline = "top";
    ctx.fillText(pl.clip, Math.max(HEAD_W, x0) + 4, y + 2);
    ctx.restore();
    ctx.globalAlpha = 1;
  }

  private drawHeaders(tracks: Track[]) {
    const { ctx, h } = this;
    ctx.save();
    ctx.beginPath();
    ctx.rect(0, RULER_H, HEAD_W, h - RULER_H);
    ctx.clip();
    ctx.fillStyle = C.head;
    ctx.fillRect(0, RULER_H, HEAD_W, h - RULER_H);
    const cur = this.host.track()?.id;
    ctx.font = "12px system-ui, sans-serif";
    ctx.textBaseline = "top";
    tracks.forEach((t, i) => {
      const y = this.laneY(i);
      if (y + this.laneH < RULER_H || y > h) return;
      if (t.id === cur) {
        ctx.fillStyle = C.headSel;
        ctx.fillRect(0, y, HEAD_W, this.laneH);
        ctx.fillStyle = C.accent;
        ctx.fillRect(0, y, 3, this.laneH);
      }
      ctx.fillStyle = `hsl(${HUES[i % HUES.length]} 45% 55%)`;
      ctx.fillRect(8, y + 7, 6, 6);
      ctx.fillStyle = t.mute ? C.dim : C.text;
      ctx.fillText(t.name.length > 14 ? `${t.name.slice(0, 13)}…` : t.name, 20, y + 4);
      // M / S toggles.
      const by = y + this.laneH - 18;
      if (this.laneH >= 34) {
        for (const [label, on, bx] of [["M", t.mute, HEAD_W - 46], ["S", t.solo, HEAD_W - 24]] as const) {
          ctx.fillStyle = on ? C.accent : "#232b30";
          ctx.fillRect(bx, by, 20, 15);
          ctx.fillStyle = on ? "#111" : C.dim;
          ctx.fillText(label, bx + 6, by + 2);
        }
        ctx.fillStyle = C.dim;
        ctx.font = "10px system-ui, sans-serif";
        ctx.fillText(t.clip.length > 11 ? `${t.clip.slice(0, 10)}…` : t.clip, 8, by + 3);
        ctx.font = "12px system-ui, sans-serif";
      }
      ctx.fillStyle = C.line;
      ctx.fillRect(0, y + this.laneH - 1, HEAD_W, 1);
    });
    ctx.fillStyle = C.bar;
    ctx.fillRect(HEAD_W - 1, RULER_H, 1, h - RULER_H);
    ctx.restore();
  }

  private drawRuler(p: Project, end: number) {
    const { ctx, w } = this;
    ctx.fillStyle = "#12171a";
    ctx.fillRect(0, 0, w, RULER_H);
    ctx.save();
    ctx.beginPath();
    ctx.rect(HEAD_W, 0, w - HEAD_W, RULER_H);
    ctx.clip();
    // Loop region.
    const lr = this.loopShown(p);
    if (lr) {
      const a = this.tickToX(lr[0]);
      const b = this.tickToX(lr[1]);
      ctx.fillStyle = "rgba(127,208,138,0.25)";
      ctx.fillRect(a, MARK_H, b - a, RULER_H - MARK_H);
      ctx.fillStyle = C.loopEdge;
      ctx.fillRect(Math.round(a), MARK_H, 2, RULER_H - MARK_H);
      ctx.fillRect(Math.round(b) - 2, MARK_H, 2, RULER_H - MARK_H);
    }
    // Bars.
    ctx.font = "11px system-ui, sans-serif";
    ctx.textBaseline = "middle";
    let barStep = 1;
    while (barStep * BAR * this.ppt < 36) barStep *= 2;
    for (let b = Math.floor(this.scrollX / BAR); this.tickToX(b * BAR) < w; b++) {
      const x = this.tickToX(b * BAR);
      ctx.fillStyle = C.bar;
      ctx.fillRect(Math.round(x), RULER_H - 7, 1, 7);
      if (b % barStep === 0) {
        ctx.fillStyle = b * BAR < end ? C.text : C.dim;
        ctx.fillText(String(b + 1), x + 4, MARK_H + (RULER_H - MARK_H) / 2);
      }
    }
    // Markers.
    ctx.textBaseline = "middle";
    for (const m of this.markersShown(p)) {
      const x = this.tickToX(m.tick);
      const label = m.name || "marker";
      const tw = ctx.measureText(label).width + 10;
      ctx.fillStyle = C.marker;
      ctx.fillRect(x, 1, Math.max(4, tw), MARK_H - 2);
      ctx.fillStyle = "#111";
      ctx.fillText(label, x + 5, MARK_H / 2);
    }
    // Play-from position.
    const fx = this.tickToX(this.host.playFrom());
    ctx.fillStyle = C.accent;
    ctx.beginPath();
    ctx.moveTo(fx - 5, MARK_H);
    ctx.lineTo(fx + 5, MARK_H);
    ctx.lineTo(fx, MARK_H + 7);
    ctx.closePath();
    ctx.fill();
    ctx.restore();
    ctx.fillStyle = C.bar;
    ctx.fillRect(0, RULER_H - 1, w, 1);
    ctx.fillStyle = C.dim;
    ctx.font = "11px system-ui, sans-serif";
    ctx.fillText("Playlist", 8, RULER_H / 2);
  }

  private drawPlayhead() {
    const pos = this.host.songPos();
    if (pos == null) return;
    const x = this.tickToX(pos);
    if (x < HEAD_W || x > this.w) return;
    this.ctx.fillStyle = C.playhead;
    this.ctx.fillRect(Math.round(x), 0, 2, this.h);
  }
}
