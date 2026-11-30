// Patch panel for DX7 tracks: pick or make the track's patch, edit every
// voice parameter (sent live as single-parameter SysEx, committed as one undo
// step per change), .syx import and export, and AI patch design.

import type { Client, Device, Operator, Patch, PatchCandidate, PatchMsg, PatchSession, Project, Track, Voice } from "./protocol.ts";

// ---- parameters (no DOM) ----

/** Operator fields in VCED order: [key, index for 4-element arrays, label, max]. */
type OpField = { key: keyof Operator; i?: number; label: string; max: number };
export const OP_FIELDS: OpField[] = [
  ...[0, 1, 2, 3].map((i) => ({ key: "egRates" as const, i, label: `EG R${i + 1}`, max: 99 })),
  ...[0, 1, 2, 3].map((i) => ({ key: "egLevels" as const, i, label: `EG L${i + 1}`, max: 99 })),
  { key: "kbdBreakPoint", label: "Break point", max: 99 },
  { key: "kbdLeftDepth", label: "Left depth", max: 99 },
  { key: "kbdRightDepth", label: "Right depth", max: 99 },
  { key: "kbdLeftCurve", label: "Left curve", max: 3 },
  { key: "kbdRightCurve", label: "Right curve", max: 3 },
  { key: "kbdRateScaling", label: "Rate scaling", max: 7 },
  { key: "ampModSens", label: "Amp mod sens", max: 3 },
  { key: "keyVelSens", label: "Velocity sens", max: 7 },
  { key: "outputLevel", label: "Level", max: 99 },
  { key: "oscMode", label: "Fixed freq", max: 1 },
  { key: "freqCoarse", label: "Coarse", max: 31 },
  { key: "freqFine", label: "Fine", max: 99 },
  { key: "detune", label: "Detune", max: 14 },
];

type GlobalField = { key: keyof Voice; i?: number; label: string; max: number };
export const GLOBAL_FIELDS: GlobalField[] = [
  ...[0, 1, 2, 3].map((i) => ({ key: "pitchEgRates" as const, i, label: `Pitch EG R${i + 1}`, max: 99 })),
  ...[0, 1, 2, 3].map((i) => ({ key: "pitchEgLevels" as const, i, label: `Pitch EG L${i + 1}`, max: 99 })),
  { key: "algorithm", label: "Algorithm", max: 31 },
  { key: "feedback", label: "Feedback", max: 7 },
  { key: "oscKeySync", label: "Osc key sync", max: 1 },
  { key: "lfoSpeed", label: "LFO speed", max: 99 },
  { key: "lfoDelay", label: "LFO delay", max: 99 },
  { key: "lfoPitchModDepth", label: "LFO pitch depth", max: 99 },
  { key: "lfoAmpModDepth", label: "LFO amp depth", max: 99 },
  { key: "lfoSync", label: "LFO key sync", max: 1 },
  { key: "lfoWave", label: "LFO wave", max: 5 },
  { key: "pitchModSens", label: "Pitch mod sens", max: 7 },
  { key: "transpose", label: "Transpose", max: 48 },
];

/** DX7 parameter number of operator `op` (0 = OP1) field `f`; VCED stores OP6 first. */
export const opParam = (op: number, f: number) => (5 - op) * 21 + f;
export const globalParam = (g: number) => 126 + g;

/** Carrier operators (1-based) of algorithms 1-32, as in daemon/src/patch.rs. */
export const CARRIERS: number[][] = [
  [1, 3], [1, 3], [1, 4], [1, 4], [1, 3, 5], [1, 3, 5], [1, 3], [1, 3],
  [1, 3], [1, 4], [1, 4], [1, 3], [1, 3], [1, 3], [1, 3], [1],
  [1], [1], [1, 4, 5], [1, 2, 4], [1, 2, 4, 5], [1, 3, 4, 5], [1, 2, 4, 5], [1, 2, 3, 4, 5],
  [1, 2, 3, 4, 5], [1, 2, 4], [1, 2, 4], [1, 3, 6], [1, 2, 3, 5], [1, 2, 3, 6], [1, 2, 3, 4, 5], [1, 2, 3, 4, 5, 6],
];

export const LFO_WAVES = ["Triangle", "Saw down", "Saw up", "Square", "Sine", "S&H"];
export const CURVES = ["-LIN", "-EXP", "+EXP", "+LIN"];

function field<T>(obj: T, key: keyof T, i?: number): number {
  const v = obj[key] as unknown;
  return i == null ? (v as number) : (v as number[])[i];
}

function withField<T>(obj: T, key: keyof T, i: number | undefined, value: number): T {
  if (i == null) return { ...obj, [key]: value };
  const arr = [...(obj[key] as unknown as number[])];
  arr[i] = value;
  return { ...obj, [key]: arr };
}

/** Value of a parameter by DX7 number (0-144). */
export function getParam(v: Voice, param: number): number {
  if (param < 126) {
    const op = 5 - Math.floor(param / 21);
    const f = OP_FIELDS[param % 21];
    return field(v.operators[op], f.key, f.i);
  }
  const g = GLOBAL_FIELDS[param - 126];
  return field(v, g.key, g.i);
}

/** A copy with one parameter set (clamped into its range). */
export function setParam(v: Voice, param: number, value: number): Voice {
  if (param < 126) {
    const op = 5 - Math.floor(param / 21);
    const f = OP_FIELDS[param % 21];
    const operators = [...v.operators];
    operators[op] = withField(operators[op], f.key, f.i, clamp(value, f.max));
    return { ...v, operators };
  }
  const g = GLOBAL_FIELDS[param - 126];
  return withField(v, g.key, g.i, clamp(value, g.max));
}

const clamp = (x: number, max: number) => Math.max(0, Math.min(max, Math.round(x) || 0));

/** "1.00", "0.50", "3.14" for ratios; "100 Hz" for fixed frequencies. */
export function freqLabel(op: Operator): string {
  if (op.oscMode === 1) {
    const hz = 10 ** ((op.freqCoarse % 4) + op.freqFine / 100);
    return hz >= 1000 ? `${(hz / 1000).toFixed(2)} kHz` : `${hz < 10 ? hz.toFixed(2) : hz.toFixed(0)} Hz`;
  }
  const base = op.freqCoarse === 0 ? 0.5 : op.freqCoarse;
  return (base * (1 + op.freqFine / 100)).toFixed(2);
}

export function initVoice(): Voice {
  const op = (level: number): Operator => ({
    egRates: [99, 99, 99, 99],
    egLevels: [99, 99, 99, 0],
    kbdBreakPoint: 39,
    kbdLeftDepth: 0,
    kbdRightDepth: 0,
    kbdLeftCurve: 0,
    kbdRightCurve: 0,
    kbdRateScaling: 0,
    ampModSens: 0,
    keyVelSens: 0,
    outputLevel: level,
    oscMode: 0,
    freqCoarse: 1,
    freqFine: 0,
    detune: 7,
  });
  return {
    name: "INIT VOICE",
    operators: [op(99), op(0), op(0), op(0), op(0), op(0)],
    pitchEgRates: [99, 99, 99, 99],
    pitchEgLevels: [50, 50, 50, 50],
    algorithm: 0,
    feedback: 0,
    oscKeySync: 1,
    lfoSpeed: 35,
    lfoDelay: 0,
    lfoPitchModDepth: 0,
    lfoAmpModDepth: 0,
    lfoSync: 1,
    lfoWave: 0,
    pitchModSens: 3,
    transpose: 24,
  };
}

/** DX7 names: 10 printable ASCII characters. */
export const voiceName = (s: string) => s.replace(/[^\x20-\x7e]/g, "").slice(0, 10);

/** A free patch id from a name, like the daemon's. */
export function patchId(existing: Iterable<string>, name: string): string {
  const taken = new Set(existing);
  const base =
    name
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 30) || "patch";
  if (!taken.has(base)) return base;
  for (let n = 2; ; n++) if (!taken.has(`${base}-${n}`)) return `${base}-${n}`;
}

// ---- panel ----

export interface PatchHost {
  client: Client;
  project(): Project | null;
  track(): Track | null;
  device(): Device | null;
  status(text: string, error?: boolean): void;
}

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

function el<K extends keyof HTMLElementTagNameMap>(tag: K, props: Record<string, string | number | boolean> = {}, ...kids: (Node | string)[]): HTMLElementTagNameMap[K] {
  const e: HTMLElementTagNameMap[K] = Object.assign(document.createElement(tag), props);
  e.append(...kids);
  return e;
}

export class PatchPanel {
  private host: PatchHost;
  private msg: PatchMsg | null = null;
  /** The voice as edited, ahead of the daemon while a change is in flight. */
  private draft: { patch: string; voice: Voice } | null = null;
  /** Inputs by DX7 parameter number. */
  private inputs = new Map<number, HTMLInputElement | HTMLSelectElement>();
  private bank: Voice[] = [];

  constructor(host: PatchHost) {
    this.host = host;
    this.build();
    $("patch-toggle").onclick = () => this.toggle();
    $("patch-select").onchange = () => this.assign($<HTMLSelectElement>("patch-select").value || undefined);
    $("patch-new").onclick = () => void this.create(initVoice(), "Init voice");
    $("patch-copy").onclick = () => {
      const p = this.patch();
      if (p) void this.create(this.voice()!, p.voice.name);
    };
    $("patch-del").onclick = () => {
      const p = this.patch();
      if (p && confirm(`Delete patch "${p.voice.name}" (${p.id})? Tracks using it keep their device's current sound.`)) {
        void this.host.client.cmd({ op: "deletePatch", id: p.id });
      }
    };
    $("patch-send").onclick = () => {
      const t = this.host.track();
      if (t) {
        this.host.client.sendPatch(t.id);
        this.host.status(t.port ? `sent the voice to ${t.port}` : "this track has no port", !t.port);
      }
    };
    $("patch-import").onclick = () => $("syxfile").click();
    $<HTMLInputElement>("syxfile").onchange = () => void this.importFile();
    $("patch-export").onclick = () => {
      const p = this.patch();
      if (p) void this.download([p.id]);
    };
    $("patch-bank").onclick = () => {
      const ids = Object.keys(this.host.project()?.patches ?? {});
      if (ids.length > 32) this.host.status("a bank holds 32 voices; the first 32 are exported", true);
      void this.download(ids.slice(0, 32));
    };
    $("patch-bank-use").onclick = () => {
      const i = Number($<HTMLSelectElement>("patch-bank-list").value);
      const v = this.bank[i];
      if (v) void this.create(v, v.name);
    };
    $<HTMLInputElement>("patch-name").onchange = () => {
      const v = this.voice();
      if (v) this.commit({ ...v, name: voiceName($<HTMLInputElement>("patch-name").value) });
    };
    $("patch-ai-go").onclick = () => void this.design(false);
    $("patch-ai-vary").onclick = () => void this.design(true);
    $("patch-ai-cancel").onclick = () => this.withTrack((t) => this.host.client.patchCancel(t));
    $("patch-ai-discard").onclick = () => this.withTrack((t) => this.host.client.patchDiscard(t));
    $("patch-ai-prompt").addEventListener("keydown", (e) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
        e.preventDefault();
        void this.design(false);
      }
    });
  }

  /** Whether the current track's device takes DX7 voices. */
  get applies() {
    return this.host.device()?.patch === "dx7";
  }

  toggle(open?: boolean) {
    if (!this.applies) return;
    const panel = $("patch");
    panel.hidden = open == null ? !panel.hidden : !open;
    localStorage.setItem("takt.patch-open", panel.hidden ? "0" : "1");
    this.render();
  }

  update(m: PatchMsg) {
    this.msg = m;
    this.render();
  }

  private withTrack(f: (track: string) => void) {
    const t = this.host.track();
    if (t) f(t.id);
  }

  private patch(): Patch | null {
    const t = this.host.track();
    return (t?.patch && this.host.project()?.patches[t.patch]) || null;
  }

  /** The voice shown: the draft while it is ahead of the daemon. */
  private voice(): Voice | null {
    const p = this.patch();
    if (!p) return null;
    return this.draft?.patch === p.id ? this.draft.voice : p.voice;
  }

  private session(): PatchSession | null {
    const t = this.host.track();
    return (t && this.msg?.sessions[t.id]) || null;
  }

  private async assign(id: string | undefined) {
    const t = this.host.track();
    if (!t) return;
    await this.host.client.cmd({ op: "updateTrack", track: { ...t, patch: id } });
  }

  private async create(voice: Voice, name: string) {
    const t = this.host.track();
    const p = this.host.project();
    if (!t || !p) return;
    const id = patchId(Object.keys(p.patches), name);
    const ack = await this.host.client.cmd({
      op: "batch",
      cmds: [
        { op: "setPatch", patch: { id, voice } },
        { op: "updateTrack", track: { ...t, patch: id } },
      ],
    });
    if (ack.ok) this.host.status(`patch "${voice.name}" on ${t.name}${t.port ? "" : " (no port: it is sent once the track has one)"}`);
  }

  private commit(voice: Voice) {
    const p = this.patch();
    if (!p) return;
    this.draft = { patch: p.id, voice };
    void this.host.client.cmd({ op: "setPatch", patch: { id: p.id, voice } }).then(() => {
      if (this.draft?.voice === voice) this.draft = null;
      this.render();
    });
  }

  private async importFile() {
    const input = $<HTMLInputElement>("syxfile");
    const f = input.files?.[0];
    input.value = "";
    if (!f) return;
    const bytes = new Uint8Array(await f.arrayBuffer());
    let bin = "";
    for (const b of bytes) bin += String.fromCharCode(b);
    const ack = await this.host.client.parseSyx(btoa(bin));
    if (!ack.ok || !ack.voices?.length) return;
    if (ack.voices.length === 1) {
      void this.create(ack.voices[0], ack.voices[0].name || f.name.replace(/\.syx$/i, ""));
      return;
    }
    this.bank = ack.voices;
    const list = $<HTMLSelectElement>("patch-bank-list");
    list.replaceChildren(...ack.voices.map((v, i) => new Option(`${i + 1}. ${v.name}`, String(i))));
    $("patch-bank-row").hidden = false;
    this.host.status(`${f.name}: ${ack.voices.length} voices; pick one and press Use`);
  }

  private async download(ids: string[]) {
    if (!ids.length) return;
    const ack = await this.host.client.exportSyx(ids);
    if (!ack.ok || !ack.data) return;
    const bin = atob(ack.data);
    const bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
    const a = el("a", { href: URL.createObjectURL(new Blob([bytes], { type: "application/octet-stream" })), download: ack.name ?? "voice.syx" });
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  }

  private async design(mutate: boolean) {
    const t = this.host.track();
    if (!t || this.session()?.status === "running") return;
    const prompt = $<HTMLTextAreaElement>("patch-ai-prompt").value;
    if (!mutate && !prompt.trim()) {
      this.host.status("describe the sound", true);
      return;
    }
    const count = Math.max(1, Math.min(4, Number($<HTMLInputElement>("patch-ai-count").value) || 2));
    await this.host.client.patchAi({ track: t.id, prompt, mutate, count });
  }

  // ---- DOM ----

  /** The editor grid is built once; render() only refreshes values. */
  private build() {
    const live = (param: number, input: HTMLInputElement | HTMLSelectElement, offset = 0) => {
      this.inputs.set(param, input);
      input.dataset.offset = String(offset);
      input.addEventListener("input", () => {
        const t = this.host.track();
        const v = this.voice();
        const p = this.patch();
        if (!t || !v || !p) return;
        const value = Number(input.value) - offset;
        const next = setParam(v, param, value);
        this.draft = { patch: p.id, voice: next };
        this.host.client.patchParam(t.id, param, getParam(next, param));
        if (param === globalParam(8)) this.renderCarriers(next);
        if (param % 21 >= 17 && param < 126) this.renderFreqs(next);
      });
      input.addEventListener("change", () => {
        if (this.draft) this.commit(this.draft.voice);
      });
      return input;
    };
    const num = (param: number, max: number, offset = 0) =>
      live(param, el("input", { type: "number", min: String(offset), max: String(max + offset), step: "1", className: "pnum" }), offset);
    const sel = (param: number, labels: string[]) => {
      const s = el("select", { className: "psel" });
      s.append(...labels.map((l, i) => new Option(l, String(i))));
      return live(param, s);
    };

    // Globals in rows of label + control.
    const g = $("patch-globals");
    const gl = (label: string, ...controls: HTMLElement[]) =>
      g.append(el("label", { className: controls.length > 2 ? "pg wide" : "pg" }, el("span", { textContent: label }), ...controls));
    gl("Algorithm", num(globalParam(8), 31, 1));
    gl("Feedback", num(globalParam(9), 7));
    gl("Osc key sync", sel(globalParam(10), ["Off", "On"]));
    gl("Transpose", num(globalParam(18), 48));
    gl("LFO wave", sel(globalParam(16), LFO_WAVES));
    gl("LFO speed", num(globalParam(11), 99));
    gl("LFO delay", num(globalParam(12), 99));
    gl("LFO key sync", sel(globalParam(15), ["Off", "On"]));
    gl("LFO pitch / amp", num(globalParam(13), 99), num(globalParam(14), 99));
    gl("Pitch mod sens", num(globalParam(17), 7));
    gl("Pitch EG rates", ...[0, 1, 2, 3].map((i) => num(globalParam(i), 99)));
    gl("Pitch EG levels", ...[4, 5, 6, 7].map((i) => num(globalParam(i), 99)));

    // Operators: one column each, OP1 first.
    const table = $("patch-ops");
    const head = el("tr", {}, el("th"));
    for (let op = 0; op < 6; op++) head.append(el("th", { id: `patch-op-${op}`, textContent: `OP${op + 1}` }));
    const freq = el("tr", { className: "freq" }, el("td", { textContent: "Frequency" }));
    for (let op = 0; op < 6; op++) freq.append(el("td", { id: `patch-freq-${op}` }));
    const rows: HTMLElement[] = [head, freq];
    // Order rows the way people read a DX7: level and frequency first.
    const order = [16, 18, 19, 17, 20, 0, 1, 2, 3, 4, 5, 6, 7, 15, 14, 13, 8, 9, 10, 11, 12];
    for (const f of order) {
      const def = OP_FIELDS[f];
      const tr = el("tr", {}, el("td", { textContent: def.label }));
      for (let op = 0; op < 6; op++) {
        const param = opParam(op, f);
        const control = f === 11 || f === 12 ? sel(param, CURVES) : f === 17 ? sel(param, ["Ratio", "Fixed"]) : num(param, def.max);
        tr.append(el("td", {}, control));
      }
      rows.push(tr);
    }
    table.replaceChildren(...rows);
  }

  private renderCarriers(v: Voice) {
    const carriers = CARRIERS[v.algorithm] ?? [];
    for (let op = 0; op < 6; op++) {
      const th = $(`patch-op-${op}`);
      th.classList.toggle("carrier", carriers.includes(op + 1));
      th.title = carriers.includes(op + 1) ? "Carrier: heard directly" : "Modulator: shapes the timbre";
    }
  }

  private renderFreqs(v: Voice) {
    v.operators.forEach((o, op) => ($(`patch-freq-${op}`).textContent = freqLabel(o)));
  }

  render() {
    const applies = this.applies;
    $("patch-toggle").hidden = !applies;
    const panel = $("patch");
    if (!applies) {
      panel.hidden = true;
      return;
    }
    if (panel.hidden && localStorage.getItem("takt.patch-open") === "1") panel.hidden = false;
    $("patch-toggle").classList.toggle("on", !panel.hidden);
    if (panel.hidden) return;
    const p = this.host.project();
    const t = this.host.track();
    const patch = this.patch();
    if (this.draft && (!patch || this.draft.patch !== patch.id)) this.draft = null;
    const v = this.voice();

    const select = $<HTMLSelectElement>("patch-select");
    const patches = Object.values(p?.patches ?? {});
    const sig = JSON.stringify(patches.map((x) => [x.id, x.voice.name]));
    if (select.dataset.sig !== sig) {
      select.replaceChildren(new Option("(none)", ""), ...patches.map((x) => new Option(`${x.voice.name} (${x.id})`, x.id)));
      select.dataset.sig = sig;
    }
    select.value = t?.patch ?? "";
    $("patch-track").textContent = t ? `${t.name}${t.port ? ` · ${t.port} ch ${t.channel}` : " · no port"}` : "";
    for (const id of ["patch-copy", "patch-del", "patch-send", "patch-export"]) $<HTMLButtonElement>(id).disabled = !patch;
    $<HTMLButtonElement>("patch-bank").disabled = !patches.length;
    $("patch-editor").hidden = !v;
    if (v) {
      const name = $<HTMLInputElement>("patch-name");
      if (document.activeElement !== name) name.value = v.name;
      for (const [param, input] of this.inputs) {
        if (document.activeElement === input) continue;
        input.value = String(getParam(v, param) + Number(input.dataset.offset ?? 0));
      }
      this.renderCarriers(v);
      this.renderFreqs(v);
    }
    this.renderAi(!!patch);
  }

  private renderAi(hasPatch: boolean) {
    const on = !!this.msg?.available;
    $("patch-ai").hidden = !on;
    if (!on) return;
    const s = this.session();
    const running = s?.status === "running";
    $<HTMLButtonElement>("patch-ai-go").disabled = running;
    $<HTMLButtonElement>("patch-ai-vary").disabled = running || !hasPatch;
    $("patch-ai-cancel").hidden = !running;
    $("patch-ai-discard").hidden = !s?.candidates.length;
    const st = $("patch-ai-status");
    st.classList.toggle("err", s?.status === "error");
    st.textContent = running
      ? `Designing with ${s!.model ?? "the model"}... ${s!.chars ? `${(s!.chars / 1000).toFixed(1)}k chars` : "thinking"}`
      : s?.status === "error"
        ? (s.error ?? "failed")
        : "";
    $("patch-ai-cands").replaceChildren(...(s?.candidates ?? []).map((c) => this.card(c, s!.trying === c.id, hasPatch)));
  }

  private card(c: PatchCandidate, trying: boolean, hasPatch: boolean) {
    const t = this.host.track()!;
    const v = c.voice;
    const carriers = CARRIERS[v.algorithm] ?? [];
    const tryB = el("button", { textContent: trying ? "Back to patch" : "Try", title: "Send this voice to the device to play it" });
    tryB.classList.toggle("on", trying);
    tryB.onclick = () => this.host.client.patchTry(t.id, trying ? null : c.id);
    const keep = el("button", { className: "primary", textContent: hasPatch ? "Replace patch" : "Keep", title: "As one undo step" });
    keep.onclick = async () => {
      const ack = await this.host.client.patchKeep(t.id, c.id, false);
      if (ack.ok) this.host.status(`kept ${v.name}; Ctrl+Z undoes it`);
    };
    const kids: HTMLElement[] = [tryB, keep];
    if (hasPatch) {
      const asNew = el("button", { textContent: "Keep as new", title: "A new patch for this track; the old one stays in the project" });
      asNew.onclick = async () => {
        const ack = await this.host.client.patchKeep(t.id, c.id, true);
        if (ack.ok) this.host.status(`kept ${v.name} as a new patch`);
      };
      kids.push(asNew);
    }
    return el(
      "div",
      { className: `cand${trying ? " shown" : ""}` },
      el("div", { className: "cand-head" }, el("b", { textContent: v.name }), el("span", { className: "dim", textContent: `alg ${v.algorithm + 1} · carriers ${carriers.join(",")}` })),
      el("div", { className: "cand-comment", textContent: c.comment }),
      el("div", { className: "row" }, ...kids),
    );
  }
}
