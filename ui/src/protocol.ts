// Mirrors daemon/src/model.rs, engine.rs and server.rs.

export const PPQ = 960;

export interface Note {
  id: number;
  pitch: number;
  start: number;
  length: number;
  velocity: number;
  muted?: boolean;
  /** Percent chance (1-100) it plays each time round; absent means always. */
  chance?: number;
}

export interface CcEvent {
  cc: number;
  tick: number;
  value: number;
}

export interface Clip {
  clip: string;
  device: string;
  lengthTicks: number;
  key: string;
  scale: string;
  bpm: number;
  notes: Note[];
  cc: CcEvent[];
}

/** A clip placed on a track's playlist lane; the clip loops to fill `length`. */
export interface Placement {
  id: number;
  track: string;
  clip: string;
  start: number;
  length: number;
}

export interface Marker {
  id: number;
  tick: number;
  name: string;
}

/** Mirrors daemon/src/model.rs: the song map from song AI. */
export interface Role {
  track: string;
  role: string;
}

export interface Section {
  name: string;
  bars: number;
  description: string;
  /** Tracks left out are not touched; an empty or "rest" role is silent. */
  roles: Role[];
}

export interface SongPlan {
  sections: Section[];
}

export interface Track {
  id: string;
  name: string;
  device: string;
  port: string;
  channel: number;
  clip: string;
  mute: boolean;
  solo: boolean;
  /** 50 (straight) to 75. */
  swing: number;
  /** Patch sent to the track's device (DX7 tracks). */
  patch?: string;
}

/** Mirrors daemon/src/dx7.rs. `operators[0]` is OP1. */
export interface Operator {
  egRates: number[];
  egLevels: number[];
  kbdBreakPoint: number;
  kbdLeftDepth: number;
  kbdRightDepth: number;
  kbdLeftCurve: number;
  kbdRightCurve: number;
  kbdRateScaling: number;
  ampModSens: number;
  keyVelSens: number;
  outputLevel: number;
  /** 0 ratio, 1 fixed. */
  oscMode: number;
  freqCoarse: number;
  freqFine: number;
  /** 0-14, 7 is centre. */
  detune: number;
}

export interface Voice {
  name: string;
  operators: Operator[];
  pitchEgRates: number[];
  pitchEgLevels: number[];
  /** 0-31 (shown as 1-32). */
  algorithm: number;
  feedback: number;
  oscKeySync: number;
  lfoSpeed: number;
  lfoDelay: number;
  lfoPitchModDepth: number;
  lfoAmpModDepth: number;
  lfoSync: number;
  lfoWave: number;
  pitchModSens: number;
  /** 0-48, 24 = no transpose. */
  transpose: number;
}

export interface Patch {
  id: string;
  voice: Voice;
}

/** Mirrors daemon/src/profile.rs. */
export interface Device {
  id: string;
  name: string;
  port: string;
  channel: number;
  noteRange: [number, number];
  voices: number;
  paraphonic?: boolean;
  role: string;
  patch: "none" | "programChange" | "dx7";
  firmware?: string;
  input?: boolean;
  cc: { cc: number; name: string; default?: number }[];
  notes?: string;
}

export interface Project {
  version: number;
  name: string;
  bpm: number;
  ppq: number;
  key: string;
  scale: string;
  tracks: Track[];
  clockOut: string[];
  input: string;
  nextNoteId: number;
  placements: Placement[];
  markers: Marker[];
  /** Song-mode loop [start, end); absent loops the whole song. */
  loopRegion?: [number, number];
  nextItemId: number;
  /** The approved song map. */
  songPlan?: SongPlan;
  clips: Record<string, Clip>;
  patches: Record<string, Patch>;
}

export type NewNote = Omit<Note, "id">;

export type Command =
  | { op: "addNotes"; clip: string; notes: NewNote[] }
  | { op: "updateNotes"; clip: string; notes: Note[] }
  | { op: "deleteNotes"; clip: string; ids: number[] }
  | { op: "setClip"; clip: string; lengthTicks?: number; key?: string; scale?: string }
  | { op: "setBpm"; bpm: number }
  | { op: "addTrack"; track: Track }
  | { op: "updateTrack"; track: Track }
  | ({ op: "editTrack"; id: string } & Partial<Omit<Track, "id">>)
  | { op: "setCc"; clip: string; cc: number; events: CcEvent[] }
  | { op: "removeTrack"; id: string }
  | { op: "setClockOut"; ports: string[] }
  | { op: "setInput"; port: string }
  | { op: "fitClip"; clip: string; device?: string }
  | { op: "newClip"; clip: string; track: string; copyFrom?: string; lengthTicks?: number }
  | { op: "deleteClip"; clip: string }
  | { op: "selectClip"; track: string; clip: string }
  | { op: "addPlacements"; placements: Placement[] }
  | { op: "updatePlacements"; placements: Placement[] }
  | { op: "deletePlacements"; ids: number[] }
  | { op: "addMarker"; marker: Marker }
  | { op: "updateMarker"; marker: Marker }
  | { op: "deleteMarker"; id: number }
  | { op: "setLoop"; region: [number, number] | null }
  | { op: "setSongPlan"; plan: SongPlan | null }
  | { op: "setPatch"; patch: Patch }
  | { op: "deletePatch"; id: string }
  | { op: "batch"; cmds: Command[] }
  | { op: "undo" }
  | { op: "redo" };

export interface StateMsg {
  type: "state";
  rev: number;
  project: Project;
  canUndo: boolean;
  canRedo: boolean;
  devices: Device[];
}

export interface InputStatus {
  port: string | null;
  error: string | null;
  armed: boolean;
  focus: string | null;
  take: { clip: string; notes: Note[] } | null;
}

export interface TransportMsg {
  type: "transport";
  playing: boolean;
  tick: number;
  /** Playing the song (playlist) rather than patterns. */
  song: boolean;
  /** Song position while playing the song; equals `tick` otherwise. */
  pos: number;
  portErrors: string[];
  /** Connected clients (browser tabs, devices). */
  clients: number;
  jitter: { events: number; meanUs: number; p99Us: number; maxUs: number };
  input: InputStatus;
}

export interface Ack {
  type: "ack";
  reqId: number | null;
  ok: boolean;
  error?: string;
  ids?: number[];
  /** Revision after the command was applied. */
  rev?: number;
  // importMid
  bpm?: number | null;
  dropped?: number;
  lengthTicks?: number;
  // exportMid: file name and base64 bytes
  name?: string;
  data?: string;
  // aiRequest: the clip the candidates land in
  clip?: string;
  // parseSyx
  voices?: Voice[];
}

export interface PortsMsg {
  type: "ports";
  outputs: string[];
  inputs: string[];
}

/** Mirrors daemon/src/ai.rs and server_ai.rs. */
export type AiAction = "generate" | "vary" | "harmonize" | "continue" | "fillGaps" | "simplify" | "counter" | "revoice";

export interface AiLocks {
  scale: boolean;
  rhythm: boolean;
  pitch: boolean;
  /** 1-based bar numbers. */
  bars: number[];
  notes: number[];
}

export interface AiRequest {
  clip: string;
  action: AiAction;
  prompt: string;
  /** 0-1, for vary. */
  amount: number;
  /** Note ids to work on; empty means the whole clip. */
  selection: number[];
  /** For counter: the track that receives the new part. */
  targetTrack?: string;
  locks: AiLocks;
  count: number;
  followUp: boolean;
}

export interface Candidate {
  id: number;
  name: string;
  comment: string;
  /** The clip's notes as they would be after keeping. */
  notes: Note[];
  added: number;
  removed: number;
}

export interface AiSession {
  status: "idle" | "running" | "error";
  error: string | null;
  model: string | null;
  /** Output characters received so far while running. */
  chars: number;
  candidates: Candidate[];
  action: AiAction | null;
  turns: number;
  audition: number | null;
}

export interface AiMsg {
  type: "ai";
  available: boolean;
  /** Where the key came from: "env" (ANTHROPIC_API_KEY) or "saved" (logged in here). */
  login: "env" | "saved" | null;
  models: { model: string; fastModel: string };
  /** Keyed by clip id. */
  sessions: Record<string, AiSession>;
}

/** Mirrors daemon/src/song.rs and server_song.rs. */
export interface SongPart {
  track: string;
  /** Clip id it gets when kept. */
  clip: string;
  lengthTicks: number;
  notes: Note[];
}

export interface SectionCandidate {
  section: number;
  name: string;
  comment: string;
  parts: SongPart[];
}

export interface SongPlanRequest {
  prompt: string;
  bars?: number;
  /** The map as the user has it now, to refine. */
  current?: SongPlan;
  followUp: boolean;
}

export interface SongFillRequest {
  section: number;
  prompt: string;
  scaleLock: boolean;
}

export interface SongMsg {
  type: "song";
  available: boolean;
  status: "idle" | "running" | "error";
  kind: "plan" | "fill" | null;
  /** Section being written. */
  section: number | null;
  model: string | null;
  chars: number;
  error: string | null;
  /** A map from the model waiting to be edited and approved. */
  draft: SongPlan | null;
  comment: string;
  candidates: SectionCandidate[];
  audition: number | null;
  turns: number;
}

/** Mirrors daemon/src/patch.rs and server_patch.rs. */
export interface PatchRequest {
  track: string;
  prompt: string;
  /** Start from the track's current voice. */
  mutate: boolean;
  count: number;
}

export interface PatchCandidate {
  id: number;
  comment: string;
  voice: Voice;
}

export interface PatchSession {
  status: "idle" | "running" | "error";
  error: string | null;
  model: string | null;
  chars: number;
  candidates: PatchCandidate[];
  /** Candidate on the device in place of the patch. */
  trying: number | null;
  mutate: boolean;
}

export interface PatchMsg {
  type: "patch";
  available: boolean;
  /** Keyed by track id. */
  sessions: Record<string, PatchSession>;
}

type ServerMsg = StateMsg | TransportMsg | Ack | PortsMsg | AiMsg | SongMsg | PatchMsg | { type: "hello"; ppq: number; version: string };

export interface Handlers {
  state(s: StateMsg): void;
  transport(t: TransportMsg): void;
  ports(p: PortsMsg): void;
  ai(m: AiMsg): void;
  song(m: SongMsg): void;
  patch(m: PatchMsg): void;
  /** `why` explains a refused connection (e.g. a missing token). */
  connection(up: boolean, why?: string): void;
  error(msg: string): void;
}

/** WebSocket client with reconnect. The daemon is authoritative; this only sends commands. */
export class Client {
  private ws?: WebSocket;
  private nextReq = 1;
  private pending = new Map<number, (a: Ack) => void>();
  private h: Handlers;

  constructor(h: Handlers) {
    this.h = h;
    this.connect();
  }

  /**
   * The access token for remote use (Tailscale). A `?token=` link stores it
   * for this host and drops it from the address bar, so it does not linger
   * in history or get shared with a screenshot.
   */
  private token(): string | null {
    const params = new URLSearchParams(location.search);
    const fromUrl = params.get("token");
    if (fromUrl) {
      localStorage.setItem("takt.token", fromUrl);
      params.delete("token");
      const q = params.toString();
      history.replaceState(null, "", `${location.pathname}${q ? `?${q}` : ""}${location.hash}`);
    }
    return fromUrl ?? localStorage.getItem("takt.token");
  }

  private url(): string {
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    const token = this.token();
    return `${proto}//${location.host}/ws${token ? `?token=${encodeURIComponent(token)}` : ""}`;
  }

  /** Why the daemon refuses us, if it is up and does. */
  private async refusal(): Promise<string | undefined> {
    try {
      const token = localStorage.getItem("takt.token");
      const r = await fetch(`/api/auth${token ? `?token=${encodeURIComponent(token)}` : ""}`);
      if (r.status !== 403) return undefined;
      const why = await r.text();
      if (why === "bad token" || why === "token required") {
        return `${why}: open the link printed by \`taktd serve --tailscale\` (it ends in ?token=...)`;
      }
      return `connection refused: ${why}`;
    } catch {
      return undefined;
    }
  }

  private connect() {
    const ws = new WebSocket(this.url());
    this.ws = ws;
    ws.onopen = () => this.h.connection(true);
    ws.onclose = () => {
      void this.refusal().then((why) => this.h.connection(false, why));
      for (const resolve of this.pending.values()) resolve({ type: "ack", reqId: null, ok: false, error: "disconnected" });
      this.pending.clear();
      setTimeout(() => this.connect(), 1000);
    };
    ws.onmessage = (ev) => {
      const m = JSON.parse(ev.data as string) as ServerMsg;
      switch (m.type) {
        case "state":
          this.h.state(m);
          break;
        case "transport":
          this.h.transport(m);
          break;
        case "ports":
          this.h.ports(m);
          break;
        case "ai":
          this.h.ai(m);
          break;
        case "song":
          this.h.song(m);
          break;
        case "patch":
          this.h.patch(m);
          break;
        case "ack": {
          if (!m.ok && m.error) this.h.error(m.error);
          const r = m.reqId != null ? this.pending.get(m.reqId) : undefined;
          if (r && m.reqId != null) {
            this.pending.delete(m.reqId);
            r(m);
          }
          break;
        }
      }
    };
  }

  private raw(msg: object) {
    if (this.ws?.readyState === WebSocket.OPEN) this.ws.send(JSON.stringify(msg));
  }

  /** Send a message that the daemon answers with an ack carrying `reqId`. */
  request(msg: Record<string, unknown>): Promise<Ack> {
    const reqId = this.nextReq++;
    return new Promise((resolve) => {
      if (this.ws?.readyState !== WebSocket.OPEN) {
        resolve({ type: "ack", reqId, ok: false, error: "not connected" });
        return;
      }
      this.pending.set(reqId, resolve);
      this.raw({ ...msg, reqId });
    });
  }

  /** Check and save a Claude Platform API key in the daemon; turns AI on. */
  aiLogin(key: string): Promise<Ack> {
    return this.request({ type: "aiLogin", key });
  }

  aiLogout(): Promise<Ack> {
    return this.request({ type: "aiLogout" });
  }

  cmd(cmd: Command): Promise<Ack> {
    return this.request({ type: "cmd", cmd });
  }

  /** The track this client edits; the input keyboard plays into it. */
  focus(track: string | null) {
    this.raw({ type: "focus", track });
  }
  record(on: boolean) {
    this.raw({ type: "record", on });
  }
  importMid(clip: string, data: string): Promise<Ack> {
    return this.request({ type: "importMid", clip, data });
  }
  /** With `song`, the playlist to its end instead of looped clips. */
  exportMid(tracks?: string[], song = false): Promise<Ack> {
    return this.request({ type: "exportMid", tracks, song });
  }

  aiRequest(request: AiRequest): Promise<Ack> {
    return this.request({ type: "aiRequest", request });
  }
  /** Keep a candidate, optionally only bars [from, to] (1-based), as one undo step. */
  aiKeep(clip: string, candidate: number, bars?: [number, number]): Promise<Ack> {
    return this.request({ type: "aiKeep", clip, candidate, bars: bars ?? null });
  }
  /** Drop the candidates; `reset` also starts a new conversation. */
  aiDiscard(clip: string, reset = false) {
    this.raw({ type: "aiDiscard", clip, reset });
  }
  aiCancel(clip: string) {
    this.raw({ type: "aiCancel", clip });
  }
  /** Loop a candidate in place of the clip; null goes back to the clip. */
  aiAudition(clip: string, candidate: number | null) {
    this.raw({ type: "aiAudition", clip, candidate });
  }

  songPlan(request: SongPlanRequest): Promise<Ack> {
    return this.request({ type: "songPlan", request });
  }
  /** Store the map and make its sections the markers (one undo step). */
  songApprove(plan: SongPlan): Promise<Ack> {
    return this.request({ type: "songApprove", plan });
  }
  songFill(request: SongFillRequest): Promise<Ack> {
    return this.request({ type: "songFill", request });
  }
  songKeep(section: number): Promise<Ack> {
    return this.request({ type: "songKeep", section });
  }
  /** Drop a written section, or with null the draft map. */
  songDiscard(section: number | null) {
    this.raw({ type: "songDiscard", section });
  }
  songAudition(section: number | null) {
    this.raw({ type: "songAudition", section });
  }
  songCancel() {
    this.raw({ type: "songCancel" });
  }

  /** Live DX7 parameter change on the track's device; commit with setPatch. */
  patchParam(track: string, param: number, value: number) {
    this.raw({ type: "patchParam", track, param, value });
  }
  sendPatch(track: string) {
    this.raw({ type: "sendPatch", track });
  }
  /** Voices in a .syx file (base64): single voices or a 32-voice bank. */
  parseSyx(data: string): Promise<Ack> {
    return this.request({ type: "parseSyx", data });
  }
  /** One patch as a voice .syx, several as a bank. */
  exportSyx(patches: string[]): Promise<Ack> {
    return this.request({ type: "exportSyx", patches });
  }
  patchAi(request: PatchRequest): Promise<Ack> {
    return this.request({ type: "patchAi", request });
  }
  patchKeep(track: string, candidate: number, asNew: boolean): Promise<Ack> {
    return this.request({ type: "patchKeep", track, candidate, asNew });
  }
  patchTry(track: string, candidate: number | null) {
    this.raw({ type: "patchTry", track, candidate });
  }
  patchDiscard(track: string) {
    this.raw({ type: "patchDiscard", track });
  }
  patchCancel(track: string) {
    this.raw({ type: "patchCancel", track });
  }

  play(fromTick = 0, song = false) {
    this.raw({ type: "play", fromTick, song });
  }
  stop() {
    this.raw({ type: "stop" });
  }
  save() {
    const reqId = this.nextReq++;
    this.raw({ type: "save", reqId });
  }
  requestPorts() {
    this.raw({ type: "ports" });
  }
}
