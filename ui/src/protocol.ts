// Mirrors daemon/src/model.rs, engine.rs and server.rs.

export const PPQ = 960;

export interface Note {
  id: number;
  pitch: number;
  start: number;
  length: number;
  velocity: number;
  muted?: boolean;
}

export interface Clip {
  clip: string;
  device: string;
  lengthTicks: number;
  key: string;
  scale: string;
  bpm: number;
  notes: Note[];
  cc: { cc: number; tick: number; value: number }[];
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
  clips: Record<string, Clip>;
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
  | { op: "removeTrack"; id: string }
  | { op: "setClockOut"; ports: string[] }
  | { op: "setInput"; port: string }
  | { op: "fitClip"; clip: string; device?: string }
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
  portErrors: string[];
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
  models: { model: string; fastModel: string };
  /** Keyed by clip id. */
  sessions: Record<string, AiSession>;
}

type ServerMsg = StateMsg | TransportMsg | Ack | PortsMsg | AiMsg | { type: "hello"; ppq: number; version: string };

export interface Handlers {
  state(s: StateMsg): void;
  transport(t: TransportMsg): void;
  ports(p: PortsMsg): void;
  ai(m: AiMsg): void;
  connection(up: boolean): void;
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

  private url(): string {
    const proto = location.protocol === "https:" ? "wss:" : "ws:";
    const token = new URLSearchParams(location.search).get("token");
    return `${proto}//${location.host}/ws${token ? `?token=${encodeURIComponent(token)}` : ""}`;
  }

  private connect() {
    const ws = new WebSocket(this.url());
    this.ws = ws;
    ws.onopen = () => this.h.connection(true);
    ws.onclose = () => {
      this.h.connection(false);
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
  exportMid(tracks?: string[]): Promise<Ack> {
    return this.request({ type: "exportMid", tracks });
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

  play(fromTick = 0) {
    this.raw({ type: "play", fromTick });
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
