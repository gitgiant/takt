// Song AI, staged: plan a section map, edit and approve it (sections become
// markers), then write the song one section at a time. Written sections show
// as ghost placements on the playlist, loop in place, and are kept or written
// again on their own. The daemon holds the session; this renders `song`
// broadcasts and keeps the map being edited.

import { BAR } from "./music.ts";
import type { Client, Clip, Placement, Project, Section, SectionCandidate, SongMsg, SongPlan, Track } from "./protocol.ts";

// ---- map logic (no DOM) ----

/** `[start, end)` ticks of each section; sections run back to back from 0. */
export function sectionRanges(plan: SongPlan): [number, number][] {
  let t = 0;
  return plan.sections.map((s) => {
    const a = t;
    t += s.bars * BAR;
    return [a, t];
  });
}

export const planBars = (plan: SongPlan) => plan.sections.reduce((n, s) => n + s.bars, 0);

const SILENT = new Set(["", "rest", "silent", "tacet", "none", "off", "-"]);
export const isSilent = (role: string) => SILENT.has(role.trim().toLowerCase());

export function roleOf(s: Section, track: string): string {
  return s.roles.find((r) => r.track === track)?.role ?? "";
}

/** Every track gets a role entry; empty means rest. */
export function setRole(s: Section, track: string, role: string): Section {
  const roles = s.roles.filter((r) => r.track !== track);
  roles.push({ track, role });
  return { ...s, roles };
}

export function blankSection(tracks: Track[], name = "Section"): Section {
  return { name, bars: 8, description: "", roles: tracks.map((t) => ({ track: t.id, role: "" })) };
}

export function moveSection(plan: SongPlan, i: number, d: number): SongPlan {
  const j = i + d;
  if (j < 0 || j >= plan.sections.length) return plan;
  const sections = [...plan.sections];
  [sections[i], sections[j]] = [sections[j], sections[i]];
  return { sections };
}

export function removeSection(plan: SongPlan, i: number): SongPlan {
  return { sections: plan.sections.filter((_, k) => k !== i) };
}

/** Insert a copy-shaped blank after `i` (or at the end). */
export function insertSection(plan: SongPlan, i: number, tracks: Track[]): SongPlan {
  const sections = [...plan.sections];
  sections.splice(i + 1, 0, blankSection(tracks, `Section ${sections.length + 1}`));
  return { sections };
}

/** Why the map cannot be approved, or null. */
export function planProblem(plan: SongPlan): string | null {
  if (!plan.sections.length) return "add a section";
  if (plan.sections.some((s) => !Number.isInteger(s.bars) || s.bars < 1 || s.bars > 256)) return "sections are 1 to 256 bars";
  if (planBars(plan) > 1024) return "the song is longer than 1024 bars";
  return null;
}

/** Sections that already have clips on the tracks they name. */
export function filledSections(p: Project, plan: SongPlan): boolean[] {
  return sectionRanges(plan).map(([a, b], i) => {
    const tracks = new Set(plan.sections[i].roles.filter((r) => !isSilent(r.role)).map((r) => r.track));
    return p.placements.some((x) => tracks.has(x.track) && x.start < b && x.start + x.length > a);
  });
}

/** Ghost placements and clips for written sections, for the playlist. */
export function ghostsOf(plan: SongPlan, cands: SectionCandidate[], base: Clip | null): { placements: Placement[]; clips: Record<string, Clip> } {
  const ranges = sectionRanges(plan);
  const placements: Placement[] = [];
  const clips: Record<string, Clip> = {};
  for (const c of cands) {
    const r = ranges[c.section];
    if (!r) continue;
    for (const part of c.parts) {
      placements.push({ id: -1, track: part.track, clip: part.clip, start: r[0], length: r[1] - r[0] });
      clips[part.clip] = { clip: part.clip, device: "", lengthTicks: part.lengthTicks, key: base?.key ?? "C", scale: base?.scale ?? "minor", bpm: base?.bpm ?? 120, notes: part.notes, cc: [] };
    }
  }
  return { placements, clips };
}

// ---- panel ----

export interface SongHost {
  client: Client;
  project(): Project | null;
  status(text: string, error?: boolean): void;
  /** Loop `[a, b)` in song mode and play from `a`. */
  loopSection(a: number, b: number): void;
  /** Scroll the playlist to show `tick`. */
  reveal(tick: number): void;
  /** Redraw the playlist (ghosts changed). */
  invalidate(): void;
}

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

/** An element with properties (className, textContent, value...) and children. */
function el<K extends keyof HTMLElementTagNameMap>(tag: K, props: Record<string, string | number | boolean> = {}, ...kids: (Node | string)[]): HTMLElementTagNameMap[K] {
  const e: HTMLElementTagNameMap[K] = Object.assign(document.createElement(tag), props);
  e.append(...kids);
  return e;
}

export class SongPanel {
  private msg: SongMsg | null = null;
  /** The map being edited, or null when showing the approved one. */
  private edit: SongPlan | null = null;
  /** Last draft loaded into the editor, so a new one replaces local edits only once. */
  private draftSig = "";
  /** Bumped on structural edits; the editor DOM is rebuilt only then. */
  private editVersion = 0;
  private built = "";
  private host: SongHost;

  private setEdit(plan: SongPlan | null) {
    this.edit = plan;
    this.editVersion++;
  }

  constructor(host: SongHost) {
    this.host = host;
    const scale = $<HTMLInputElement>("song-scale");
    scale.checked = localStorage.getItem("takt.song-scale") !== "0";
    scale.onchange = () => localStorage.setItem("takt.song-scale", scale.checked ? "1" : "0");
    $("song-go").onclick = () => void this.plan();
    $("song-prompt").addEventListener("keydown", (e) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
        e.preventDefault();
        void this.plan();
      }
    });
    $("song-cancel").onclick = () => this.host.client.songCancel();
    $("song-add").onclick = () => {
      const tracks = this.host.project()?.tracks ?? [];
      const plan = this.edit ?? { sections: [] };
      this.setEdit(insertSection(plan, plan.sections.length - 1, tracks));
      this.render();
    };
    $("song-approve").onclick = () => void this.approve();
    $("song-discard-draft").onclick = () => {
      if (this.msg?.draft) this.host.client.songDiscard(null);
      this.setEdit(null);
      this.render();
    };
    $("song-edit").onclick = () => {
      const p = this.host.project();
      const plan: SongPlan = structuredClone(p?.songPlan ?? { sections: [] });
      this.setEdit(plan.sections.length ? plan : insertSection(plan, -1, p?.tracks ?? []));
      this.render();
    };
    $("song-next").onclick = () => {
      const p = this.host.project();
      const plan = p?.songPlan;
      if (!p || !plan) return;
      const filled = filledSections(p, plan);
      const written = new Set(this.msg?.candidates.map((c) => c.section));
      const i = plan.sections.findIndex((_, k) => !filled[k] && !written.has(k) && plan.sections[k].roles.some((r) => !isSilent(r.role)));
      if (i < 0) this.host.status("every section with a playing track is written");
      else void this.fill(i);
    };
  }

  get available() {
    return !!this.msg?.available;
  }

  update(m: SongMsg) {
    this.msg = m;
    const sig = m.draft ? JSON.stringify(m.draft) : "";
    if (sig && sig !== this.draftSig) this.setEdit(structuredClone(m.draft!));
    this.draftSig = sig;
    this.render();
  }

  /** Ghost placements for written sections. */
  ghosts(): { placements: Placement[]; clips: Record<string, Clip> } | null {
    const p = this.host.project();
    const plan = p?.songPlan;
    if (!p || !plan || !this.msg?.candidates.length) return null;
    const base = p.clips[p.tracks[0]?.clip] ?? null;
    return ghostsOf(plan, this.msg.candidates, base);
  }

  private async plan() {
    const m = this.msg;
    if (!m || m.status === "running") return;
    const p = this.host.project();
    const prompt = $<HTMLTextAreaElement>("song-prompt").value;
    const bars = Number($<HTMLInputElement>("song-bars").value) || undefined;
    const followUp = $<HTMLInputElement>("song-follow").checked && m.turns > 0;
    if (!prompt.trim()) {
      this.host.status(followUp ? "say what to change" : "describe the song", true);
      return;
    }
    const current = this.edit ?? p?.songPlan;
    await this.host.client.songPlan({ prompt, bars, current: current?.sections.length ? current : undefined, followUp });
  }

  private async approve() {
    if (!this.edit) return;
    const why = planProblem(this.edit);
    if (why) {
      this.host.status(why, true);
      return;
    }
    const ack = await this.host.client.songApprove(this.edit);
    if (ack.ok) {
      this.setEdit(null);
      this.host.status("song map approved: sections are markers now; Ctrl+Z undoes it");
      this.render();
    }
  }

  private async fill(i: number) {
    const ack = await this.host.client.songFill({
      section: i,
      prompt: $<HTMLTextAreaElement>("song-fill-prompt").value,
      scaleLock: $<HTMLInputElement>("song-scale").checked,
    });
    if (ack.ok) {
      const r = sectionRanges(this.host.project()!.songPlan!)[i];
      if (r) this.host.reveal(r[0]);
    }
  }

  render() {
    const m = this.msg;
    if (!m?.available) return;
    const p = this.host.project();
    const running = m.status === "running";
    const editing = !!this.edit;
    const approved = p?.songPlan ?? null;

    $<HTMLButtonElement>("song-go").disabled = running;
    $("song-go").textContent = $<HTMLInputElement>("song-follow").checked && m.turns ? "Refine map" : "Plan song";
    $<HTMLInputElement>("song-follow").disabled = !m.turns;
    $("song-cancel").hidden = !running;
    const st = $("song-status");
    st.classList.toggle("err", m.status === "error");
    const what = m.kind === "fill" && m.section != null ? `Writing ${approved?.sections[m.section]?.name ?? "section"}` : "Planning";
    st.textContent = running
      ? `${what} with ${m.model ?? "the model"}... ${m.chars ? `${(m.chars / 1000).toFixed(1)}k chars` : "thinking"}`
      : m.status === "error"
        ? (m.error ?? "failed")
        : "";

    $("song-comment").textContent = editing && m.draft ? m.comment : "";
    $("song-map-bar").hidden = !editing;
    $("song-fill-box").hidden = editing || !approved;
    $("song-edit").hidden = editing;
    $("song-edit").textContent = approved ? "Edit map" : "Make a map by hand";
    $("song-discard-draft").textContent = m.draft ? "Discard draft" : "Cancel";

    if (editing) this.renderEditor(p?.tracks ?? []);
    else {
      this.built = "";
      if (approved && p) this.renderSections(p, approved, m);
      else $("song-sections").replaceChildren();
    }
    const plan = this.edit ?? approved;
    $("song-map-info").textContent = plan ? `${plan.sections.length} sections, ${planBars(plan)} bars${editing ? (approved ? " (editing)" : " (draft)") : ""}` : "";
    $("song-map-head").hidden = !plan;
    this.host.invalidate();
  }

  /** The map editor. Inputs write into `edit` without re-rendering, so typing keeps focus. */
  private renderEditor(tracks: Track[]) {
    const plan = this.edit!;
    const why = planProblem(plan);
    const approve = $<HTMLButtonElement>("song-approve");
    approve.disabled = !!why || this.msg?.status === "running";
    approve.title = why ?? "Store the map and make its sections the markers (one undo step)";
    const key = `${this.editVersion}|${tracks.map((t) => `${t.id}:${t.name}`).join(",")}`;
    if (key === this.built) return;
    this.built = key;
    const ranges = sectionRanges(plan);
    const cards = plan.sections.map((s, i) => {
      const set = (f: (s: Section) => Section, rerender = false) => {
        this.edit!.sections[i] = f(this.edit!.sections[i]);
        if (rerender) {
          this.editVersion++;
          this.render();
        }
        else {
          $("song-map-info").textContent = `${this.edit!.sections.length} sections, ${planBars(this.edit!)} bars`;
          const w = planProblem(this.edit!);
          approve.disabled = !!w;
          approve.title = w ?? "";
        }
      };
      const name = el("input", { type: "text", value: s.name, className: "sec-name", maxLength: 64 });
      name.oninput = () => set((x) => ({ ...x, name: name.value }));
      const bars = el("input", { type: "number", value: String(s.bars), min: "1", max: "256", className: "sec-bars", title: "Bars" });
      bars.onchange = () => set((x) => ({ ...x, bars: Math.max(1, Math.min(256, Math.round(Number(bars.value)) || 1)) }), true);
      const btn = (label: string, title: string, f: () => void, disabled = false) => {
        const b = el("button", { textContent: label, title, disabled });
        b.onclick = f;
        return b;
      };
      const head = el(
        "div",
        { className: "sec-head" },
        name,
        bars,
        btn("↑", "Move up", () => (this.setEdit(moveSection(plan, i, -1)), this.render()), i === 0),
        btn("↓", "Move down", () => (this.setEdit(moveSection(plan, i, 1)), this.render()), i === plan.sections.length - 1),
        btn("+", "Add a section after this one", () => (this.setEdit(insertSection(plan, i, tracks)), this.render())),
        btn("×", "Remove", () => (this.setEdit(removeSection(plan, i)), this.render())),
      );
      const desc = el("input", { type: "text", value: s.description, placeholder: "What happens here", className: "sec-desc" });
      desc.oninput = () => set((x) => ({ ...x, description: desc.value }));
      const roles = tracks.map((t) => {
        const input = el("input", { type: "text", value: roleOf(s, t.id), placeholder: "rest" });
        input.oninput = () => set((x) => setRole(x, t.id, input.value));
        return el("label", { className: "sec-role" }, el("span", { textContent: t.name }), input);
      });
      return el(
        "div",
        { className: "sec" },
        head,
        el("div", { className: "dim", textContent: `Bars ${ranges[i][0] / BAR + 1}-${ranges[i][1] / BAR}` }),
        desc,
        ...roles,
      );
    });
    $("song-sections").replaceChildren(...cards);
  }

  private renderSections(p: Project, plan: SongPlan, m: SongMsg) {
    const ranges = sectionRanges(plan);
    const filled = filledSections(p, plan);
    const cands = new Map(m.candidates.map((c) => [c.section, c]));
    const running = m.status === "running";
    const name = (id: string) => p.tracks.find((t) => t.id === id)?.name ?? id;
    const cards = plan.sections.map((s, i) => {
      const [a, b] = ranges[i];
      const c = cands.get(i);
      const writing = running && m.kind === "fill" && m.section === i;
      const playing = s.roles.filter((r) => !isSilent(r.role) && p.tracks.some((t) => t.id === r.track));
      const state = writing ? "writing..." : c ? "written, not kept" : filled[i] ? "has clips" : playing.length ? "empty" : "all rest";
      const title = el("b", { textContent: s.name });
      title.style.cursor = "pointer";
      title.title = "Show on the playlist";
      title.onclick = () => this.host.reveal(a);
      const head = el("div", { className: "sec-head" }, title, el("span", { className: "dim", textContent: `bars ${a / BAR + 1}-${b / BAR} · ${state}` }));
      const roles = el("div", { className: "dim sec-roles", textContent: playing.map((r) => `${name(r.track)}: ${r.role}`).join(" · ") || "every track rests" });
      const kids: Node[] = [head];
      if (s.description) kids.push(el("div", { className: "sec-desc-text", textContent: s.description }));
      kids.push(roles);
      const row = el("div", { className: "row" });
      const write = el("button", {
        textContent: c ? "Write again" : filled[i] ? "Rewrite" : "Write",
        disabled: running || !playing.length,
        title: playing.length ? "Write clips for this section (replaces what the named tracks play here when kept)" : "Give a track a role in the map first",
      });
      write.onclick = () => void this.fill(i);
      row.append(write);
      if (c) {
        const looping = m.audition === i;
        const loop = el("button", { textContent: looping ? "Stop loop" : "Loop", title: "Play this section as written, in a loop" });
        loop.classList.toggle("on", looping);
        loop.onclick = () => {
          if (looping) this.host.client.songAudition(null);
          else {
            this.host.client.songAudition(i);
            this.host.loopSection(a, b);
          }
        };
        const keep = el("button", { textContent: "Keep", className: "primary", title: "Place the clips as one undo step" });
        keep.onclick = async () => {
          const ack = await this.host.client.songKeep(i);
          if (ack.ok) this.host.status(`kept ${s.name}; Ctrl+Z undoes it`);
        };
        const drop = el("button", { textContent: "Discard" });
        drop.onclick = () => this.host.client.songDiscard(i);
        row.append(loop, keep, drop);
        kids.push(el("div", { className: "cand-comment", textContent: c.comment }));
        kids.push(
          el("div", {
            className: "dim",
            textContent: c.parts.map((x) => `${name(x.track)}: ${x.lengthTicks / BAR} bar${x.lengthTicks === BAR ? "" : "s"}, ${x.notes.length} notes`).join(" · "),
          }),
        );
      }
      kids.push(row);
      const card = el("div", { className: `sec${c ? " written" : ""}${writing ? " busy" : ""}` }, ...kids);
      return card;
    });
    $("song-sections").replaceChildren(...cards);
    const next = $<HTMLButtonElement>("song-next");
    next.disabled = running;
  }
}
