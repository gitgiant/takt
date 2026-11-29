import { AiPanel } from "./ai.ts";
import { audition } from "./audition.ts";
import { BAR, KEYS, SCALES, SNAPS, outOfRange, voiceOverflow } from "./music.ts";
import { PianoRoll, type Tool } from "./pianoroll.ts";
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
    syncFocus();
    render();
    ai.render();
  },
  ai(m) {
    ai.update(m);
  },
  transport(t) {
    transport = t;
    renderTransport();
  },
  ports(p) {
    outputs = p.outputs;
    inputs = p.inputs;
    render();
  },
  connection(up) {
    $("conn").classList.toggle("up", up);
    if (up) {
      focused = null;
      client.requestPorts();
    } else setStatus("daemon disconnected, retrying...", true);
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
  playhead: () => (transport?.playing ? transport.tick : null),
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
});

function selectTrack(id: string) {
  trackId = id;
  localStorage.setItem("takt.track", trackId);
  roll.clearSelection();
  syncFocus();
  render();
  ai.render();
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
// Selection changes alter what the panel works on.
$("roll").addEventListener("pointerup", () => ai.render());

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

const togglePlay = () => (transport?.playing ? client.stop() : client.play(0));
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

function updateTrack(patch: Partial<Track>) {
  const t = track();
  if (t) send({ op: "updateTrack", track: { ...t, ...patch } });
}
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
  const cmds: Command[] = [{ op: "updateTrack", track: { ...track()!, port } }];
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
async function exportMid(tracks?: string[]) {
  const ack = await client.exportMid(tracks);
  if (ack.ok && ack.data) {
    const t = track();
    download(tracks && t ? `${state?.project.name ?? "takt"}-${t.id}.mid` : (ack.name ?? "takt.mid"), ack.data);
  }
}
$("export").onclick = () => {
  const t = track();
  if (t) void exportMid([t.id]);
};
$("exportall").onclick = () => void exportMid();

// ---- rendering ----

function render() {
  if (!state) return;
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
  el.textContent = `${state?.project.name ?? ""} | ${where}${inp}${jit}`;
}

// ---- keyboard ----

window.addEventListener("keydown", (e) => {
  const target = e.target as HTMLElement;
  if (target.tagName === "INPUT" || target.tagName === "SELECT" || target.tagName === "TEXTAREA") return;
  const ctrl = e.ctrlKey || e.metaKey;
  const k = e.key.toLowerCase();
  let handled = true;
  if (k === " ") togglePlay();
  else if (ctrl && k === "z" && !e.shiftKey) send({ op: "undo" });
  else if (ctrl && (k === "y" || (k === "z" && e.shiftKey))) send({ op: "redo" });
  else if (ctrl && k === "a") roll.selectAll();
  else if (ctrl && k === "s") client.save();
  else if (ctrl && k === "q") roll.quantizeSelection();
  else if (ctrl && k === "arrowup") roll.transposeSelection(e.shiftKey ? 12 : 1);
  else if (ctrl && k === "arrowdown") roll.transposeSelection(e.shiftKey ? -12 : -1);
  else if (k === "arrowleft" && !ctrl) roll.nudgeSelection(-1);
  else if (k === "arrowright" && !ctrl) roll.nudgeSelection(1);
  else if (k === "delete" || k === "backspace") roll.deleteSelection();
  else if (k === "escape") roll.clearSelection();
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
  else handled = false;
  if (handled) e.preventDefault();
  // Ctrl+A, Esc and Delete change the selection the AI panel works on.
  if (handled) ai.render();
});
