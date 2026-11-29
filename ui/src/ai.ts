// AI panel: ask for candidates on the current clip, preview them as ghost
// notes, loop them on the hardware, keep all or some bars. The daemon holds
// the sessions (one per clip); this only renders `ai` broadcasts and sends
// requests.

import { BAR } from "./music.ts";
import type { AiAction, AiMsg, AiRequest, AiSession, Candidate, Client, Clip, Note, Track } from "./protocol.ts";

export const ACTIONS: { id: AiAction; label: string; hint: string }[] = [
  { id: "generate", label: "Write from prompt", hint: "Replaces the notes in scope with new ones" },
  { id: "vary", label: "Vary", hint: "Variations; Amount sets how far they move" },
  { id: "harmonize", label: "Harmonize", hint: "Adds harmony; keeps every note" },
  { id: "continue", label: "Continue", hint: "Continues after the last note to the clip end" },
  { id: "fillGaps", label: "Fill gaps", hint: "Fills the empty stretches; keeps every note" },
  { id: "simplify", label: "Simplify", hint: "Fewer notes, clearer rhythm, same hook" },
  { id: "counter", label: "Counter part", hint: "Writes a part for another track against this clip" },
  { id: "revoice", label: "Re-voice", hint: "Fits chords to the device's voice count" },
];

/** Actions that only add notes: rhythm and pitch locks do not apply. */
export const ADDITIVE = new Set<AiAction>(["harmonize", "continue", "fillGaps"]);

/** "1, 3-5" -> [1, 3, 4, 5]. Throws on anything else. */
export function parseBars(text: string, maxBar = 256): number[] {
  const out = new Set<number>();
  for (const part of text.split(/[\s,]+/).filter(Boolean)) {
    const m = /^(\d+)(?:-(\d+))?$/.exec(part);
    if (!m) throw new Error(`"${part}" is not a bar or a range like 3-4`);
    let a = Number(m[1]);
    let b = m[2] ? Number(m[2]) : a;
    if (a > b) [a, b] = [b, a];
    if (a < 1 || b > maxBar) throw new Error(`bars run from 1 to ${maxBar}`);
    for (let i = a; i <= b; i++) out.add(i);
  }
  return [...out].sort((x, y) => x - y);
}

/** "2" or "2-3" -> [from, to] for keeping part of a candidate; empty -> null. */
export function parseRange(text: string, maxBar = 256): [number, number] | null {
  const bars = parseBars(text, maxBar);
  if (!bars.length) return null;
  const a = bars[0];
  const b = bars[bars.length - 1];
  if (b - a + 1 !== bars.length) throw new Error("keep one stretch of bars, like 2-3");
  return [a, b];
}

/** Why the request cannot be sent as configured, or null. */
export function problem(req: AiRequest, clip: Clip, tracks: Track[]): string | null {
  const l = req.locks;
  if (req.action === "generate" && !req.prompt.trim()) return "describe what to write";
  if (l.rhythm && l.pitch) return "rhythm and pitch lock together leave nothing to change";
  if (req.action === "counter") {
    const t = tracks.find((x) => x.id === req.targetTrack);
    if (!t) return "pick a track for the counter part";
    if (t.clip === clip.clip) return "pick a different track for the counter part";
  }
  if ((l.rhythm || l.pitch) && !clip.notes.length) return "rhythm and pitch locks need notes to work from";
  return null;
}

export interface AiHost {
  client: Client;
  clip(): Clip | null;
  track(): Track | null;
  tracks(): Track[];
  selection(): number[];
  /** Switch the editor to the track that plays `clip` (counter parts land there). */
  showClip(clip: string): void;
  status(text: string, error?: boolean): void;
  /** Redraw the piano roll. */
  invalidate(): void;
}

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

export class AiPanel {
  private msg: AiMsg | null = null;
  /** Candidate drawn in the piano roll, per clip. */
  private preview = new Map<string, number>();
  /** Notes locked by the user, per clip. */
  private lockedNotes = new Map<string, Set<number>>();
  private host: AiHost;

  constructor(host: AiHost) {
    this.host = host;
    const action = $<HTMLSelectElement>("ai-action");
    action.replaceChildren(...ACTIONS.map((a) => new Option(a.label, a.id)));
    for (const [id, def] of [["ai-action", "vary"], ["ai-count", "3"], ["ai-amount", "0.5"]] as const) {
      const el = $<HTMLInputElement | HTMLSelectElement>(id);
      el.value = localStorage.getItem(`takt.${id}`) ?? def;
      el.addEventListener("change", () => localStorage.setItem(`takt.${id}`, el.value));
    }
    const follow = $<HTMLInputElement>("ai-follow");
    follow.checked = localStorage.getItem("takt.ai-follow") !== "0";
    follow.onchange = () => localStorage.setItem("takt.ai-follow", follow.checked ? "1" : "0");
    for (const id of ["ai-action", "ai-target", "ai-amount", "ai-lock-scale", "ai-lock-rhythm", "ai-lock-pitch", "ai-lock-bars", "ai-keep-bars"]) {
      $(id).addEventListener("input", () => this.render());
    }
    $("ai-prompt").addEventListener("input", () => this.renderControls());
    $("ai-prompt").addEventListener("keydown", (e) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
        e.preventDefault();
        void this.go();
      }
    });
    $("ai-go").onclick = () => void this.go();
    $("ai-cancel").onclick = () => this.withClip((c) => this.host.client.aiCancel(c));
    $("ai-discard").onclick = () => this.withClip((c) => this.host.client.aiDiscard(c));
    $("ai-reset").onclick = () => this.withClip((c) => this.host.client.aiDiscard(c, true));
    $("ai-lock-notes").onclick = () => {
      const c = this.host.clip();
      if (!c) return;
      const sel = this.host.selection();
      const set = this.lockedNotes.get(c.clip) ?? new Set();
      // With nothing selected the button clears the locks.
      if (sel.length) for (const id of sel) set.add(id);
      else set.clear();
      this.lockedNotes.set(c.clip, set);
      this.render();
    };
    $("ai-toggle").onclick = () => this.toggle();
  }

  get available() {
    return !!this.msg?.available;
  }

  toggle(open?: boolean) {
    if (!this.available) return;
    const panel = $("ai");
    panel.hidden = open == null ? !panel.hidden : !open;
    localStorage.setItem("takt.ai-open", panel.hidden ? "0" : "1");
    $("ai-toggle").classList.toggle("on", !panel.hidden);
    if (!panel.hidden) $("ai-prompt").focus();
    this.host.invalidate();
  }

  update(m: AiMsg) {
    const first = !this.msg;
    this.msg = m;
    $("ai-toggle").hidden = !m.available;
    if (!m.available) $("ai").hidden = true;
    else if (first && localStorage.getItem("takt.ai-open") === "1") this.toggle(true);
    this.render();
  }

  private session(clip = this.host.clip()?.clip): AiSession | null {
    return (clip && this.msg?.sessions[clip]) || null;
  }

  /** Notes of the previewed candidate for `clip`, drawn over the roll. */
  previewNotes(clip: string): Note[] | null {
    if ($("ai").hidden) return null;
    const s = this.session(clip);
    if (!s?.candidates.length) return null;
    const id = s.audition ?? this.preview.get(clip);
    return s.candidates.find((c) => c.id === id)?.notes ?? null;
  }

  private withClip(f: (clip: string) => void) {
    const c = this.host.clip();
    if (c) f(c.clip);
  }

  private locked(clip: Clip): number[] {
    const set = this.lockedNotes.get(clip.clip);
    if (!set) return [];
    const ids = new Set(clip.notes.map((n) => n.id));
    for (const id of set) if (!ids.has(id)) set.delete(id);
    return [...set];
  }

  private buildRequest(clip: Clip): AiRequest {
    const action = $<HTMLSelectElement>("ai-action").value as AiAction;
    const additive = ADDITIVE.has(action);
    let bars: number[] = [];
    try {
      bars = parseBars($<HTMLInputElement>("ai-lock-bars").value);
    } catch {
      // Reported by renderControls.
    }
    return {
      clip: clip.clip,
      action,
      prompt: $<HTMLTextAreaElement>("ai-prompt").value,
      amount: Number($<HTMLInputElement>("ai-amount").value),
      selection: action === "counter" ? [] : this.host.selection(),
      targetTrack: action === "counter" ? $<HTMLSelectElement>("ai-target").value || undefined : undefined,
      locks: {
        scale: $<HTMLInputElement>("ai-lock-scale").checked,
        rhythm: !additive && $<HTMLInputElement>("ai-lock-rhythm").checked,
        pitch: !additive && $<HTMLInputElement>("ai-lock-pitch").checked,
        bars,
        notes: this.locked(clip),
      },
      count: Math.max(1, Math.min(4, Math.round(Number($<HTMLInputElement>("ai-count").value)) || 3)),
      followUp: $<HTMLInputElement>("ai-follow").checked && (this.session()?.turns ?? 0) > 0,
    };
  }

  private async go() {
    const clip = this.host.clip();
    if (!clip || this.session()?.status === "running") return;
    const req = this.buildRequest(clip);
    const why = this.barsError() ?? problem(req, clip, this.host.tracks());
    if (why) {
      this.host.status(why, true);
      return;
    }
    const ack = await this.host.client.aiRequest(req);
    if (ack.ok && ack.clip && ack.clip !== clip.clip) {
      this.host.showClip(ack.clip);
      const t = this.host.tracks().find((x) => x.clip === ack.clip);
      this.host.status(`writing the counter part on ${t?.name ?? ack.clip}`);
    }
  }

  private barsError(): string | null {
    try {
      parseBars($<HTMLInputElement>("ai-lock-bars").value);
      return null;
    } catch (e) {
      return `Lock bars: ${(e as Error).message}`;
    }
  }

  render() {
    if (!this.msg?.available) return;
    this.renderControls();
    this.renderCandidates();
    this.host.invalidate();
  }

  private renderControls() {
    const clip = this.host.clip();
    const s = this.session();
    const action = $<HTMLSelectElement>("ai-action").value as AiAction;
    const additive = ADDITIVE.has(action);
    const running = s?.status === "running";
    $("ai-model").textContent = this.msg ? `${this.msg.models.model} / ${this.msg.models.fastModel}` : "";
    $("ai-hint").textContent = ACTIONS.find((a) => a.id === action)?.hint ?? "";
    $("ai-amount-row").hidden = action !== "vary";
    $("ai-amount-v").textContent = `${Math.round(Number($<HTMLInputElement>("ai-amount").value) * 100)}%`;

    // Counter target: every other track.
    $("ai-target-row").hidden = action !== "counter";
    const target = $<HTMLSelectElement>("ai-target");
    const others = this.host.tracks().filter((t) => t.clip !== clip?.clip);
    const sig = JSON.stringify(others.map((t) => [t.id, t.name]));
    if (target.dataset.sig !== sig) {
      const keep = target.value;
      target.replaceChildren(...others.map((t) => new Option(t.name, t.id)));
      target.dataset.sig = sig;
      if (others.some((t) => t.id === keep)) target.value = keep;
    }

    for (const id of ["ai-lock-rhythm", "ai-lock-pitch"]) {
      $<HTMLInputElement>(id).disabled = additive;
      $(id).parentElement!.title = additive ? "Only for actions that rewrite notes" : "";
    }

    const prompt = $<HTMLTextAreaElement>("ai-prompt");
    prompt.placeholder =
      action === "generate"
        ? "e.g. syncopated dorian bassline, sparse in bar 1, busier into bar 4"
        : (s?.turns ?? 0) > 0
          ? "Refine, e.g. less busy, higher, more swing"
          : "Optional direction, e.g. keep the first two notes, more call and response";

    const sel = action === "counter" ? 0 : this.host.selection().length;
    const locked = clip ? this.locked(clip).length : 0;
    $("ai-scope").textContent = !clip
      ? ""
      : additive
        ? `Adds to ${clip.notes.length} notes`
        : action === "counter"
          ? "Reads the whole clip"
          : sel
            ? `Works on ${sel} selected note${sel === 1 ? "" : "s"}`
            : `Works on the whole clip (${clip.notes.length} notes)`;
    $("ai-locked").textContent = locked ? `${locked} locked` : "";
    $("ai-lock-notes").textContent = this.host.selection().length ? "Lock selection" : locked ? "Clear locked notes" : "Lock selection";
    $<HTMLButtonElement>("ai-lock-notes").disabled = !this.host.selection().length && !locked;

    const follow = $<HTMLInputElement>("ai-follow");
    follow.disabled = !(s?.turns ?? 0);
    follow.parentElement!.title = s?.turns ? `Continue the conversation (${s.turns} turn${s.turns === 1 ? "" : "s"} so far)` : "No conversation on this clip yet";

    const req = clip ? this.buildRequest(clip) : null;
    const why = clip && req ? (this.barsError() ?? problem(req, clip, this.host.tracks())) : "no clip";
    const go = $<HTMLButtonElement>("ai-go");
    go.disabled = running || !!why;
    go.title = why ?? "Ctrl+Enter";
    go.textContent = req?.followUp ? "Refine" : "Generate";
    $("ai-cancel").hidden = !running;

    const st = $("ai-status");
    st.classList.toggle("err", s?.status === "error");
    st.textContent = running
      ? `Writing with ${s!.model ?? "the model"}... ${s!.chars ? `${(s!.chars / 1000).toFixed(1)}k chars` : "thinking"}`
      : s?.status === "error"
        ? (s.error ?? "failed")
        : why && why !== "no clip" && go.disabled
          ? why
          : "";
    st.classList.toggle("warn", !running && s?.status !== "error" && !!st.textContent);
  }

  private renderCandidates() {
    const clip = this.host.clip();
    const s = this.session();
    const list = $("ai-cands");
    const cands = s?.candidates ?? [];
    $("ai-cand-bar").hidden = !cands.length;
    $<HTMLButtonElement>("ai-reset").disabled = !s?.turns;
    if (!clip || !cands.length) {
      list.replaceChildren();
      if (clip) this.preview.delete(clip.clip);
      return;
    }
    let shown = s!.audition ?? this.preview.get(clip.clip);
    if (!cands.some((c) => c.id === shown)) {
      shown = cands[0].id;
      this.preview.set(clip.clip, shown);
    }
    let range: [number, number] | null = null;
    let rangeErr = "";
    try {
      range = parseRange($<HTMLInputElement>("ai-keep-bars").value, Math.ceil(clip.lengthTicks / BAR));
    } catch (e) {
      rangeErr = (e as Error).message;
    }
    $("ai-keep-bars").classList.toggle("bad", !!rangeErr);
    $("ai-keep-bars").title = rangeErr || "Keep only these bars of a candidate (merge), e.g. 2-3; empty keeps all";
    list.replaceChildren(...cands.map((c) => this.card(clip.clip, c, c.id === shown, s!.audition === c.id, range, rangeErr)));
  }

  private card(clip: string, c: Candidate, shown: boolean, looping: boolean, range: [number, number] | null, rangeErr: string) {
    const el = document.createElement("div");
    el.className = `cand${shown ? " shown" : ""}`;
    el.title = "Click to show in the piano roll";
    el.onclick = () => {
      this.preview.set(clip, c.id);
      // Moving the preview while looping moves the loop too.
      if (this.session(clip)?.audition != null) this.host.client.aiAudition(clip, c.id);
      this.render();
    };
    const head = document.createElement("div");
    head.className = "cand-head";
    const name = document.createElement("b");
    name.textContent = c.name || `Candidate ${c.id}`;
    const diff = document.createElement("span");
    diff.className = "dim";
    diff.textContent = `+${c.added} / -${c.removed}`;
    head.append(name, diff);
    const comment = document.createElement("div");
    comment.className = "cand-comment";
    comment.textContent = c.comment;
    const row = document.createElement("div");
    row.className = "row";
    const loop = document.createElement("button");
    loop.textContent = looping ? "Stop loop" : "Loop";
    loop.title = "Play this candidate in place of the clip";
    loop.classList.toggle("on", looping);
    loop.onclick = (e) => {
      e.stopPropagation();
      this.preview.set(clip, c.id);
      this.host.client.aiAudition(clip, looping ? null : c.id);
    };
    const keep = document.createElement("button");
    keep.className = "primary";
    keep.textContent = range ? `Keep bars ${range[0]}-${range[1]}` : "Keep";
    keep.disabled = !!rangeErr;
    keep.title = "Apply to the clip as one undo step";
    keep.onclick = async (e) => {
      e.stopPropagation();
      const ack = await this.host.client.aiKeep(clip, c.id, range ?? undefined);
      if (ack.ok) {
        this.preview.delete(clip);
        this.host.status(`kept ${c.name || "candidate"}${range ? ` (bars ${range[0]}-${range[1]})` : ""}; Ctrl+Z undoes it`);
      }
    };
    row.append(loop, keep);
    el.append(head, comment, row);
    return el;
  }
}
