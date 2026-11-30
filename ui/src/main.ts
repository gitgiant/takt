import { AiPanel } from "./ai.ts";
import { LoginPanel } from "./login.ts";
import { SongPanel } from "./song.ts";
import { PatchPanel } from "./patch.ts";
import { PL_SNAPS, clipPlayhead, nextClipId, sanitizeId } from "./arrange.ts";
import { audition } from "./audition.ts";
import { BAR, KEYS, SCALES, SNAPS, outOfRange, voiceOverflow } from "./music.ts";
import { PianoRoll, type Lane, type Tool } from "./pianoroll.ts";
import * as gen from "./tools.ts";
import { Playlist } from "./playlist.ts";
import {
  Client,
  PPQ,
  type Clip,
  type Command,
  type Device,
  type Note,
  type StateMsg,
  type Track,
  type TransportMsg,
} from "./protocol.ts";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const STEP = PPQ / 4;

let state: StateMsg | null = null;
let transport: TransportMsg | null = null;
let outputs: string[] = [];
let inputs: string[] = [];
let tool: Tool = "draw";
let gridTicks = SNAPS.find((s) => s.label === "1/16")!.ticks;
let trackId = localStorage.getItem("takt.track") ?? "";
let statusTimer = 0;
let statusHold = 0; // timestamp until which a transient message stays
let songMode = localStorage.getItem("takt.mode") === "song";
let playFrom = Number(localStorage.getItem("takt.playFrom")) || 0;
let plGrid = Number(localStorage.getItem("takt.pl-snap")) || BAR;
/** Which editor gets Delete, Ctrl+A, Esc and friends. */
let pane: "roll" | "playlist" = "roll";
/** What the lane under the piano roll shows. */
let lane: Lane = { kind: "velocity" };

function track(): Track | null {
  const tracks = state?.project.tracks ?? [];
  return tracks.find((t) => t.id === trackId) ?? tracks[0] ?? null;
}
function clip(): Clip | null {
  const t = track();
  return t ? (state?.project.clips[t.clip] ?? null) : null;
}
function device(): Device | null {
  const devices = state?.devices ?? [];
  const id = track()?.device ?? "generic";
  return devices.find((d) => d.id === id) ?? devices.find((d) => d.id === "generic") ?? null;
}

/** Transient message (errors, results) that outlives transport updates for a few seconds. */
function setStatus(text: string, error = false) {
  const el = $("status");
  el.textContent = text;
  el.classList.toggle("err", error);
  el.classList.remove("warn");
  statusHold = Date.now() + 5000;
  clearTimeout(statusTimer);
  statusTimer = window.setTimeout(() => renderTransport(), 5000);
}

let focused: string | null = null;
function syncFocus() {
  const id = track()?.id ?? null;
  if (id !== focused) {
    focused = id;
    client.focus(id);
  }
}

const client = new Client({
  state(s) {
    state = s;
    roll.stateChanged();
    playlist.stateChanged();
    syncFocus();
    render();
    ai.render();
    songPanel.render();
    patchPanel.render();
  },
  ai(m) {
    ai.update(m);
    login.update(m);
  },
  song(m) {
    songPanel.update(m);
  },
  patch(m) {
    patchPanel.update(m);
  },
  transport(t) {
    transport = t;
    if (t.playing && t.song && $<HTMLInputElement>("pl-follow").checked) playlist.follow(t.pos);
    playlist.invalidate();
    renderTransport();
  },
  ports(p) {
    outputs = p.outputs;
    inputs = p.inputs;
    render();
  },
  connection(up, why) {
    $("conn").classList.toggle("up", up);
    if (up) {
      focused = null;
      client.requestPorts();
    } else setStatus(why ?? "daemon disconnected, retrying...", true);
  },
  error(msg) {
    setStatus(msg, true);
  },
});

const send = (cmd: Command) => client.cmd(cmd);

const roll: PianoRoll = new PianoRoll($<HTMLCanvasElement>("roll"), {
  clip,
  send,
  rev: () => state?.rev ?? 0,
  grid: () => gridTicks,
  tool: () => tool,
  playhead: () => {
    if (!transport?.playing) return null;
    if (!transport.song) return transport.tick;
    // Song: where the current clip plays on this track, if it does right now.
    const c = clip();
    const t = track();
    return c && t && state ? clipPlayhead(state.project, t.id, c.clip, transport.pos) : null;
  },
  audition: (p, v) => {
    if ($<HTMLInputElement>("audition").checked) audition(p, v);
  },
  status: (t) => setStatus(t, true),
  device,
  ghosts: () => {
    if (!$<HTMLInputElement>("ghosts").checked || !state) return [];
    const own = track()?.clip;
    const seen = new Set<string>();
    return state.project.tracks.flatMap((t) => {
      const c = state!.project.clips[t.clip];
      if (!c || t.clip === own || t.mute || seen.has(t.clip)) return [];
      seen.add(t.clip);
      return [{ notes: c.notes, lengthTicks: c.lengthTicks }];
    });
  },
  scaleLock: () => $<HTMLInputElement>("scalelock").checked,
  take: () => {
    const take = transport?.input?.take;
    return take && take.clip === clip()?.clip ? take.notes : null;
  },
  candidate: (): Note[] | null => {
    const c = clip();
    return c ? ai.previewNotes(c.clip) : null;
  },
  lane: (): Lane => lane,
});

function selectTrack(id: string) {
  trackId = id;
  localStorage.setItem("takt.track", trackId);
  roll.clearSelection();
  syncFocus();
  render();
  ai.render();
  patchPanel.render();
}

const ai: AiPanel = new AiPanel({
  client,
  clip,
  track,
  tracks: () => state?.project.tracks ?? [],
  selection: (): number[] => [...roll.selection],
  showClip: (c) => {
    const t = state?.project.tracks.find((x) => x.clip === c);
    if (t) selectTrack(t.id);
  },
  status: setStatus,
  invalidate: () => roll.invalidate(),
});
const login = new LoginPanel(client, setStatus, () => ai.toggle(true));
// Selection changes alter what the panel works on.
$("roll").addEventListener("pointerup", () => ai.render());
$("roll").addEventListener("pointerdown", () => (pane = "roll"));

/** Change only these fields, so another client's edit to other fields survives. */
function updateTrack(patch: Partial<Omit<Track, "id">>) {
  const t = track();
  if (t) send({ op: "editTrack", id: t.id, ...patch });
}

function setPlayFrom(tick: number) {
  playFrom = tick;
  localStorage.setItem("takt.playFrom", String(tick));
  playlist.invalidate();
}

const playlist: Playlist = new Playlist($<HTMLCanvasElement>("playlist"), {
  project: () => state?.project ?? null,
  send,
  rev: () => state?.rev ?? 0,
  track,
  openClip: (tid, c) => {
    const t = state?.project.tracks.find((x) => x.id === tid);
    if (t && t.clip !== c) send({ op: "selectClip", track: tid, clip: c });
    if (tid !== track()?.id) selectTrack(tid);
  },
  selectTrack,
  editTrack: (id, patch) => send({ op: "editTrack", id, ...patch }),
  grid: () => plGrid,
  songPos: () => (transport?.playing && transport.song ? transport.pos : null),
  playFrom: () => playFrom,
  setPlayFrom,
  status: setStatus,
  activate: () => (pane = "playlist"),
  ghosts: () => songPanel.ghosts(),
});

const songPanel: SongPanel = new SongPanel({
  client,
  project: () => state?.project ?? null,
  status: setStatus,
  loopSection: (a, b) => {
    send({ op: "setLoop", region: [a, b] });
    setPlayFrom(a);
    if (!songMode) setMode(true);
    client.play(a, true);
  },
  reveal: (tick) => {
    if ($("playlist-pane").hidden) togglePlaylist();
    playlist.reveal(tick);
  },
  invalidate: () => playlist.invalidate(),
});

const patchPanel: PatchPanel = new PatchPanel({
  client,
  project: () => state?.project ?? null,
  track,
  device,
  status: setStatus,
});

// AI panel tabs: the current clip, or the song.
function setAiTab(tab: "clip" | "song") {
  localStorage.setItem("takt.ai-tab", tab);
  $("ai-clip-tab").hidden = tab !== "clip";
  $("ai-song-tab").hidden = tab !== "song";
  $("ai-tab-clip").classList.toggle("on", tab === "clip");
  $("ai-tab-song").classList.toggle("on", tab === "song");
  if (tab === "song") songPanel.render();
}
$("ai-tab-clip").onclick = () => setAiTab("clip");
$("ai-tab-song").onclick = () => setAiTab("song");
setAiTab(localStorage.getItem("takt.ai-tab") === "song" ? "song" : "clip");

// ---- playlist pane ----

fillSelect($("pl-snap"), PL_SNAPS.map((x) => [String(x.ticks), x.label]), String(plGrid));
$<HTMLSelectElement>("pl-snap").onchange = (e) => {
  plGrid = Number((e.target as HTMLSelectElement).value);
  localStorage.setItem("takt.pl-snap", String(plGrid));
};
$("pl-marker").onclick = () => void playlist.addMarker();
$("pl-loop").onclick = () => send({ op: "setLoop", region: null });
function togglePlaylist(open?: boolean) {
  const el = $("playlist-pane");
  el.hidden = open == null ? !el.hidden : !open;
  localStorage.setItem("takt.pl-open", el.hidden ? "0" : "1");
  $("pl-toggle").classList.toggle("on", !el.hidden);
  if (el.hidden && pane === "playlist") pane = "roll";
}
$("pl-toggle").onclick = () => togglePlaylist();
togglePlaylist(localStorage.getItem("takt.pl-open") !== "0");
{
  const saved = Number(localStorage.getItem("takt.pl-height"));
  if (saved) $("playlist-pane").style.height = `${saved}px`;
  let startY = 0;
  let startH = 0;
  const split = $("split");
  split.addEventListener("pointerdown", (e) => {
    split.setPointerCapture(e.pointerId);
    startY = e.clientY;
    startH = $("playlist-pane").getBoundingClientRect().height;
  });
  split.addEventListener("pointermove", (e) => {
    if (!split.hasPointerCapture(e.pointerId)) return;
    const h = Math.max(80, Math.min(window.innerHeight - 200, startH + e.clientY - startY));
    $("playlist-pane").style.height = `${h}px`;
  });
  split.addEventListener("pointerup", () => {
    localStorage.setItem("takt.pl-height", String(Math.round($("playlist-pane").getBoundingClientRect().height)));
  });
}

// ---- clips ----

$<HTMLSelectElement>("clip").onchange = (e) => {
  const t = track();
  if (t) send({ op: "selectClip", track: t.id, clip: (e.target as HTMLSelectElement).value });
};
async function newClip(copy: boolean) {
  const t = track();
  const c = clip();
  if (!t || !state) return;
  const suggested = nextClipId(Object.keys(state.project.clips), c?.clip ?? t.id);
  const name = prompt(copy ? `Name for the copy of ${c?.clip}` : "Name for the new clip", suggested);
  if (name == null) return;
  const id = sanitizeId(name);
  if (!id) return setStatus("clip names use a-z, 0-9, - and _", true);
  const ack = await send({ op: "newClip", clip: id, track: t.id, ...(copy && c ? { copyFrom: c.clip } : {}) });
  if (ack.ok) setStatus(`${copy ? "copied to" : "new clip"} ${id}`);
}
$("newclip").onclick = () => void newClip(false);
$("cloneclip").onclick = () => void newClip(true);
$("delclip").onclick = async () => {
  if (!state) return;
  const used = new Set(state.project.tracks.map((t) => t.clip));
  const free = Object.keys(state.project.clips).filter((c) => !used.has(c));
  if (!free.length) return setStatus("every clip is some track's current clip; pick another clip on that track first", true);
  const name = prompt(`Delete which clip? Its placements go too (Undo restores them).\n${free.join(", ")}`, free[0]);
  if (name == null) return;
  const ack = await send({ op: "deleteClip", clip: name.trim() });
  if (ack.ok) setStatus(`deleted ${name.trim()}`);
};

// ---- pattern / song ----

function setMode(song: boolean) {
  songMode = song;
  localStorage.setItem("takt.mode", song ? "song" : "pattern");
  const b = $("mode");
  b.textContent = song ? "Song" : "Pattern";
  b.classList.toggle("song", song);
  // Switching while playing restarts in the new mode.
  if (transport?.playing) client.play(song ? playFrom : 0, song);
}
setMode(songMode);
$("mode").onclick = () => setMode(!songMode);

// ---- toolbar setup ----

function fillSelect(sel: HTMLSelectElement, items: [string, string][], value: string) {
  const sig = JSON.stringify(items);
  if (sel.dataset.sig !== sig) {
    sel.replaceChildren(...items.map(([v, label]) => new Option(label, v)));
    sel.dataset.sig = sig;
  }
  if (document.activeElement !== sel) sel.value = value;
}

fillSelect($("snap"), SNAPS.map((s) => [String(s.ticks), s.label]), String(gridTicks));
$<HTMLSelectElement>("snap").onchange = (e) => {
  gridTicks = Number((e.target as HTMLSelectElement).value);
  roll.invalidate();
};

function persistCheckbox(id: string) {
  const el = $<HTMLInputElement>(id);
  const saved = localStorage.getItem(`takt.${id}`);
  if (saved != null) el.checked = saved === "1";
  el.addEventListener("change", () => {
    localStorage.setItem(`takt.${id}`, el.checked ? "1" : "0");
    roll.invalidate();
  });
}
persistCheckbox("scalelock");
persistCheckbox("ghosts");
persistCheckbox("audition");

function toggle(id: string) {
  const el = $<HTMLInputElement>(id);
  el.checked = !el.checked;
  el.dispatchEvent(new Event("change"));
}

function setTool(t: Tool) {
  tool = t;
  for (const b of document.querySelectorAll<HTMLButtonElement>("#tools button")) {
    b.classList.toggle("on", b.dataset.tool === t);
  }
}
for (const b of document.querySelectorAll<HTMLButtonElement>("#tools button")) {
  b.onclick = () => setTool(b.dataset.tool as Tool);
}
setTool("draw");

const togglePlay = () => (transport?.playing ? client.stop() : client.play(songMode ? playFrom : 0, songMode));
const toggleRecord = () => client.record(!transport?.input?.armed);

$("play").onclick = togglePlay;
$("stop").onclick = () => client.stop();
$("record").onclick = toggleRecord;
$("undo").onclick = () => send({ op: "undo" });
$("redo").onclick = () => send({ op: "redo" });
$("quantize").onclick = () => roll.quantizeSelection();
$("refresh").onclick = () => client.requestPorts();
$("fit").onclick = async () => {
  const c = clip();
  if (!c) return;
  const before = c.notes.length;
  const ack = await send({ op: "fitClip", clip: c.clip });
  if (ack.ok) {
    const after = clip()?.notes.length ?? before;
    setStatus(`fitted to ${device()?.name ?? "device"}${after < before ? `; dropped ${before - after} notes` : ""}`);
  }
};

$<HTMLInputElement>("bpm").onchange = (e) => {
  const bpm = Number((e.target as HTMLInputElement).value);
  if (bpm) send({ op: "setBpm", bpm });
};
function setLength(ticks: number) {
  const c = clip();
  if (c && ticks >= STEP) send({ op: "setClip", clip: c.clip, lengthTicks: ticks });
}
$<HTMLInputElement>("bars").onchange = (e) => setLength(Math.round(Number((e.target as HTMLInputElement).value)) * BAR);
$<HTMLInputElement>("steps").onchange = (e) => setLength(Math.round(Number((e.target as HTMLInputElement).value)) * STEP);
$<HTMLSelectElement>("key").onchange = (e) => {
  const c = clip();
  if (c) send({ op: "setClip", clip: c.clip, key: (e.target as HTMLSelectElement).value });
};
$<HTMLSelectElement>("scale").onchange = (e) => {
  const c = clip();
  if (c) send({ op: "setClip", clip: c.clip, scale: (e.target as HTMLSelectElement).value });
};
$<HTMLSelectElement>("track").onchange = (e) => selectTrack((e.target as HTMLSelectElement).value);

$<HTMLSelectElement>("device").onchange = (e) => {
  const t = track();
  const id = (e.target as HTMLSelectElement).value;
  const dev = state?.devices.find((d) => d.id === id);
  if (!t || !dev) return;
  const patch: Partial<Track> = { device: id };
  // An unrouted track picks up the device's port and channel.
  if (!t.port && dev.port) {
    const match = outputs.find((o) => o.toLowerCase() === dev.port.toLowerCase()) ??
      outputs.find((o) => o.toLowerCase().includes(dev.port.toLowerCase()));
    if (match) {
      patch.port = match;
      patch.channel = dev.channel;
    }
  }
  if (/^Track \d+$/.test(t.name)) patch.name = dev.id === "generic" ? t.name : dev.name.replace(/\s*\(.*\)$/, "");
  updateTrack(patch);
};
$<HTMLSelectElement>("port").onchange = (e) => {
  const port = (e.target as HTMLSelectElement).value;
  const old = track()?.port ?? "";
  const cmds: Command[] = [{ op: "editTrack", id: track()!.id, port }];
  // Keep the clock setting attached to the track's port.
  const clockOut = state?.project.clockOut ?? [];
  if (old && clockOut.includes(old)) {
    cmds.push({ op: "setClockOut", ports: [...clockOut.filter((p) => p !== old), ...(port ? [port] : [])] });
  }
  send({ op: "batch", cmds });
};
$<HTMLInputElement>("channel").onchange = (e) => {
  const ch = Math.round(Number((e.target as HTMLInputElement).value));
  if (ch >= 1 && ch <= 16) updateTrack({ channel: ch });
};
$<HTMLInputElement>("swing").onchange = (e) => {
  const sw = Math.round(Number((e.target as HTMLInputElement).value));
  updateTrack({ swing: Math.max(50, Math.min(75, sw || 50)) });
};
$<HTMLInputElement>("clock").onchange = (e) => {
  const port = track()?.port;
  if (!port) return;
  const on = (e.target as HTMLInputElement).checked;
  const rest = (state?.project.clockOut ?? []).filter((p) => p !== port);
  send({ op: "setClockOut", ports: on ? [...rest, port] : rest });
};
$<HTMLSelectElement>("input").onchange = (e) => {
  send({ op: "setInput", port: (e.target as HTMLSelectElement).value });
};
$("mutetrack").onclick = () => updateTrack({ mute: !track()?.mute });
$("solotrack").onclick = () => updateTrack({ solo: !track()?.solo });
$("addtrack").onclick = async () => {
  const tracks = state?.project.tracks ?? [];
  let n = tracks.length + 1;
  while (tracks.some((t) => t.id === `track-${n}`) || state?.project.clips[`clip-${n}`]) n++;
  const t: Track = {
    id: `track-${n}`,
    name: `Track ${n}`,
    device: "generic",
    port: "",
    channel: 1,
    clip: `clip-${n}`,
    mute: false,
    solo: false,
    swing: 50,
  };
  const ack = await send({ op: "addTrack", track: t });
  if (ack.ok) selectTrack(t.id);
};

// ---- .mid files ----

function toBase64(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  let bin = "";
  for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(bin);
}

function download(name: string, b64: string) {
  const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
  const url = URL.createObjectURL(new Blob([bytes], { type: "audio/midi" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

$("import").onclick = () => $<HTMLInputElement>("midfile").click();
$<HTMLInputElement>("midfile").onchange = async (e) => {
  const input = e.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = "";
  const c = clip();
  if (!file || !c) return;
  if (c.notes.length && !confirm(`Replace the ${c.notes.length} notes in this clip with ${file.name}? (Undo restores them.)`)) return;
  const ack = await client.importMid(c.clip, toBase64(await file.arrayBuffer()));
  if (!ack.ok) return;
  const bars = Math.round((ack.lengthTicks ?? 0) / BAR);
  const bpm = ack.bpm && Math.abs(ack.bpm - (state?.project.bpm ?? 0)) > 0.05 ? `; file tempo ${ack.bpm.toFixed(1)} BPM` : "";
  const dropped = ack.dropped ? `; ${ack.dropped} notes past 256 bars dropped` : "";
  setStatus(`imported ${ack.ids?.length ?? 0} notes, ${bars} bars${bpm}${dropped}`);
};
async function exportMid(tracks?: string[], song = false) {
  const ack = await client.exportMid(tracks, song);
  if (ack.ok && ack.data) {
    const t = track();
    download(tracks && t ? `${state?.project.name ?? "takt"}-${t.id}.mid` : (ack.name ?? "takt.mid"), ack.data);
  }
}
$("export").onclick = () => {
  const t = track();
  if (t) void exportMid([t.id]);
};
$("exportall").onclick = () => void exportMid(undefined, songMode);

// ---- rendering ----

function render() {
  if (!state) return;
  renderLane();
  renderGen();
  const p = state.project;
  const t = track();
  const c = clip();
  const bpm = $<HTMLInputElement>("bpm");
  if (document.activeElement !== bpm) bpm.value = String(p.bpm);
  $<HTMLButtonElement>("undo").disabled = !state.canUndo;
  $<HTMLButtonElement>("redo").disabled = !state.canRedo;
  fillSelect(
    $("track"),
    p.tracks.map((x) => [x.id, `${x.name}${x.mute ? " (muted)" : ""}${x.solo ? " (solo)" : ""}`]),
    t?.id ?? "",
  );
  const devs = state.devices.map((d): [string, string] => [d.id, d.name]);
  if (t && !state.devices.some((d) => d.id === t.device)) devs.push([t.device, `${t.device} (no profile)`]);
  fillSelect($("device"), devs, t?.device ?? "generic");
  $("device").title = deviceTitle(device());
  const ports = [...new Set([...outputs, ...(t?.port ? [t.port] : [])])];
  fillSelect($("port"), [["", "(none)"], ...ports.map((x): [string, string] => [x, x])], t?.port ?? "");
  const ins = [...new Set([...inputs, ...(p.input ? [p.input] : [])])];
  fillSelect($("input"), [["", "(none)"], ...ins.map((x): [string, string] => [x, x])], p.input);
  const ch = $<HTMLInputElement>("channel");
  if (document.activeElement !== ch) ch.value = String(t?.channel ?? 1);
  const sw = $<HTMLInputElement>("swing");
  if (document.activeElement !== sw) sw.value = String(t?.swing ?? 50);
  $<HTMLInputElement>("clock").checked = !!t?.port && p.clockOut.includes(t.port);
  $<HTMLInputElement>("clock").disabled = !t?.port;
  fillSelect(
    $("clip"),
    Object.values(p.clips).map((x): [string, string] => [x.clip, `${x.clip} (${x.notes.length})`]),
    t?.clip ?? "",
  );
  $("mutetrack").classList.toggle("on", !!t?.mute);
  $("solotrack").classList.toggle("on", !!t?.solo);
  if (c) {
    const bars = $<HTMLInputElement>("bars");
    if (document.activeElement !== bars) bars.value = String(+(c.lengthTicks / BAR).toFixed(2));
    const steps = $<HTMLInputElement>("steps");
    if (document.activeElement !== steps) steps.value = String(Math.round(c.lengthTicks / STEP));
    fillSelect($("key"), KEYS.map((k) => [k, k]), c.key);
    fillSelect($("scale"), Object.keys(SCALES).map((s) => [s, s]), c.scale);
  }
  roll.invalidate();
  playlist.invalidate();
  renderTransport();
}

function deviceTitle(d: Device | null): string {
  if (!d) return "";
  const lines = [
    d.name,
    `${d.voices} voice${d.voices === 1 ? "" : "s"}${d.paraphonic ? ", paraphonic" : ""}; notes ${d.noteRange[0]}-${d.noteRange[1]}`,
    d.role,
    d.firmware ? `firmware: ${d.firmware}` : "",
    d.notes ?? "",
  ];
  return lines.filter(Boolean).join("\n");
}

/** Problems with the current clip on its device, e.g. "3 notes over the 1-voice limit". */
function limitWarning(): string {
  const c = clip();
  const d = device();
  if (!c || !d) return "";
  const over = voiceOverflow(c.notes, d.voices).size;
  const range = c.notes.filter((n) => !n.muted && outOfRange(n.pitch, d.noteRange)).length;
  const parts = [];
  if (over) parts.push(`${over} note${over === 1 ? "" : "s"} over the ${d.voices}-voice limit`);
  if (range) parts.push(`${range} out of range`);
  return parts.length ? `${parts.join(", ")} (Fit to device)` : "";
}

function renderTransport() {
  $("play").classList.toggle("on", !!transport?.playing);
  const input = transport?.input;
  $("record").classList.toggle("on", !!input?.armed);
  roll.invalidate();
  if (Date.now() < statusHold) return;
  const errs = [...(transport?.portErrors ?? []), ...(input?.error ? [input.error] : [])];
  const el = $("status");
  el.classList.remove("err", "warn");
  if (errs.length) {
    el.textContent = errs.join("; ");
    el.classList.add("err");
    return;
  }
  const warn = limitWarning();
  if (warn) {
    el.textContent = warn;
    el.classList.add("warn");
    return;
  }
  const j = transport?.jitter;
  const t = track();
  const where = t?.port ? `${t.port} ch ${t.channel}` : "no port: pick one to hear hardware";
  const inp = input?.port ? ` | in: ${input.port}${input.armed ? " (rec)" : ""}` : "";
  const jit = j && j.events ? ` | late p99 ${(j.p99Us / 1000).toFixed(2)} ms` : "";
  const others = (transport?.clients ?? 1) > 1 ? ` | ${transport!.clients} clients connected` : "";
  el.textContent = `${state?.project.name ?? ""} | ${where}${inp}${jit}${others}`;
}

// ---- lane: velocity, chance or a CC ----

/** Common controllers offered on every device, after the device's own. */
const COMMON_CC: [number, string][] = [
  [1, "Mod wheel"],
  [7, "Volume"],
  [10, "Pan"],
  [11, "Expression"],
  [64, "Sustain"],
  [71, "Resonance"],
  [74, "Cutoff"],
];

function laneOptions(): [string, string][] {
  const d = device();
  const seen = new Set<number>();
  const ccs: [string, string][] = [];
  const custom: number[] = JSON.parse(localStorage.getItem("takt.lane-ccs") ?? "[]");
  const inClip = (clip()?.cc ?? []).map((e) => e.cc);
  const add = (n: number, name: string) => {
    if (seen.has(n) || n < 0 || n > 119) return;
    seen.add(n);
    ccs.push([`cc:${n}`, `CC ${n} ${name}`]);
  };
  for (const c of d?.cc ?? []) add(c.cc, c.name);
  for (const [n, name] of COMMON_CC) add(n, name);
  for (const n of inClip) add(n, "(in clip)");
  for (const n of custom) add(n, "");
  return [["velocity", "Velocity"], ["chance", "Chance %"], ...ccs, ["other", "Other CC..."]];
}

function laneValue(): string {
  return lane.kind === "cc" ? `cc:${lane.cc}` : lane.kind;
}

function setLane(v: string) {
  if (v === "other") {
    const n = Number(prompt("Controller number (0-119)", "74"));
    if (!Number.isInteger(n) || n < 0 || n > 119) {
      renderLane();
      return;
    }
    const custom: number[] = JSON.parse(localStorage.getItem("takt.lane-ccs") ?? "[]");
    if (!custom.includes(n)) localStorage.setItem("takt.lane-ccs", JSON.stringify([...custom, n]));
    v = `cc:${n}`;
  }
  if (v.startsWith("cc:")) {
    const n = Number(v.slice(3));
    const label = laneOptions().find(([x]) => x === v)?.[1] ?? `CC ${n}`;
    lane = { kind: "cc", cc: n, name: label.replace(/^CC \d+ ?/, "") };
  } else lane = v === "chance" ? { kind: "chance" } : { kind: "velocity" };
  localStorage.setItem("takt.lane", v);
  renderLane();
  roll.invalidate();
}

function renderLane() {
  const opts = laneOptions();
  if (lane.kind === "cc" && !lane.name) {
    const cc = lane.cc;
    lane = { ...lane, name: opts.find(([v]) => v === `cc:${cc}`)?.[1].replace(/^CC \d+ ?/, "") ?? "" };
  }
  fillSelect($("lane"), opts, laneValue());
}
$<HTMLSelectElement>("lane").onchange = (e) => setLane((e.target as HTMLSelectElement).value);

// ---- offline tools ----

function toggleGen(open?: boolean) {
  const el = $("gen");
  el.hidden = open == null ? !el.hidden : !open;
  localStorage.setItem("takt.gen-open", el.hidden ? "0" : "1");
  $("gen-toggle").classList.toggle("on", !el.hidden);
  renderGen();
}
$("gen-toggle").onclick = () => toggleGen();
fillSelect($("gen-chord"), gen.CHORDS.map((c) => [c.id, c.label]), "triad");
const num = (id: string) => Number($<HTMLInputElement>(id).value);

function renderGen() {
  if ($("gen").hidden) return;
  const c = clip();
  const sel = roll.selection.size;
  $("gen-scope").textContent = c ? (sel ? `${sel} selected` : `whole clip (${c.notes.length})`) : "";
  $("gen-e-preview").textContent = gen.euclid(num("gen-e-k"), num("gen-e-n"), num("gen-e-r")).map((x) => (x ? "x" : ".")).join("");
}
for (const id of ["gen-e-k", "gen-e-n", "gen-e-r"]) $(id).addEventListener("input", renderGen);

async function runGen(kind: string) {
  const c = clip();
  if (!c) return;
  const targets = roll.selection.size ? c.notes.filter((n) => roll.selection.has(n.id)) : c.notes;
  const lock = { key: c.key, scale: c.scale, lock: $<HTMLInputElement>("scalelock").checked };
  const len = c.lengthTicks;
  let edit: gen.Edit;
  switch (kind) {
    case "transpose": {
      const moved = targets.map((n) => ({ ...n, pitch: n.pitch + num("gen-semis") }));
      if (moved.some((n) => n.pitch < 0 || n.pitch > 127)) return setStatus("that would move notes out of 0-127", true);
      edit = { update: moved, add: [], remove: [] };
      break;
    }
    case "invert":
      edit = gen.invert(targets, lock);
      break;
    case "retrograde":
      edit = gen.retrograde(targets);
      break;
    case "rotate":
      edit = gen.rotate(targets, num("gen-rotate") * gridTicks, len);
      break;
    case "humanize":
      edit = gen.humanize(targets, num("gen-hum-t"), num("gen-hum-v"), len, (Date.now() & 0xffff) + 1);
      break;
    case "strum":
      edit = gen.strum(targets, num("gen-strum"), $<HTMLInputElement>("gen-strum-down").checked, len);
      break;
    case "chord":
      edit = gen.chordStamp(targets, $<HTMLSelectElement>("gen-chord").value, c.key, c.scale);
      break;
    case "chance":
      edit = gen.setChance(targets, num("gen-chance"));
      break;
    case "euclid":
      edit = gen.euclidNotes(
        { pulses: num("gen-e-k"), steps: num("gen-e-n"), rotation: num("gen-e-r"), step: gridTicks, pitch: num("gen-e-p"), velocity: 110, gate: num("gen-e-g") },
        len,
      );
      break;
    case "random":
      edit = gen.randomNotes(
        { density: num("gen-r-d"), lo: num("gen-r-lo"), hi: num("gen-r-hi"), step: gridTicks, key: c.key, scale: c.scale, seed: num("gen-r-s"), gate: num("gen-r-g") },
        len,
      );
      // Next press gives a new take.
      $<HTMLInputElement>("gen-r-s").value = String(num("gen-r-s") + 1);
      break;
    default:
      return;
  }
  const cmds: Command[] = [];
  if (edit.remove.length) cmds.push({ op: "deleteNotes", clip: c.clip, ids: edit.remove });
  if (edit.update.length) cmds.push({ op: "updateNotes", clip: c.clip, notes: edit.update });
  if (edit.add.length) cmds.push({ op: "addNotes", clip: c.clip, notes: edit.add });
  if (!cmds.length) return setStatus("nothing to change", true);
  const ack = await send({ op: "batch", cmds });
  if (ack.ok) {
    if (edit.add.length && ack.ids) {
      roll.selection = new Set(ack.ids);
      roll.invalidate();
    }
    setStatus(`${kind}: ${edit.update.length ? `${edit.update.length} changed` : ""}${edit.update.length && edit.add.length ? ", " : ""}${edit.add.length ? `${edit.add.length} added` : ""} (Ctrl+Z undoes it)`);
    renderGen();
  }
}
for (const b of document.querySelectorAll<HTMLButtonElement>("#gen button[data-gen]")) b.onclick = () => void runGen(b.dataset.gen!);
$("roll").addEventListener("pointerup", renderGen);

{
  const saved = localStorage.getItem("takt.lane");
  if (saved && saved !== "other") {
    lane = saved.startsWith("cc:") ? { kind: "cc", cc: Number(saved.slice(3)), name: "" } : saved === "chance" ? { kind: "chance" } : { kind: "velocity" };
  }
  if (localStorage.getItem("takt.gen-open") === "1") toggleGen(true);
}

// ---- keyboard ----

window.addEventListener("keydown", (e) => {
  const target = e.target as HTMLElement;
  if (target.tagName === "INPUT" || target.tagName === "SELECT" || target.tagName === "TEXTAREA") return;
  if (document.querySelector("dialog[open]")) return;
  const ctrl = e.ctrlKey || e.metaKey;
  const k = e.key.toLowerCase();
  let handled = true;
  if (k === " ") togglePlay();
  else if (ctrl && k === "z" && !e.shiftKey) send({ op: "undo" });
  else if (ctrl && (k === "y" || (k === "z" && e.shiftKey))) send({ op: "redo" });
  else if (ctrl && k === "a") (pane === "playlist" ? playlist.selectAll() : roll.selectAll());
  else if (ctrl && k === "b" && pane === "playlist") void playlist.duplicateSelection();
  else if (ctrl && k === "s") client.save();
  else if (ctrl && k === "q") roll.quantizeSelection();
  else if (ctrl && k === "arrowup") roll.transposeSelection(e.shiftKey ? 12 : 1);
  else if (ctrl && k === "arrowdown") roll.transposeSelection(e.shiftKey ? -12 : -1);
  else if (k === "arrowleft" && !ctrl && pane === "roll") roll.nudgeSelection(-1);
  else if (k === "arrowright" && !ctrl && pane === "roll") roll.nudgeSelection(1);
  else if (k === "delete" || k === "backspace") (pane === "playlist" ? playlist.deleteSelection() : roll.deleteSelection());
  else if (k === "escape") (pane === "playlist" ? playlist.clearSelection() : roll.clearSelection());
  else if (k === "f5") togglePlaylist();
  else if (!ctrl && k === "m") setMode(!songMode);
  else if (!ctrl && k === "p") setTool("draw");
  else if (!ctrl && k === "b") setTool("paint");
  else if (!ctrl && k === "e") setTool("select");
  else if (!ctrl && k === "c") setTool("slice");
  else if (!ctrl && k === "t") setTool("mute");
  else if (!ctrl && k === "d") setTool("delete");
  else if (!ctrl && k === "r") toggleRecord();
  else if (!ctrl && k === "l") toggle("scalelock");
  else if (!ctrl && k === "g") toggle("ghosts");
  else if (!ctrl && k === "a" && ai.available) ai.toggle();
  else if (!ctrl && k === "v" && patchPanel.applies) patchPanel.toggle();
  else if (!ctrl && k === "o") toggleGen();
  else handled = false;
  if (handled) e.preventDefault();
  // Ctrl+A, Esc and Delete change the selection the AI panel works on.
  if (handled) ai.render();
});
