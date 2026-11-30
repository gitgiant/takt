//! HTTP + WebSocket front end. The daemon is the source of truth: clients
//! send commands, the daemon applies and persists them and broadcasts the
//! new state to every client.

use crate::ai::{self, AiRequest, Provider};
use crate::engine::{Command, Engine};
use crate::input::Input;
use crate::midi::MidiBackend;
use crate::model::{Note, PPQ};
use crate::player::{Player, Snapshot};
use crate::{profile, smf, song, store};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use axum::{
    Router,
    extract::{
        ConnectInfo, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use anyhow::Context as _;
use serde::Deserialize;
use std::future::IntoFuture;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;
use tower_http::services::ServeDir;

pub struct Config {
    pub project_dir: PathBuf,
    pub bind: SocketAddr,
    /// More addresses to listen on (Tailscale mode adds the tailnet address).
    pub extra_binds: Vec<SocketAddr>,
    pub token: Option<String>,
    /// Extra host names accepted in the Host header (e.g. a Tailscale name).
    pub allow_hosts: Vec<String>,
    pub ui_dir: PathBuf,
    pub ai: ai::Config,
}

pub struct App {
    pub(crate) engine: Mutex<Engine>,
    pub(crate) player: Player,
    input: Arc<Input>,
    backend: Arc<dyn MidiBackend>,
    tx: broadcast::Sender<Arc<str>>,
    pub(crate) dir: PathBuf,
    token: Option<String>,
    allow_hosts: Vec<String>,
    /// None when no API key is configured: the app works, AI panels hide.
    /// Swapped at runtime by logging in or out.
    pub(crate) ai: std::sync::RwLock<Option<Arc<dyn Provider>>>,
    /// Where the current key came from.
    pub(crate) ai_login: Mutex<Login>,
    pub(crate) ai_cfg: ai::Config,
    pub(crate) sessions: Mutex<HashMap<String, crate::server_ai::Session>>,
    /// (clip, notes) played in place of the clip while auditioning a candidate.
    pub(crate) audition: Mutex<Option<(String, Vec<Note>)>>,
    /// Song AI: the map draft, written sections and the planning conversation.
    pub(crate) song: Mutex<crate::server_song::SongSession>,
    /// Patch AI sessions by track.
    pub(crate) patch_ai: Mutex<HashMap<String, crate::server_patch::PatchSession>>,
    pub(crate) patch_sent: Mutex<crate::server_patch::Sent>,
    /// Connected WebSocket clients.
    clients: std::sync::atomic::AtomicUsize,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum ClientMsg {
    Cmd { req_id: Option<u64>, cmd: Command },
    /// Play patterns, or the song (playlist) when `song` is set.
    Play { from_tick: Option<u64>, #[serde(default)] song: bool },
    Stop,
    Save { req_id: Option<u64> },
    Ports,
    /// Check an API key, save it to the config folder and turn AI on.
    AiLogin { req_id: Option<u64>, key: String },
    /// Forget the saved key and turn AI off.
    AiLogout { req_id: Option<u64> },
    /// The track this client is editing; the input keyboard plays and records into it.
    Focus { track: Option<String> },
    /// Arm or disarm recording. Disarming commits the take.
    Record { on: bool },
    /// Replace a clip's notes with a `.mid` file (base64), as one undo step.
    ImportMid { req_id: Option<u64>, clip: String, data: String },
    /// Export tracks (default: what playback plays) to a `.mid` file.
    /// With `song`, the playlist to its end instead of looped clips.
    ExportMid { req_id: Option<u64>, tracks: Option<Vec<String>>, bars: Option<u32>, #[serde(default)] song: bool },
    /// Ask the model for candidates (runs in the background; see `ai` broadcasts).
    AiRequest { req_id: Option<u64>, request: AiRequest },
    /// Keep a candidate, optionally only bars `[from, to]` (1-based), as one undo step.
    AiKeep { req_id: Option<u64>, clip: String, candidate: u32, bars: Option<[u32; 2]> },
    /// Drop the candidates; `reset` also starts a new conversation.
    AiDiscard { clip: String, #[serde(default)] reset: bool },
    AiCancel { clip: String },
    /// Loop a candidate in place of the clip; null candidate stops.
    AiAudition { clip: String, candidate: Option<u32> },
    /// Ask for a song map (see `song` broadcasts for the draft).
    SongPlan { req_id: Option<u64>, request: song::PlanRequest },
    /// Store a map and make its sections the markers, as one undo step.
    SongApprove { req_id: Option<u64>, plan: crate::model::SongPlan },
    /// Write one section of the approved map.
    SongFill { req_id: Option<u64>, request: song::FillRequest },
    /// Keep a written section as one undo step.
    SongKeep { req_id: Option<u64>, section: usize },
    /// Drop a written section, or with no section the draft map.
    SongDiscard { section: Option<usize> },
    /// Loop a written section in place of the song there; null stops.
    SongAudition { section: Option<usize> },
    SongCancel,
    /// Live DX7 parameter change on a track's device (not an undo step).
    PatchParam { track: String, param: u16, value: u8 },
    /// Resend the track's voice to its device.
    SendPatch { track: String },
    /// Read voices from a .syx file (base64); the reply lists them.
    ParseSyx { req_id: Option<u64>, data: String },
    /// One patch as a single-voice .syx, or several as a 32-voice bank.
    ExportSyx { req_id: Option<u64>, patches: Vec<String> },
    PatchAi { req_id: Option<u64>, request: crate::patch::PatchRequest },
    /// Keep a designed voice as the track's patch (or a new one), one undo step.
    PatchKeep { req_id: Option<u64>, track: String, candidate: u32, #[serde(default)] as_new: bool },
    /// Send a designed voice to the device in place of the patch; null goes back.
    PatchTry { track: String, candidate: Option<u32> },
    PatchDiscard { track: String },
    PatchCancel { track: String },
}

const MAX_CLIP_TICKS: u32 = PPQ * 4 * 256;

impl App {
    fn state_msg(&self) -> String {
        let e = self.engine.lock().unwrap();
        json!({
            "type": "state",
            "rev": e.rev,
            "project": e.project,
            "canUndo": e.can_undo(),
            "canRedo": e.can_redo(),
            "devices": e.profiles.values().collect::<Vec<_>>(),
        })
        .to_string()
    }

    fn transport_msg(&self) -> String {
        json!({
            "type": "transport",
            "playing": self.player.is_playing(),
            "tick": self.player.tick(),
            "song": self.player.is_song(),
            "pos": self.player.pos(),
            "portErrors": *self.player.status.port_errors.lock().unwrap(),
            "jitter": self.player.status.jitter(),
            "input": self.input.status(),
            "clients": self.clients.load(std::sync::atomic::Ordering::Relaxed),
        })
        .to_string()
    }

    /// What the player should play: the project, with an auditioned candidate
    /// swapped in (a clip candidate, and a written song section).
    pub(crate) fn snapshot(&self, e: &Engine) -> Snapshot {
        let p = &e.project;
        let mut snap = Snapshot::from_project(p);
        if let Some(c) = self.song.lock().unwrap().auditioned() {
            match song::preview(p, &e.profiles, c) {
                Ok(q) => {
                    let s = Snapshot::from_project(&q);
                    snap.song = s.song;
                    snap.song_end = s.song_end;
                }
                Err(err) => tracing::debug!("no song preview: {err}"),
            }
        }
        if let Some((clip, notes)) = self.audition.lock().unwrap().as_ref() {
            for t in &mut snap.tracks {
                if &t.clip.clip == clip {
                    t.clip.notes = notes.clone();
                }
            }
            for it in snap.song.iter_mut().flat_map(|t| t.items.iter_mut()) {
                if &it.clip.clip == clip {
                    it.clip.notes = notes.clone();
                }
            }
        }
        snap
    }

    pub(crate) fn broadcast(&self, msg: String) {
        let _ = self.tx.send(msg.into());
    }

    /// Apply a command and push the result to the player, the input and every client.
    pub(crate) fn apply(&self, cmd: Command) -> Result<(crate::engine::Outcome, u64), String> {
        let (res, rev, input) = {
            let mut e = self.engine.lock().unwrap();
            let before = e.project.meta.input.clone();
            let r = e.apply(cmd);
            if r.is_ok() {
                self.player.update(self.snapshot(&e));
                self.input.refresh(&e.project);
            }
            let input = &e.project.meta.input;
            (r, e.rev, (*input != before).then(|| input.clone()))
        };
        let out = res?;
        if let Some(pattern) = input {
            self.input.open(self.backend.as_ref(), &pattern);
            self.broadcast(self.transport_msg());
        }
        self.broadcast(self.state_msg());
        self.sync_patches(None);
        Ok((out, rev))
    }

    fn ack(req_id: Option<u64>, r: Result<(crate::engine::Outcome, u64), String>) -> String {
        match r {
            // `rev` lets the client drop its optimistic overlay once it has this state.
            Ok((out, rev)) => json!({"type":"ack","reqId":req_id,"ok":true,"ids":out.ids,"rev":rev}).to_string(),
            Err(err) => json!({"type":"ack","reqId":req_id,"ok":false,"error":err}).to_string(),
        }
    }

    fn ack_unit(req_id: Option<u64>, r: Result<(), String>) -> String {
        match r {
            Ok(()) => json!({"type":"ack","reqId":req_id,"ok":true}).to_string(),
            Err(err) => json!({"type":"ack","reqId":req_id,"ok":false,"error":err}).to_string(),
        }
    }

    /// Commit the recorded take, if any, as one undo step.
    fn commit_take(&self) {
        if let Some((clip, notes)) = self.input.finish_take() {
            let n = notes.len();
            match self.apply(Command::AddNotes { clip: clip.clone(), notes }) {
                Ok(_) => tracing::info!("recorded {n} notes into '{clip}'"),
                Err(e) => tracing::warn!("dropped take for '{clip}': {e}"),
            }
        }
    }

    fn import_mid(&self, clip: &str, data: &str) -> Result<(crate::engine::Outcome, u64, smf::Imported), String> {
        let bytes = B64.decode(data.trim()).map_err(|e| format!("bad file data: {e}"))?;
        let mut im = smf::import(&bytes, MAX_CLIP_TICKS)?;
        let (existing, old_cc): (Vec<u64>, Vec<u8>) = {
            let e = self.engine.lock().unwrap();
            let c = e.project.clips.get(clip).ok_or_else(|| format!("no clip '{clip}'"))?;
            (c.notes.iter().map(|n| n.id).collect(), c.cc.iter().map(|e| e.cc).collect())
        };
        let notes: Vec<Note> = std::mem::take(&mut im.notes);
        let mut cmds = vec![
            Command::DeleteNotes { clip: clip.into(), ids: existing },
            Command::SetClip { clip: clip.into(), length_ticks: Some(im.length_ticks), key: None, scale: None },
        ];
        // The file's controllers replace the clip's CC lanes.
        let mut numbers: std::collections::BTreeSet<u8> = old_cc.into_iter().collect();
        numbers.extend(im.cc.iter().map(|e| e.cc));
        for cc in numbers {
            cmds.push(Command::SetCc { clip: clip.into(), cc, events: im.cc.iter().filter(|e| e.cc == cc).cloned().collect() });
        }
        cmds.push(Command::AddNotes { clip: clip.into(), notes });
        let (out, rev) = self.apply(Command::Batch { cmds })?;
        Ok((out, rev, im))
    }

    /// Returns a reply for the sending client, if any.
    async fn handle(self: &Arc<Self>, msg: ClientMsg) -> Option<String> {
        match msg {
            ClientMsg::Cmd { req_id, cmd } => Some(Self::ack(req_id, self.apply(cmd))),
            ClientMsg::Play { from_tick, song } => {
                self.commit_take();
                if song {
                    self.player.play_song(from_tick.unwrap_or(0));
                } else {
                    self.player.play(from_tick.unwrap_or(0));
                }
                None
            }
            ClientMsg::Stop => {
                self.commit_take();
                self.player.stop();
                None
            }
            ClientMsg::Focus { track } => {
                self.input.focus(track, &self.engine.lock().unwrap().project);
                None
            }
            ClientMsg::Record { on } => {
                if !on {
                    self.commit_take();
                }
                self.input.set_armed(on);
                self.broadcast(self.transport_msg());
                None
            }
            ClientMsg::ImportMid { req_id, clip, data } => Some(match self.import_mid(&clip, &data) {
                Ok((out, rev, im)) => json!({
                    "type":"ack","reqId":req_id,"ok":true,"ids":out.ids,"rev":rev,
                    "bpm":im.bpm,"dropped":im.dropped,"lengthTicks":im.length_ticks,
                })
                .to_string(),
                Err(err) => json!({"type":"ack","reqId":req_id,"ok":false,"error":err}).to_string(),
            }),
            ClientMsg::AiRequest { req_id, request } => Some(match self.start_ai(request) {
                Ok(clip) => json!({"type":"ack","reqId":req_id,"ok":true,"clip":clip}).to_string(),
                Err(err) => json!({"type":"ack","reqId":req_id,"ok":false,"error":err}).to_string(),
            }),
            ClientMsg::AiKeep { req_id, clip, candidate, bars } => {
                let bars = bars.map(|[a, b]| (a.min(b), a.max(b)));
                Some(Self::ack(req_id, self.keep_ai(&clip, candidate, bars)))
            }
            ClientMsg::AiDiscard { clip, reset } => {
                self.discard_ai(&clip, reset);
                None
            }
            ClientMsg::AiCancel { clip } => {
                self.cancel_ai(&clip);
                None
            }
            ClientMsg::AiAudition { clip, candidate } => {
                self.set_audition(&clip, candidate);
                self.broadcast(self.ai_msg());
                None
            }
            ClientMsg::SongPlan { req_id, request } => Some(Self::ack_unit(req_id, self.start_song_plan(request))),
            ClientMsg::SongFill { req_id, request } => Some(Self::ack_unit(req_id, self.start_song_fill(request))),
            ClientMsg::SongApprove { req_id, plan } => Some(Self::ack(req_id, self.approve_song(plan))),
            ClientMsg::SongKeep { req_id, section } => Some(Self::ack(req_id, self.keep_song(section))),
            ClientMsg::SongDiscard { section } => {
                self.discard_song(section);
                None
            }
            ClientMsg::SongAudition { section } => {
                self.audition_song(section);
                None
            }
            ClientMsg::SongCancel => {
                self.cancel_song();
                None
            }
            ClientMsg::PatchParam { track, param, value } => {
                self.patch_param(&track, param, value).err().map(|e| json!({"type":"ack","reqId":null,"ok":false,"error":e}).to_string())
            }
            ClientMsg::SendPatch { track } => {
                self.sync_patches(Some(&track));
                None
            }
            ClientMsg::ParseSyx { req_id, data } => Some(
                match B64.decode(data.trim()).map_err(|e| format!("bad file data: {e}")).and_then(|b| crate::dx7::parse_syx(&b)) {
                    Ok(voices) => json!({"type":"ack","reqId":req_id,"ok":true,"voices":voices}).to_string(),
                    Err(err) => json!({"type":"ack","reqId":req_id,"ok":false,"error":err}).to_string(),
                },
            ),
            ClientMsg::ExportSyx { req_id, patches } => Some(match self.export_syx(&patches) {
                Ok((name, bytes)) => json!({"type":"ack","reqId":req_id,"ok":true,"name":name,"data":B64.encode(bytes)}).to_string(),
                Err(err) => json!({"type":"ack","reqId":req_id,"ok":false,"error":err}).to_string(),
            }),
            ClientMsg::PatchAi { req_id, request } => Some(Self::ack_unit(req_id, self.start_patch_ai(request))),
            ClientMsg::PatchKeep { req_id, track, candidate, as_new } => Some(Self::ack(req_id, self.keep_patch(&track, candidate, as_new))),
            ClientMsg::PatchTry { track, candidate } => {
                self.try_patch(&track, candidate);
                None
            }
            ClientMsg::PatchDiscard { track } => {
                self.discard_patch_ai(&track);
                None
            }
            ClientMsg::PatchCancel { track } => {
                self.cancel_patch_ai(&track);
                None
            }
            ClientMsg::ExportMid { req_id, tracks, bars, song } => {
                let r = {
                    let e = self.engine.lock().unwrap();
                    let len = bars.map(|b| b.clamp(1, 256) * PPQ * 4);
                    smf::export(&e.project, tracks.as_deref(), len, song).map(|b| (e.project.meta.name.clone(), b))
                };
                Some(match r {
                    Ok((name, bytes)) => json!({
                        "type":"ack","reqId":req_id,"ok":true,"name":format!("{name}.mid"),"data":B64.encode(bytes),
                    })
                    .to_string(),
                    Err(err) => json!({"type":"ack","reqId":req_id,"ok":false,"error":err}).to_string(),
                })
            }
            ClientMsg::Save { req_id } => {
                let r = self.save_now().await;
                Some(json!({"type":"ack","reqId":req_id,"ok":r.is_ok(),"error":r.err().map(|e| e.to_string())}).to_string())
            }
            ClientMsg::AiLogin { req_id, key } => Some(Self::ack_unit(req_id, self.login(&key).await)),
            ClientMsg::AiLogout { req_id } => Some(Self::ack_unit(req_id, self.logout())),
            ClientMsg::Ports => {
                let b = self.backend.clone();
                let (outputs, inputs) = tokio::task::spawn_blocking(move || (b.output_names(), b.input_names()))
                    .await
                    .unwrap_or_default();
                Some(json!({"type":"ports","outputs":outputs,"inputs":inputs}).to_string())
            }
        }
    }

    pub async fn save_now(self: &Arc<Self>) -> anyhow::Result<()> {
        let project = {
            let mut e = self.engine.lock().unwrap();
            e.dirty = false;
            e.project.clone()
        };
        let dir = self.dir.clone();
        let r = tokio::task::spawn_blocking(move || store::save(&dir, &project)).await?;
        if r.is_err() {
            self.engine.lock().unwrap().dirty = true;
        }
        r
    }

    /// Host must be loopback or explicitly allowed (DNS-rebinding guard);
    /// Origin, when sent, must be this same host (cross-site WebSocket guard);
    /// non-loopback peers need the bearer token.
    fn authorize(&self, peer: SocketAddr, headers: &HeaderMap, query_token: Option<&str>) -> Result<(), &'static str> {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).ok_or("missing Host")?;
        let host_name = host_without_port(host);
        let host_ok = matches!(host_name, "localhost" | "127.0.0.1" | "[::1]")
            || self.allow_hosts.iter().any(|h| h.eq_ignore_ascii_case(host_name));
        if !host_ok {
            return Err("Host not allowed");
        }
        if let Some(origin) = headers.get(header::ORIGIN) {
            let origin = origin.to_str().map_err(|_| "bad Origin")?;
            let same = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"));
            if same.map(|o| !o.eq_ignore_ascii_case(host)).unwrap_or(true) {
                return Err("Origin not allowed");
            }
        }
        if !peer.ip().is_loopback() {
            let expected = self.token.as_deref().ok_or("remote access disabled")?;
            let bearer = headers
                .get(header::AUTHORIZATION)
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.strip_prefix("Bearer "));
            let given = bearer.or(query_token).ok_or("token required")?;
            if !constant_time_eq(given.as_bytes(), expected.as_bytes()) {
                return Err("bad token");
            }
        }
        Ok(())
    }
}

fn host_without_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.split_inclusive(']').next().unwrap_or(host);
    }
    host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Lets the UI tell "wrong or missing token" apart from "daemon down".
async fn auth_handler(
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    match app.authorize(peer, &headers, q.get("token").map(|s| s.as_str())) {
        Ok(()) => (StatusCode::OK, "ok").into_response(),
        Err(why) => (StatusCode::FORBIDDEN, why).into_response(),
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(app): State<Arc<App>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    if let Err(why) = app.authorize(peer, &headers, q.get("token").map(|s| s.as_str())) {
        tracing::warn!("rejected WebSocket from {peer}: {why}");
        return (StatusCode::FORBIDDEN, why).into_response();
    }
    ws.on_upgrade(move |socket| client(socket, app, peer))
}

impl App {
    /// Everything a client needs to be in sync, e.g. on connect or after lagging.
    fn full_sync(&self) -> Vec<String> {
        vec![self.state_msg(), self.transport_msg(), self.ai_msg(), self.song_msg(), self.patch_msg()]
    }

    /// The current AI provider, if any (requests in flight keep the one they started with).
    pub(crate) fn provider(&self) -> Option<Arc<dyn Provider>> {
        self.ai.read().unwrap().clone()
    }

    fn set_provider(&self, p: Option<Arc<dyn Provider>>, login: Login) {
        *self.ai.write().unwrap() = p;
        *self.ai_login.lock().unwrap() = login;
        self.broadcast(self.ai_msg());
        self.broadcast(self.song_msg());
        self.broadcast(self.patch_msg());
    }

    /// Log in with a Claude Platform API key: check it, save it, turn AI on.
    pub(crate) async fn login(&self, key: &str) -> Result<(), String> {
        if *self.ai_login.lock().unwrap() == Login::Env {
            return Err("this daemon uses ANTHROPIC_API_KEY; unset it and restart to log in here".into());
        }
        let c = crate::claude::Claude::with_key(key).ok_or("paste an API key")?;
        c.check().await?;
        crate::claude::save_key(key).map_err(|e| format!("could not save the key: {e}"))?;
        self.set_provider(Some(Arc::new(c)), Login::Saved);
        tracing::info!("logged in to Claude; AI on");
        Ok(())
    }

    /// Forget the saved key and turn AI off.
    pub(crate) fn logout(&self) -> Result<(), String> {
        if *self.ai_login.lock().unwrap() == Login::Env {
            return Err("this daemon uses ANTHROPIC_API_KEY; unset it and restart to log out".into());
        }
        crate::claude::remove_saved_key().map_err(|e| format!("could not remove the saved key: {e}"))?;
        self.set_provider(None, Login::None);
        tracing::info!("logged out of Claude; AI off");
        Ok(())
    }
}

/// Where the API key came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Login {
    None,
    /// `ANTHROPIC_API_KEY`: fixed for the life of the daemon.
    Env,
    /// Saved by logging in from the UI.
    Saved,
}

impl Login {
    pub(crate) fn as_str(self) -> Option<&'static str> {
        match self {
            Login::None => None,
            Login::Env => Some("env"),
            Login::Saved => Some("saved"),
        }
    }
}

/// Counts a client for as long as it is connected.
struct ClientGuard(Arc<App>);
impl ClientGuard {
    fn new(app: Arc<App>) -> Self {
        app.clients.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        app.broadcast(app.transport_msg());
        ClientGuard(app)
    }
}
impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        self.0.broadcast(self.0.transport_msg());
    }
}

/// Pings keep idle connections (e.g. over a VPN or proxy) from being dropped.
const KEEPALIVE: Duration = Duration::from_secs(20);

async fn client(mut socket: WebSocket, app: Arc<App>, peer: SocketAddr) {
    tracing::info!("client connected: {peer}");
    let mut rx = app.tx.subscribe();
    let _guard = ClientGuard::new(app.clone());
    let hello = json!({"type":"hello","ppq":crate::model::PPQ,"version":env!("CARGO_PKG_VERSION")}).to_string();
    for m in std::iter::once(hello).chain(app.full_sync()) {
        if socket.send(Message::Text(m.into())).await.is_err() {
            return;
        }
    }
    let mut ping = tokio::time::interval(KEEPALIVE);
    ping.tick().await;
    loop {
        tokio::select! {
            _ = ping.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() { break }
            }
            incoming = socket.recv() => {
                let Some(Ok(msg)) = incoming else { break };
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Close(_) => break,
                    _ => continue,
                };
                let reply = match serde_json::from_str::<ClientMsg>(&text) {
                    Ok(m) => app.handle(m).await,
                    Err(e) => {
                        let req = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("reqId").cloned());
                        Some(json!({"type":"ack","reqId":req,"ok":false,"error":format!("bad message: {e}")}).to_string())
                    }
                };
                if let Some(r) = reply {
                    if socket.send(Message::Text(r.into())).await.is_err() { break; }
                }
            }
            out = rx.recv() => {
                match out {
                    Ok(m) => if socket.send(Message::Text(m.to_string().into())).await.is_err() { break },
                    // Too slow to keep up: skip what was missed and resync everything.
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::info!("client {peer} lagged {n} messages; resyncing");
                        let mut ok = true;
                        for m in app.full_sync() {
                            if socket.send(Message::Text(m.into())).await.is_err() { ok = false; break }
                        }
                        if !ok { break }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
    tracing::info!("client disconnected: {peer}");
}

pub async fn serve(cfg: Config, backend: Arc<dyn MidiBackend>) -> anyhow::Result<()> {
    for b in std::iter::once(&cfg.bind).chain(&cfg.extra_binds) {
        if !b.ip().is_loopback() && cfg.token.is_none() {
            anyhow::bail!("binding to {b} requires --token (or TAKT_TOKEN)");
        }
    }
    let name = cfg.project_dir.file_name().and_then(|n| n.to_str()).unwrap_or("untitled").to_string();
    let project = store::load_or_create(&cfg.project_dir, &name)?;
    let profiles = profile::load(&cfg.project_dir)?;
    tracing::info!(
        "project '{}' at {} ({} device profiles)",
        project.meta.name,
        cfg.project_dir.display(),
        profiles.len()
    );
    let player = Player::spawn(backend.clone(), Snapshot::from_project(&project));
    let input = Input::new(player.thru(), player.status.clone());
    input.refresh(&project);
    input.open(backend.as_ref(), &project.meta.input);
    let (tx, _) = broadcast::channel(256);
    // The environment wins over a key saved by logging in.
    let (provider, login) = match crate::claude::Claude::from_env() {
        Some(c) => (Some(Arc::new(c) as Arc<dyn Provider>), Login::Env),
        None => match crate::claude::load_saved_key().and_then(|k| crate::claude::Claude::with_key(&k)) {
            Some(c) => (Some(Arc::new(c) as Arc<dyn Provider>), Login::Saved),
            None => (None, Login::None),
        },
    };
    match &provider {
        Some(_) => tracing::info!("AI on ({}): {} (writing), {} (variations)", login.as_str().unwrap_or(""), cfg.ai.model, cfg.ai.fast_model),
        None => tracing::info!("AI off: log in to Claude in the UI, or set ANTHROPIC_API_KEY"),
    }
    let app = Arc::new(App {
        engine: Mutex::new(Engine::with_profiles(project, profiles)),
        player,
        input,
        backend,
        tx,
        dir: cfg.project_dir.clone(),
        token: cfg.token,
        allow_hosts: cfg.allow_hosts,
        ai: std::sync::RwLock::new(provider),
        ai_login: Mutex::new(login),
        ai_cfg: cfg.ai,
        sessions: Mutex::default(),
        audition: Mutex::new(None),
        song: Mutex::default(),
        patch_ai: Mutex::default(),
        patch_sent: Mutex::default(),
        clients: Default::default(),
    });
    // Recall: every routed FM track gets its voice on load.
    app.sync_patches(None);

    // Auto-save shortly after edits.
    {
        let app = app.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(750));
            loop {
                iv.tick().await;
                if app.engine.lock().unwrap().dirty {
                    if let Err(e) = app.save_now().await {
                        tracing::error!("auto-save failed: {e:#}");
                    }
                }
            }
        });
    }
    // Reopen the input keyboard if it was unplugged or missing at start.
    {
        let app = app.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(3));
            loop {
                iv.tick().await;
                let pattern = app.engine.lock().unwrap().project.meta.input.clone();
                let a = app.clone();
                let _ = tokio::task::spawn_blocking(move || a.input.open(a.backend.as_ref(), &pattern)).await;
            }
        });
    }
    // Playhead updates.
    {
        let app = app.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(33));
            let mut was_playing = false;
            loop {
                iv.tick().await;
                let playing = app.player.is_playing();
                if (playing || was_playing) && app.tx.receiver_count() > 0 {
                    app.broadcast(app.transport_msg());
                }
                was_playing = playing;
            }
        });
    }

    if !cfg.ui_dir.join("index.html").exists() {
        tracing::warn!("UI not found at {} (run `npm run build` in ui/)", cfg.ui_dir.display());
    }
    let router = Router::new()
        .route("/ws", get(ws_handler))
        .route("/api/auth", get(auth_handler))
        .fallback_service(ServeDir::new(&cfg.ui_dir))
        .with_state(app.clone());
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = stop_tx.send(true);
    });
    let mut servers = vec![];
    for b in std::iter::once(cfg.bind).chain(cfg.extra_binds.iter().copied()) {
        let listener = tokio::net::TcpListener::bind(b).await.with_context(|| format!("listen on {b}"))?;
        tracing::info!("listening on http://{b}");
        let mut stop = stop_rx.clone();
        servers.push(tokio::spawn(
            axum::serve(listener, router.clone().into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move {
                    let _ = stop.wait_for(|s| *s).await;
                })
                .into_future(),
        ));
    }
    for s in servers {
        s.await??;
    }
    app.commit_take();
    app.player.stop();
    app.save_now().await?;
    tracing::info!("saved, bye");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch;
    use crate::midi::Mock;
    use crate::model::Project;

    fn app(token: Option<&str>) -> App {
        app_on(Arc::new(Mock::new(vec![])), token)
    }

    fn app_on(backend: Arc<dyn MidiBackend>, token: Option<&str>) -> App {
        let player = Player::spawn(backend.clone(), Snapshot::default());
        App {
            engine: Mutex::new(Engine::new(Project::new("t"))),
            input: Input::new(player.thru(), player.status.clone()),
            player,
            backend,
            tx: broadcast::channel(4).0,
            dir: PathBuf::new(),
            token: token.map(String::from),
            allow_hosts: vec!["old.tail1234.ts.net".into()],
            ai: std::sync::RwLock::new(None),
            ai_login: Mutex::new(Login::None),
            ai_cfg: ai::Config::default(),
            sessions: Mutex::default(),
            audition: Mutex::new(None),
            song: Mutex::default(),
            patch_ai: Mutex::default(),
            patch_sent: Mutex::default(),
            clients: Default::default(),
        }
    }

    fn headers(host: &str, origin: Option<&str>, auth: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, host.parse().unwrap());
        if let Some(o) = origin {
            h.insert(header::ORIGIN, o.parse().unwrap());
        }
        if let Some(a) = auth {
            h.insert(header::AUTHORIZATION, a.parse().unwrap());
        }
        h
    }

    #[test]
    fn auth_rules() {
        let a = app(Some("s3cret"));
        let local: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let remote: SocketAddr = "100.64.0.2:5000".parse().unwrap();
        let ok = |p, h: &HeaderMap, q| a.authorize(p, h, q).is_ok();

        assert!(ok(local, &headers("127.0.0.1:7878", Some("http://127.0.0.1:7878"), None), None));
        assert!(ok(local, &headers("localhost:7878", None, None), None));
        // cross-site page
        assert!(!ok(local, &headers("127.0.0.1:7878", Some("http://evil.example"), None), None));
        // DNS rebinding: attacker host resolving to loopback
        assert!(!ok(local, &headers("evil.example:7878", Some("http://evil.example:7878"), None), None));
        // remote peers need the token
        let ts = headers("old.tail1234.ts.net:7878", Some("http://old.tail1234.ts.net:7878"), None);
        assert!(!ok(remote, &ts, None));
        assert!(!ok(remote, &ts, Some("wrong")));
        assert!(ok(remote, &ts, Some("s3cret")));
        let bearer = headers("old.tail1234.ts.net:7878", None, Some("Bearer s3cret"));
        assert!(ok(remote, &bearer, None));
        assert!(!app(None).authorize(remote, &ts, Some("s3cret")).is_ok());
    }

    #[test]
    fn client_message_shapes() {
        let m: ClientMsg = serde_json::from_str(r#"{"type":"cmd","reqId":4,"cmd":{"op":"undo"}}"#).unwrap();
        assert!(matches!(m, ClientMsg::Cmd { req_id: Some(4), cmd: Command::Undo }));
        let m: ClientMsg = serde_json::from_str(r#"{"type":"play","fromTick":960}"#).unwrap();
        assert!(matches!(m, ClientMsg::Play { from_tick: Some(960), song: false }));
        let m: ClientMsg = serde_json::from_str(r#"{"type":"focus","track":"track-2"}"#).unwrap();
        assert!(matches!(m, ClientMsg::Focus { track: Some(_) }));
        let m: ClientMsg = serde_json::from_str(r#"{"type":"exportMid","reqId":1}"#).unwrap();
        assert!(matches!(m, ClientMsg::ExportMid { tracks: None, bars: None, song: false, .. }));
    }

    /// Answers with one canned message per call; an empty queue fails the call.
    struct MockAi {
        replies: Mutex<Vec<Value>>,
        bodies: Mutex<Vec<Value>>,
    }
    impl Provider for MockAi {
        fn send(&self, body: Value, progress: ai::Progress) -> ai::BoxFut<Result<Value, String>> {
            self.bodies.lock().unwrap().push(body);
            let r = self.replies.lock().unwrap().pop().ok_or_else(|| "network down".to_string());
            progress(1000);
            Box::pin(async move { r })
        }
    }

    fn reply(notes: &str) -> Value {
        let text = format!(r#"{{"candidates":[{{"name":"Lift","comment":"up a step","notes":[{notes}]}},{{"name":"Empty","comment":"","notes":[]}}]}}"#);
        json!({"model": "claude-haiku-5-5", "stop_reason": "end_turn", "usage": {"output_tokens": 5},
               "content": [{"type": "thinking", "thinking": "", "signature": "s"}, {"type": "text", "text": text}]})
    }

    async fn settle(a: &Arc<App>) {
        for _ in 0..100 {
            if !a.ai_msg().contains(r#""status":"running""#) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("AI request never finished");
    }

    #[tokio::test]
    async fn ai_request_audition_keep_and_follow_up() {
        let dir = tempfile::tempdir().unwrap();
        let mock = Arc::new(MockAi {
            replies: Mutex::new(vec![
                reply(r#"{"pitch":64,"start":0,"length":240,"velocity":80}"#),
                reply(r#"{"pitch":62,"start":0,"length":240,"velocity":80}"#),
            ]),
            bodies: Mutex::new(vec![]),
        });
        let mut base = app(None);
        base.dir = dir.path().to_path_buf();
        base.ai = std::sync::RwLock::new(Some(mock.clone()));
        let a = Arc::new(base);
        let note = Note { id: 0, pitch: 60, start: 0, length: 240, velocity: 100, muted: false, chance: 100 };
        a.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![note] }).unwrap();

        let req: AiRequest = serde_json::from_value(json!({"clip": "clip-1", "action": "vary"})).unwrap();
        assert_eq!(a.start_ai(req.clone()).unwrap(), "clip-1");
        settle(&a).await;
        let msg: Value = serde_json::from_str(&a.ai_msg()).unwrap();
        let session = &msg["sessions"]["clip-1"];
        assert_eq!(session["status"], "idle", "{msg}");
        assert_eq!(session["candidates"].as_array().unwrap().len(), 2);
        assert_eq!(session["candidates"][0]["notes"][0]["pitch"], 62);
        assert_eq!(mock.bodies.lock().unwrap()[0]["model"], "claude-haiku-5-5");

        a.set_audition("clip-1", Some(1));
        assert_eq!(a.audition.lock().unwrap().as_ref().unwrap().1[0].pitch, 62);

        // A follow-up continues the conversation: user, assistant, user.
        let follow = AiRequest { follow_up: true, prompt: "higher".into(), ..req };
        a.start_ai(follow).unwrap();
        settle(&a).await;
        let sent = mock.bodies.lock().unwrap()[1].clone();
        assert_eq!(sent["messages"].as_array().unwrap().len(), 3);
        assert_eq!(sent["messages"][1]["content"][0]["signature"], "s", "thinking blocks are replayed unchanged");
        assert!(a.audition.lock().unwrap().is_none(), "new candidates stop the audition");

        a.keep_ai("clip-1", 1, None).unwrap();
        let pitches = |a: &App| a.engine.lock().unwrap().project.clips["clip-1"].notes.iter().map(|n| n.pitch).collect::<Vec<_>>();
        assert_eq!(pitches(&a), vec![64]);
        a.apply(Command::Undo).unwrap();
        assert_eq!(pitches(&a), vec![60], "keeping is one undo step");

        let hist: Value = serde_json::from_slice(&std::fs::read(dir.path().join("history/clip-1.json")).unwrap()).unwrap();
        assert_eq!(hist["messages"].as_array().unwrap().len(), 4);
        assert!(hist["log"].as_array().unwrap().iter().any(|e| e["event"] == "kept"));

        // A failed call leaves no dangling user turn.
        let req: AiRequest = serde_json::from_value(json!({"clip": "clip-1", "action": "vary", "followUp": true})).unwrap();
        a.start_ai(req).unwrap();
        settle(&a).await;
        let msg: Value = serde_json::from_str(&a.ai_msg()).unwrap();
        assert_eq!(msg["sessions"]["clip-1"]["error"], "network down");
        assert_eq!(a.sessions.lock().unwrap()["clip-1"].turns(), 2);

        // Without a key the request is refused up front.
        let off = Arc::new(app(None));
        let req: AiRequest = serde_json::from_value(json!({"clip": "clip-1", "action": "vary"})).unwrap();
        assert!(off.start_ai(req).unwrap_err().contains("ANTHROPIC_API_KEY"));
        let msg: Value = serde_json::from_str(&off.ai_msg()).unwrap();
        assert_eq!((msg["available"].clone(), msg["login"].clone()), (json!(false), Value::Null));
    }

    #[tokio::test]
    async fn env_key_is_not_replaced_or_removed_from_the_ui() {
        let a = app(None);
        *a.ai.write().unwrap() = Some(Arc::new(MockAi { replies: Mutex::new(vec![]), bodies: Mutex::new(vec![]) }));
        *a.ai_login.lock().unwrap() = Login::Env;
        assert!(a.login("sk-ant-other").await.unwrap_err().contains("ANTHROPIC_API_KEY"));
        assert!(a.logout().unwrap_err().contains("ANTHROPIC_API_KEY"));
        assert!(a.provider().is_some());
        let msg: Value = serde_json::from_str(&a.ai_msg()).unwrap();
        assert_eq!(msg["login"], "env");
    }

    fn text_reply(text: &str) -> Value {
        json!({"model": "claude-opus-5-5", "stop_reason": "end_turn", "usage": {"output_tokens": 5},
               "content": [{"type": "text", "text": text}]})
    }

    async fn settle_song(a: &Arc<App>) {
        for _ in 0..100 {
            if !a.song_msg().contains(r#""status":"running""#) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("song AI request never finished");
    }

    #[tokio::test]
    async fn song_plan_approve_fill_audition_keep() {
        let dir = tempfile::tempdir().unwrap();
        let plan = r#"{"comment":"short","sections":[
            {"name":"Intro","bars":4,"description":"sparse","roles":[{"track":"track-1","role":"rest"}]},
            {"name":"Drop","bars":8,"description":"full","roles":[{"track":"track-1","role":"lead"}]}]}"#;
        let fill = r#"{"comment":"hook","parts":[{"track":"track-1","bars":2,"notes":[{"pitch":72,"start":0,"length":480,"velocity":100}]}]}"#;
        // Replies pop from the end.
        let mock = Arc::new(MockAi { replies: Mutex::new(vec![text_reply(fill), text_reply(plan)]), bodies: Mutex::new(vec![]) });
        let mut base = app(None);
        base.dir = dir.path().to_path_buf();
        base.ai = std::sync::RwLock::new(Some(mock.clone()));
        let a = Arc::new(base);

        let req: song::PlanRequest = serde_json::from_value(json!({"prompt": "techno, 12 bars"})).unwrap();
        a.start_song_plan(req).unwrap();
        settle_song(&a).await;
        let msg: Value = serde_json::from_str(&a.song_msg()).unwrap();
        assert_eq!(msg["draft"]["sections"][1]["name"], "Drop", "{msg}");
        assert_eq!(mock.bodies.lock().unwrap()[0]["output_config"]["format"]["schema"]["required"][1], "sections");

        let draft: crate::model::SongPlan = serde_json::from_value(msg["draft"].clone()).unwrap();
        a.approve_song(draft).unwrap();
        {
            let e = a.engine.lock().unwrap();
            assert_eq!(e.project.meta.markers.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), vec!["Intro", "Drop"]);
        }
        assert!(a.song_msg().contains(r#""draft":null"#));

        // The intro rests: nothing to write there.
        let fill_req = |i: usize| serde_json::from_value::<song::FillRequest>(json!({"section": i})).unwrap();
        assert!(a.start_song_fill(fill_req(0)).unwrap_err().contains("no track plays"));
        a.start_song_fill(fill_req(1)).unwrap();
        settle_song(&a).await;
        let msg: Value = serde_json::from_str(&a.song_msg()).unwrap();
        assert_eq!(msg["candidates"][0]["parts"][0]["clip"], "drop-track-1", "{msg}");

        // Auditioning plays the written section in the song without changing the project.
        a.audition_song(Some(1));
        {
            let e = a.engine.lock().unwrap();
            let snap = a.snapshot(&e);
            assert_eq!(snap.song_end, (PPQ * 4 * 12) as u64);
            assert!(!e.project.clips.contains_key("drop-track-1"));
        }
        a.keep_song(1).unwrap();
        assert!(a.song.lock().unwrap().audition.is_none());
        let placed = |a: &App| a.engine.lock().unwrap().project.meta.placements.iter().map(|x| x.clip.clone()).collect::<Vec<_>>();
        // Only the drop's bars change; clip-1 still plays the intro.
        assert_eq!(placed(&a), vec!["clip-1", "drop-track-1"]);
        a.apply(Command::Undo).unwrap();
        assert_eq!(placed(&a), vec!["clip-1"], "keeping is one undo step");
        let hist: Value = serde_json::from_slice(&std::fs::read(dir.path().join("history/song.json")).unwrap()).unwrap();
        assert!(hist["log"].as_array().unwrap().iter().any(|e| e["event"] == "kept"));
    }

    #[tokio::test]
    async fn patches_recall_tweak_and_ai_keep() {
        use crate::dx7::{self, Voice};
        use crate::model::Patch;
        let mock = Arc::new(Mock::new(vec!["FM-1".into()]));
        let sent = mock.sent.clone();
        let mut base = app_on(mock, None);
        let voice_json = serde_json::to_string(&patch::to_ai(&Voice { name: "GLASS".into(), algorithm: 4, ..Voice::init() })).unwrap();
        let text = format!(r#"{{"candidates":[{{"comment":"bell","voice":{voice_json}}}]}}"#);
        base.ai = std::sync::RwLock::new(Some(Arc::new(MockAi { replies: Mutex::new(vec![text_reply(&text)]), bodies: Mutex::new(vec![]) })));
        let a = Arc::new(base);
        let dumps = || -> Vec<Vec<u8>> {
            std::thread::sleep(Duration::from_millis(50));
            sent.lock().unwrap().iter().filter(|(_, _, m)| m[0] == 0xF0).map(|(_, _, m)| m.clone()).collect()
        };

        // Routing an FM track that has a patch sends the voice once.
        let mut t = a.engine.lock().unwrap().project.meta.tracks[0].clone();
        a.apply(Command::SetPatch { patch: Patch { id: "keys".into(), voice: Voice::init() } }).unwrap();
        t.device = "fm1".into();
        t.port = "FM-1".into();
        t.channel = 2;
        t.patch = Some("keys".into());
        a.apply(Command::UpdateTrack { track: t.clone() }).unwrap();
        let d = dumps();
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].len(), dx7::SINGLE_VOICE_SYX_LEN);
        assert_eq!(d[0][2], 1, "track channel 2");

        // A live tweak sends one parameter; committing the same voice sends nothing more.
        a.patch_param("track-1", 134, 7).unwrap();
        let d = dumps();
        assert_eq!(d.last().unwrap(), &dx7::param_change(2, 134, 7).unwrap().to_vec());
        a.apply(Command::SetPatch { patch: Patch { id: "keys".into(), voice: Voice { algorithm: 7, ..Voice::init() } } }).unwrap();
        assert_eq!(dumps().len(), 2);
        // Undo changes the voice: the device gets it back.
        a.apply(Command::Undo).unwrap();
        assert_eq!(dumps().len(), 3);
        assert!(a.patch_param("nope", 1, 1).is_err());

        // AI: try sends the candidate, discard puts the patch back, keep replaces it.
        a.start_patch_ai(patch::PatchRequest { track: "track-1".into(), prompt: "glass".into(), mutate: false, count: 1 }).unwrap();
        for _ in 0..100 {
            if !a.patch_msg().contains(r#""status":"running""#) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        a.try_patch("track-1", Some(1));
        assert_eq!(&dumps().last().unwrap()[6 + 145..6 + 150], b"GLASS");
        a.keep_patch("track-1", 1, true).unwrap();
        let e = a.engine.lock().unwrap();
        assert_eq!(e.project.meta.tracks[0].patch.as_deref(), Some("glass"));
        assert_eq!(e.project.patches["glass"].voice.algorithm, 4);
        assert!(e.project.patches.contains_key("keys"));
        drop(e);
        let n = dumps().len();
        // The kept voice is what the device already has.
        a.sync_patches(None);
        assert_eq!(dumps().len(), n);
        let (name, bank) = a.export_syx(&["keys".into(), "glass".into()]).unwrap();
        assert!(name.ends_with("-bank.syx"));
        assert_eq!(dx7::parse_syx(&bank).unwrap()[1].name, "GLASS");
    }

    #[tokio::test]
    async fn import_replaces_clip_in_one_undo_step() {
        let a = Arc::new(app(None));
        let note = Note { id: 0, pitch: 50, start: 0, length: 100, velocity: 100, muted: false, chance: 100 };
        a.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![note] }).unwrap();
        let bytes = {
            let mut p = Project::new("x");
            let c = p.clips.get_mut("clip-1").unwrap();
            c.length_ticks = PPQ * 4 * 2;
            c.notes = vec![Note { id: 1, pitch: 62, start: 4000, length: 240, velocity: 90, muted: false, chance: 100 }];
            smf::export(&p, None, None, false).unwrap()
        };
        let reply = a
            .handle(ClientMsg::ImportMid { req_id: Some(7), clip: "clip-1".into(), data: B64.encode(bytes) })
            .await
            .unwrap();
        assert!(reply.contains(r#""ok":true"#), "{reply}");
        {
            let e = a.engine.lock().unwrap();
            let c = &e.project.clips["clip-1"];
            assert_eq!(c.length_ticks, PPQ * 8);
            assert_eq!(c.notes.iter().map(|n| (n.pitch, n.start)).collect::<Vec<_>>(), vec![(62, 4000)]);
        }
        a.apply(Command::Undo).unwrap();
        let e = a.engine.lock().unwrap();
        assert_eq!(e.project.clips["clip-1"].notes[0].pitch, 50);
        assert_eq!(e.project.clips["clip-1"].length_ticks, PPQ * 16);
    }
}
