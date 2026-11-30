//! Master clock and note scheduler on a dedicated thread.
//!
//! Each track loops its clip; clip lengths may differ (polymeter). Swing is
//! applied here, at playback, so stored notes stay on the grid. Note-offs
//! are tracked per sounding note rather than recomputed from the clip, so
//! editing a clip mid-play never leaves a hanging note. The thread also
//! forwards play-through messages from the input keyboard.
//!
//! Song mode plays the playlist instead: each placement loops its clip over
//! its length, and the song loops over the loop region (or the whole song).
//! The scheduler's tick keeps counting up; [`SongMap`] folds it into a song
//! position.

use crate::midi::{MidiBackend, MidiOut};
use crate::model::{CcEvent, Clip, Note, PPQ, Project, SWING_MIN};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// 24 MIDI clocks per quarter note.
pub const TICKS_PER_CLOCK: u64 = (PPQ / 24) as u64;

#[derive(Debug, Clone)]
pub struct PlayTrack {
    pub port: String,
    pub channel: u8,
    pub swing: u8,
    pub clip: Clip,
}

/// A clip placed in the song, in song ticks.
#[derive(Debug, Clone)]
pub struct SongItem {
    pub start: u64,
    pub length: u64,
    pub clip: Clip,
}

#[derive(Debug, Clone)]
pub struct SongTrack {
    pub port: String,
    pub channel: u8,
    pub swing: u8,
    pub items: Vec<SongItem>,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub bpm: f64,
    /// Pattern mode: each track loops its current clip.
    pub tracks: Vec<PlayTrack>,
    /// Song mode: the playlist.
    pub song: Vec<SongTrack>,
    pub song_end: u64,
    pub loop_region: Option<(u64, u64)>,
    pub clock_out: Vec<String>,
}

/// Folds the scheduler's ever-increasing tick into a song position: playback
/// runs from the start tick to `end`, then repeats `[start, end)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SongMap {
    pub start: u64,
    pub end: u64,
}

impl SongMap {
    /// The loop for playback from `from`: the loop region if `from` is before
    /// its end, else the whole song. Returns the map and the (possibly reset) start tick.
    pub fn new(snap: &Snapshot, from: u64) -> (Self, u64) {
        if let Some((a, b)) = snap.loop_region {
            if from < b && a < b {
                return (SongMap { start: a, end: b }, from);
            }
        }
        let end = snap.song_end.max(1);
        (SongMap { start: 0, end }, if from < end { from } else { 0 })
    }
    pub fn pos(&self, g: u64) -> u64 {
        if g < self.end { g } else { self.start + (g - self.end) % (self.end - self.start) }
    }
    /// Split `[a, b)` into pieces that each map linearly: `(ga, gb, delta)`
    /// with song position = global - delta.
    fn segments(&self, a: u64, b: u64) -> Vec<(u64, u64, u64)> {
        let mut out = vec![];
        let mut g = a;
        while g < b {
            let (seg_end, delta) = if g < self.end {
                (self.end, 0)
            } else {
                let span = self.end - self.start;
                let k = (g - self.end) / span;
                let seg_start = self.end + k * span;
                (seg_start + span, seg_start - self.start)
            };
            let e = seg_end.min(b);
            out.push((g, e, delta));
            g = e;
        }
        out
    }
}

/// A note-on in song mode, in scheduler ticks.
#[derive(Debug, Clone, PartialEq)]
pub struct SongEvent {
    pub tick: u64,
    pub off: u64,
    pub track: usize,
    pub pitch: u8,
    pub velocity: u8,
}

/// Song-mode CC events `(tick, track, cc, value)` with scheduler tick in `[a, b)`.
pub fn song_ccs(snap: &Snapshot, map: &SongMap, a: u64, b: u64) -> Vec<(u64, usize, u8, u8)> {
    let mut out = vec![];
    for (ga, gb, d) in map.segments(a, b) {
        let (pa, pb) = (ga - d, gb - d);
        for (ti, t) in snap.song.iter().enumerate() {
            for it in &t.items {
                let (s, e) = (it.start, it.start + it.length);
                let (la, lb) = (pa.max(s), pb.min(e));
                if la < lb {
                    out.extend(ccs_in(&it.clip, la - s, lb - s).into_iter().map(|(local, c)| (s + local + d, ti, c.cc, c.value)));
                }
            }
        }
    }
    out.sort_by_key(|x| (x.0, x.1));
    out
}

/// Song-mode note-ons with scheduler tick in `[a, b)`. A note is cut at the
/// end of its placement and at the loop point.
pub fn song_events(snap: &Snapshot, map: &SongMap, a: u64, b: u64) -> Vec<SongEvent> {
    let mut out = vec![];
    for (ga, gb, d) in map.segments(a, b) {
        let (pa, pb) = (ga - d, gb - d);
        let wrap = map.end + d;
        for (ti, t) in snap.song.iter().enumerate() {
            for it in &t.items {
                let (s, e) = (it.start, it.start + it.length);
                let (la, lb) = (pa.max(s), pb.min(e));
                if la >= lb {
                    continue;
                }
                for (local, n) in note_ons_in(&it.clip, t.swing, la - s, lb - s) {
                    let tick = s + local + d;
                    let off = (tick + swung_length(n, t.swing)).min(e + d).min(wrap).max(tick + 1);
                    out.push(SongEvent { tick, off, track: ti, pitch: n.pitch, velocity: n.velocity });
                }
            }
        }
    }
    out.sort_by_key(|e| (e.tick, e.track, e.pitch));
    out
}

impl Snapshot {
    pub fn from_project(p: &Project) -> Self {
        let any_solo = p.meta.tracks.iter().any(|t| t.solo);
        let audible = || p.meta.tracks.iter().filter(move |t| !t.port.is_empty() && !t.mute && (!any_solo || t.solo));
        let tracks = audible()
            .filter_map(|t| {
                Some(PlayTrack {
                    port: t.port.clone(),
                    channel: t.channel,
                    swing: t.swing,
                    clip: p.clips.get(&t.clip)?.clone(),
                })
            })
            .collect();
        let song = audible()
            .map(|t| SongTrack {
                port: t.port.clone(),
                channel: t.channel,
                swing: t.swing,
                items: p
                    .meta
                    .placements
                    .iter()
                    .filter(|x| x.track == t.id)
                    .filter_map(|x| {
                        Some(SongItem { start: x.start as u64, length: x.length as u64, clip: p.clips.get(&x.clip)?.clone() })
                    })
                    .collect(),
            })
            .filter(|t| !t.items.is_empty())
            .collect();
        Snapshot {
            bpm: p.meta.bpm,
            tracks,
            song,
            song_end: p.meta.song_end() as u64,
            loop_region: p.meta.loop_region.map(|[a, b]| (a as u64, b as u64)),
            clock_out: p.meta.clock_out.clone(),
        }
    }
}

/// Swing as a time warp over 8th-note pairs of 16ths: the first 16th of each
/// pair stretches and the second compresses, so the off-beat 16th lands at
/// `swing`% of the 8th (50 = straight, 66 = triplet). Notes between grid
/// lines move proportionally.
pub fn swing_warp(t: u64, swing: u8) -> u64 {
    if swing <= SWING_MIN {
        return t;
    }
    let pair = (PPQ / 2) as u64;
    let half = pair / 2;
    let base = t / pair * pair;
    let x = t - base;
    let split = pair * swing as u64 / 100;
    base + if x < half { x * split / half } else { split + (x - half) * (pair - split) / (pair - half) }
}

/// Clip-local onset of a note after swing. Only 8th pairs that fit entirely
/// inside the clip swing, so an onset never crosses the loop point.
pub fn swung_start(start: u32, swing: u8, clip_len: u32) -> u64 {
    let pair = PPQ / 2;
    if (start / pair + 1) * pair <= clip_len { swing_warp(start as u64, swing) } else { start as u64 }
}

pub fn swung_length(n: &Note, swing: u8) -> u64 {
    let a = swing_warp(n.start as u64, swing);
    let b = swing_warp(n.start as u64 + n.length as u64, swing);
    b.saturating_sub(a).max(1)
}

thread_local! {
    /// Seed for note chance rolls on the player thread, new each time playback starts.
    static SEED: std::cell::Cell<u64> = const { std::cell::Cell::new(0x9E37_79B9_7F4A_7C15) };
}

fn mix(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Whether a note plays on loop pass `k`. The roll depends only on the note,
/// the pass and the play's seed, so looking ahead twice gives the same answer.
pub fn plays(n: &Note, k: u64) -> bool {
    n.chance >= 100 || (mix(SEED.get() ^ mix(n.id ^ k.wrapping_mul(0x2545_F491_4F6C_DD1D))) % 100) < n.chance as u64
}

/// CC events of a looping clip with global tick in `[a, b)`.
pub fn ccs_in(clip: &Clip, a: u64, b: u64) -> Vec<(u64, &CcEvent)> {
    let len = clip.length_ticks as u64;
    let mut out = vec![];
    if len == 0 || b <= a || clip.cc.is_empty() {
        return out;
    }
    for k in a / len..=(b - 1) / len {
        for e in &clip.cc {
            let t = k * len + e.tick as u64;
            if e.tick < clip.length_ticks && t >= a && t < b {
                out.push((t, e));
            }
        }
    }
    out.sort_by_key(|(t, _)| *t);
    out
}

/// First CC event at or after `from`.
pub fn next_cc(clip: &Clip, from: u64) -> Option<u64> {
    let len = clip.length_ticks as u64;
    if len == 0 {
        return None;
    }
    let base = from / len * len;
    clip.cc.iter().filter(|e| e.tick < clip.length_ticks).map(|e| {
        let t = base + e.tick as u64;
        if t >= from { t } else { t + len }
    }).min()
}

/// Note-ons of a looping clip with global tick in `[a, b)`.
pub fn note_ons_in(clip: &Clip, swing: u8, a: u64, b: u64) -> Vec<(u64, &Note)> {
    let len = clip.length_ticks as u64;
    let mut out = vec![];
    if len == 0 || b <= a {
        return out;
    }
    for k in a / len..=(b - 1) / len {
        for n in &clip.notes {
            if (n.start as u64) >= len || n.muted {
                continue;
            }
            let t = k * len + swung_start(n.start, swing, clip.length_ticks);
            if t >= a && t < b && plays(n, k) {
                out.push((t, n));
            }
        }
    }
    out.sort_by_key(|(t, _)| *t);
    out
}

/// First note-on at or after `from`.
pub fn next_note_on(clip: &Clip, swing: u8, from: u64) -> Option<u64> {
    let len = clip.length_ticks as u64;
    if len == 0 {
        return None;
    }
    let base = from / len * len;
    clip.notes
        .iter()
        .filter(|n| (n.start as u64) < len && !n.muted)
        .map(|n| {
            let t = base + swung_start(n.start, swing, clip.length_ticks);
            if t >= from { t } else { t + len }
        })
        .min()
}

#[derive(Debug, Clone, Copy)]
pub struct Anchor {
    at: Instant,
    tick: f64,
    bpm: f64,
}

impl Anchor {
    fn ticks_per_sec(&self) -> f64 {
        self.bpm * PPQ as f64 / 60.0
    }
    pub fn tick_at(&self, t: Instant) -> f64 {
        self.tick + t.saturating_duration_since(self.at).as_secs_f64() * self.ticks_per_sec()
    }
    fn instant_of(&self, tick: u64) -> Instant {
        let dt = (tick as f64 - self.tick) / self.ticks_per_sec();
        if dt <= 0.0 { self.at } else { self.at + Duration::from_secs_f64(dt) }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JitterReport {
    pub events: usize,
    pub mean_us: f64,
    pub p99_us: u64,
    pub max_us: u64,
}

#[derive(Default)]
struct Jitter {
    samples: Vec<u32>,
}
impl Jitter {
    fn record(&mut self, late: Duration) {
        if self.samples.len() < 200_000 {
            self.samples.push(late.as_micros().min(u32::MAX as u128) as u32);
        }
    }
    fn report(&self) -> JitterReport {
        if self.samples.is_empty() {
            return JitterReport::default();
        }
        let mut s = self.samples.clone();
        s.sort_unstable();
        JitterReport {
            events: s.len(),
            mean_us: s.iter().map(|&x| x as f64).sum::<f64>() / s.len() as f64,
            p99_us: s[(s.len() * 99 / 100).min(s.len() - 1)] as u64,
            max_us: *s.last().unwrap() as u64,
        }
    }
}

pub struct Status {
    pub playing: AtomicBool,
    pub tick: AtomicU64,
    /// Playing the song (playlist) rather than patterns.
    pub song: AtomicBool,
    /// Song position of `tick` (song mode; equals `tick` in pattern mode).
    pub pos: AtomicU64,
    /// Tempo anchor while playing, so other threads can timestamp input exactly.
    anchor: Mutex<Option<Anchor>>,
    jitter: Mutex<Jitter>,
    pub port_errors: Mutex<Vec<String>>,
}

impl Status {
    pub fn jitter(&self) -> JitterReport {
        self.jitter.lock().unwrap().report()
    }
    /// Song position (global tick, before looping) at `t`, if playing.
    pub fn tick_at(&self, t: Instant) -> Option<f64> {
        self.anchor.lock().unwrap().map(|a| a.tick_at(t))
    }
    fn set_anchor(&self, a: Option<Anchor>) {
        *self.anchor.lock().unwrap() = a;
    }
}

enum Cmd {
    Play { from: u64, song: bool },
    Stop,
    Update(Arc<Snapshot>),
    Thru { port: String, msg: Vec<u8> },
    Shutdown,
}

/// Cloneable handle for sending play-through MIDI from any thread.
#[derive(Clone)]
pub struct Thru(mpsc::Sender<Cmd>);

impl Thru {
    pub fn send(&self, port: &str, msg: &[u8]) {
        let _ = self.0.send(Cmd::Thru { port: port.to_string(), msg: msg.to_vec() });
    }
}

pub struct Player {
    tx: mpsc::Sender<Cmd>,
    pub status: Arc<Status>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Player {
    pub fn spawn(backend: Arc<dyn MidiBackend>, snapshot: Snapshot) -> Self {
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(Status {
            playing: AtomicBool::new(false),
            tick: AtomicU64::new(0),
            song: AtomicBool::new(false),
            pos: AtomicU64::new(0),
            anchor: Mutex::new(None),
            jitter: Mutex::new(Jitter::default()),
            port_errors: Mutex::new(vec![]),
        });
        let st = status.clone();
        let handle = thread::Builder::new()
            .name("takt-clock".into())
            .spawn(move || run(backend, Arc::new(snapshot), rx, st))
            .expect("spawn clock thread");
        Player { tx, status, handle: Some(handle) }
    }
    /// Play patterns from `from`.
    pub fn play(&self, from: u64) {
        let _ = self.tx.send(Cmd::Play { from, song: false });
    }
    /// Play the song from position `from`.
    pub fn play_song(&self, from: u64) {
        let _ = self.tx.send(Cmd::Play { from, song: true });
    }
    pub fn is_song(&self) -> bool {
        self.status.song.load(Ordering::Relaxed)
    }
    /// Song position while playing the song; the tick otherwise.
    pub fn pos(&self) -> u64 {
        self.status.pos.load(Ordering::Relaxed)
    }
    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }
    pub fn update(&self, s: Snapshot) {
        let _ = self.tx.send(Cmd::Update(Arc::new(s)));
    }
    pub fn thru(&self) -> Thru {
        Thru(self.tx.clone())
    }
    pub fn is_playing(&self) -> bool {
        self.status.playing.load(Ordering::Relaxed)
    }
    pub fn tick(&self) -> u64 {
        self.status.tick.load(Ordering::Relaxed)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

type Opened = (String, anyhow::Result<(String, Box<dyn MidiOut>)>);

/// Output ports by pattern. Opening a port is slow on Windows (about 140 ms
/// for the first one in a process, several ms after that), so it never
/// happens inside the timing loop: [`Ports::open_now`] opens before the clock
/// starts, and [`Ports::want`] hands the open to a helper thread while playing.
struct Ports {
    open: HashMap<String, Box<dyn MidiOut>>,
    failed: HashMap<String, Instant>,
    /// Asked of the opener thread, not back yet.
    pending: std::collections::HashSet<String>,
    /// Must-deliver messages (play-through, patches) waiting for their port.
    queued: HashMap<String, Vec<Vec<u8>>>,
    backend: Arc<dyn MidiBackend>,
    req: mpsc::Sender<String>,
    done: mpsc::Receiver<Opened>,
    status: Arc<Status>,
}

/// Wait this long before trying a port that failed to open again.
const RETRY: Duration = Duration::from_secs(3);

impl Ports {
    fn new(backend: Arc<dyn MidiBackend>, status: Arc<Status>) -> Self {
        let (req, req_rx) = mpsc::channel::<String>();
        let (done_tx, done) = mpsc::channel::<Opened>();
        let b = backend.clone();
        thread::Builder::new()
            .name("takt-port-open".into())
            .spawn(move || {
                for pattern in req_rx {
                    let r = b.open_output(&pattern);
                    if done_tx.send((pattern, r)).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn port opener thread");
        Ports { open: HashMap::new(), failed: HashMap::new(), pending: Default::default(), queued: HashMap::new(), backend, req, done, status }
    }

    fn ready(&self, pattern: &str) -> bool {
        self.open.contains_key(pattern)
    }

    fn retry_due(&self, pattern: &str) -> bool {
        self.failed.get(pattern).is_none_or(|t| t.elapsed() >= RETRY)
    }

    fn opened(&mut self, pattern: String, r: anyhow::Result<(String, Box<dyn MidiOut>)>) {
        match r {
            Ok((name, out)) => {
                tracing::info!("opened MIDI output '{name}' for '{pattern}'");
                self.failed.remove(&pattern);
                self.open.insert(pattern.clone(), out);
                for msg in self.queued.remove(&pattern).unwrap_or_default() {
                    self.send(&pattern, &msg);
                }
            }
            Err(e) => {
                if !self.failed.contains_key(&pattern) {
                    tracing::warn!("{e}");
                }
                self.queued.remove(&pattern);
                self.failed.insert(pattern, Instant::now());
            }
        }
        self.publish_errors();
    }

    /// Open these ports now, blocking: for use before the clock starts.
    fn open_now<'a>(&mut self, patterns: impl IntoIterator<Item = &'a str>) {
        self.poll();
        for p in patterns {
            // One already being opened in the background: wait for it.
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.pending.contains(p) {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else { break };
                match self.done.recv_timeout(left) {
                    Ok((q, r)) => {
                        self.pending.remove(&q);
                        if !self.ready(&q) {
                            self.opened(q, r);
                        }
                    }
                    Err(_) => break,
                }
            }
            if p.is_empty() || self.ready(p) || self.pending.contains(p) || !self.retry_due(p) {
                continue;
            }
            let r = self.backend.open_output(p);
            self.opened(p.to_string(), r);
        }
    }

    /// Ask the opener thread for a port that is not open; never blocks.
    fn want(&mut self, pattern: &str) {
        if pattern.is_empty() || self.ready(pattern) || self.pending.contains(pattern) || !self.retry_due(pattern) {
            return;
        }
        if self.req.send(pattern.to_string()).is_ok() {
            self.pending.insert(pattern.to_string());
        }
    }

    /// Take in ports the opener thread has finished with.
    fn poll(&mut self) {
        while let Ok((pattern, r)) = self.done.try_recv() {
            self.pending.remove(&pattern);
            // A blocking open may have beaten it; keep that one.
            if self.ready(&pattern) {
                continue;
            }
            self.opened(pattern, r);
        }
    }

    /// Deliver a message that must not be lost (play-through, SysEx): stopped,
    /// open the port right away; playing, queue it until the port opens.
    fn send_sure(&mut self, pattern: &str, msg: &[u8], playing: bool) {
        if !self.ready(pattern) {
            if !playing {
                self.open_now([pattern]);
            } else if !pattern.is_empty() && self.retry_due(pattern) {
                self.queued.entry(pattern.to_string()).or_default().push(msg.to_vec());
                self.want(pattern);
                return;
            }
        }
        self.send(pattern, msg);
    }

    /// Send if the port is open; otherwise ask for it and drop the message,
    /// rather than stall every other track while it opens.
    fn send(&mut self, pattern: &str, msg: &[u8]) {
        let Some(out) = self.open.get_mut(pattern) else {
            self.want(pattern);
            return;
        };
        if let Err(e) = out.send(msg) {
            tracing::warn!("send to '{pattern}' failed: {e}; reopening");
            self.open.remove(pattern);
            self.failed.insert(pattern.to_string(), Instant::now());
            self.publish_errors();
        }
    }
    fn publish_errors(&self) {
        let mut v: Vec<String> = self.failed.keys().map(|p| format!("cannot open MIDI output '{p}'")).collect();
        v.sort();
        *self.status.port_errors.lock().unwrap() = v;
    }
}

struct Sounding {
    off: u64,
    port: String,
    channel: u8,
    pitch: u8,
}

/// Coarse sleeps end this long before an event; the rest is spun.
const SPIN: Duration = Duration::from_micros(1500);

fn run(backend: Arc<dyn MidiBackend>, mut snap: Arc<Snapshot>, rx: mpsc::Receiver<Cmd>, status: Arc<Status>) {
    #[cfg(windows)]
    unsafe {
        // 1 ms scheduler granularity instead of the default 15.6 ms.
        windows_sys::Win32::Media::timeBeginPeriod(1);
    }
    // Load the MIDI drivers now: the first open in a process is the slow one.
    let _ = backend.output_names();
    let mut ports = Ports::new(backend, status.clone());
    for p in routed(&snap) {
        ports.want(p);
    }
    let mut playing = false;
    let mut anchor = Anchor { at: Instant::now(), tick: 0.0, bpm: snap.bpm.max(1.0) };
    let mut cursor: u64 = 0;
    let mut next_pulse: u64 = 0;
    let mut song: Option<SongMap> = None;
    let mut sounding: Vec<Sounding> = vec![];
    // When the next scheduled event is due (only meaningful while playing).
    let mut next_at = Instant::now();

    loop {
        // Sleep until shortly before the next event or a command, whichever comes first.
        let cmd = if playing {
            let coarse = next_at.saturating_duration_since(Instant::now()).saturating_sub(SPIN);
            if coarse.is_zero() {
                match rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(Cmd::Shutdown),
                }
            } else {
                match rx.recv_timeout(coarse) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => Some(Cmd::Shutdown),
                }
            }
        } else {
            Some(rx.recv().unwrap_or(Cmd::Shutdown))
        };
        match cmd {
            Some(Cmd::Play { from, song: as_song }) => {
                all_off(&mut ports, &mut sounding);
                let from = if as_song {
                    let (map, from) = SongMap::new(&snap, from);
                    song = Some(map);
                    from
                } else {
                    song = None;
                    from
                };
                status.song.store(as_song, Ordering::Relaxed);
                // Open every routed port before the clock starts, so the
                // downbeat waits a few ms instead of the first notes landing late.
                ports.open_now(routed(&snap));
                let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
                SEED.set(mix(nanos));
                anchor = Anchor { at: Instant::now(), tick: from as f64, bpm: snap.bpm.max(1.0) };
                status.set_anchor(Some(anchor));
                cursor = from;
                next_pulse = from.div_ceil(TICKS_PER_CLOCK) * TICKS_PER_CLOCK;
                *status.jitter.lock().unwrap() = Jitter::default();
                for p in &snap.clock_out {
                    if from == 0 {
                        ports.send(p, &[0xFA]);
                    } else {
                        let spp = (from / (PPQ as u64 / 4)).min(0x3FFF) as u16;
                        ports.send(p, &[0xF2, (spp & 0x7F) as u8, (spp >> 7) as u8]);
                        ports.send(p, &[0xFB]);
                    }
                }
                playing = true;
                next_at = Instant::now();
                status.playing.store(true, Ordering::Relaxed);
            }
            Some(Cmd::Stop) => {
                song = None;
                if playing {
                    all_off(&mut ports, &mut sounding);
                    for p in &snap.clock_out {
                        ports.send(p, &[0xFC]);
                    }
                }
                playing = false;
                status.set_anchor(None);
                status.playing.store(false, Ordering::Relaxed);
            }
            Some(Cmd::Update(s)) => {
                if playing && (s.bpm - anchor.bpm).abs() > f64::EPSILON {
                    let now = Instant::now();
                    anchor = Anchor { at: now, tick: anchor.tick_at(now), bpm: s.bpm.max(1.0) };
                    status.set_anchor(Some(anchor));
                }
                // Release notes on ports or channels that are no longer routed.
                sounding.retain(|n| {
                    let keep = s.tracks.iter().any(|t| t.port == n.port && t.channel == n.channel);
                    if !keep {
                        ports.send(&n.port, &[0x80 | (n.channel - 1), n.pitch, 0]);
                    }
                    keep
                });
                // Keep the song looping where it is unless the loop it plays changed.
                if let Some(map) = song {
                    let now = anchor.tick_at(Instant::now()) as u64;
                    let pos = map.pos(now);
                    let (new_map, _) = SongMap::new(&s, pos);
                    if new_map != map {
                        // Re-anchor so the scheduler tick equals the song position.
                        anchor = Anchor { at: Instant::now(), tick: pos as f64, bpm: anchor.bpm };
                        status.set_anchor(Some(anchor));
                        cursor = pos;
                        next_pulse = pos.div_ceil(TICKS_PER_CLOCK) * TICKS_PER_CLOCK;
                        song = Some(new_map);
                    }
                }
                snap = s;
                for p in routed(&snap) {
                    ports.want(p);
                }
                // New notes may be due sooner than what we were waiting for.
                next_at = Instant::now();
            }
            Some(Cmd::Thru { port, msg }) => ports.send_sure(&port, &msg, playing),
            Some(Cmd::Shutdown) => {
                all_off(&mut ports, &mut sounding);
                break;
            }
            None => {}
        }
        ports.poll();
        if !playing || Instant::now() + SPIN < next_at {
            continue;
        }

        // Spin the last stretch for sub-millisecond accuracy.
        while Instant::now() < next_at {
            std::hint::spin_loop();
        }

        let now = Instant::now();
        let now_tick = anchor.tick_at(now) as u64;
        let end = now_tick + 1;
        let mut jit = status.jitter.lock().unwrap();

        while next_pulse < end {
            for p in &snap.clock_out {
                ports.send(p, &[0xF8]);
            }
            if !snap.clock_out.is_empty() {
                jit.record(Instant::now().saturating_duration_since(anchor.instant_of(next_pulse)));
            }
            next_pulse += TICKS_PER_CLOCK;
        }
        sounding.retain(|n| {
            if n.off < end {
                ports.send(&n.port, &[0x80 | (n.channel - 1), n.pitch, 0]);
                false
            } else {
                true
            }
        });
        if let Some(map) = &song {
            for (_, ti, cc, value) in song_ccs(&snap, map, cursor, end) {
                let t = &snap.song[ti];
                ports.send(&t.port, &[0xB0 | (t.channel.clamp(1, 16) - 1), cc, value]);
            }
            for ev in song_events(&snap, map, cursor, end) {
                let t = &snap.song[ev.track];
                let ch = t.channel.clamp(1, 16) - 1;
                if let Some(i) = sounding.iter().position(|s| s.port == t.port && s.channel == t.channel && s.pitch == ev.pitch) {
                    sounding.remove(i);
                    ports.send(&t.port, &[0x80 | ch, ev.pitch, 0]);
                }
                ports.send(&t.port, &[0x90 | ch, ev.pitch, ev.velocity.clamp(1, 127)]);
                jit.record(Instant::now().saturating_duration_since(anchor.instant_of(ev.tick)));
                sounding.push(Sounding { off: ev.off, port: t.port.clone(), channel: t.channel, pitch: ev.pitch });
            }
        }
        let pattern_tracks: &[PlayTrack] = if song.is_some() { &[] } else { &snap.tracks };
        for t in pattern_tracks {
            let ch = t.channel.clamp(1, 16) - 1;
            // Controllers first, so a note starting with a CC change hears it.
            for (_, e) in ccs_in(&t.clip, cursor, end) {
                ports.send(&t.port, &[0xB0 | ch, e.cc, e.value]);
            }
            for (tick, n) in note_ons_in(&t.clip, t.swing, cursor, end) {
                if let Some(i) = sounding
                    .iter()
                    .position(|s| s.port == t.port && s.channel == t.channel && s.pitch == n.pitch)
                {
                    sounding.remove(i);
                    ports.send(&t.port, &[0x80 | ch, n.pitch, 0]);
                }
                ports.send(&t.port, &[0x90 | ch, n.pitch, n.velocity.clamp(1, 127)]);
                jit.record(Instant::now().saturating_duration_since(anchor.instant_of(tick)));
                sounding.push(Sounding {
                    off: tick + swung_length(n, t.swing),
                    port: t.port.clone(),
                    channel: t.channel,
                    pitch: n.pitch,
                });
            }
        }
        drop(jit);
        cursor = end;
        status.tick.store(now_tick, Ordering::Relaxed);
        status.pos.store(song.map_or(now_tick, |m| m.pos(now_tick)), Ordering::Relaxed);

        let mut next = if snap.clock_out.is_empty() { u64::MAX } else { next_pulse };
        for n in &sounding {
            next = next.min(n.off);
        }
        for t in pattern_tracks {
            if let Some(x) = next_note_on(&t.clip, t.swing, cursor) {
                next = next.min(x);
            }
            if let Some(x) = next_cc(&t.clip, cursor) {
                next = next.min(x);
            }
        }
        if let Some(map) = &song {
            // Look a little past the 10 ms wake-up cap for the next note-on.
            let window = (anchor.ticks_per_sec() * 0.015).ceil() as u64 + 1;
            if let Some(ev) = song_events(&snap, map, cursor, cursor + window).first() {
                next = next.min(ev.tick);
            }
            if let Some(c) = song_ccs(&snap, map, cursor, cursor + window).first() {
                next = next.min(c.0);
            }
        }
        // Wake at least every 10 ms to publish the playhead.
        let cap = now + Duration::from_millis(10);
        next_at = if next == u64::MAX { cap } else { anchor.instant_of(next).min(cap) };
    }
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::Media::timeEndPeriod(1);
    }
}

/// Every port the snapshot can send to.
fn routed(snap: &Snapshot) -> Vec<&str> {
    let mut v: Vec<&str> = snap
        .tracks
        .iter()
        .map(|t| t.port.as_str())
        .chain(snap.song.iter().map(|t| t.port.as_str()))
        .chain(snap.clock_out.iter().map(String::as_str))
        .filter(|p| !p.is_empty())
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

fn all_off(ports: &mut Ports, sounding: &mut Vec<Sounding>) {
    for n in sounding.drain(..) {
        ports.send(&n.port, &[0x80 | (n.channel - 1), n.pitch, 0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::Mock;

    fn clip(len: u32, starts: &[u32]) -> Clip {
        Clip {
            clip: "c".into(),
            device: "d".into(),
            length_ticks: len,
            key: "C".into(),
            scale: "minor".into(),
            bpm: 120.0,
            notes: starts
                .iter()
                .enumerate()
                .map(|(i, &s)| Note { id: i as u64 + 1, pitch: 60, start: s, length: 100, velocity: 100, muted: false, chance: 100 })
                .collect(),
            cc: vec![],
        }
    }

    #[test]
    fn windows_wrap_loops() {
        let c = clip(1000, &[0, 500]);
        let ticks: Vec<u64> = note_ons_in(&c, 50, 0, 2600).iter().map(|x| x.0).collect();
        assert_eq!(ticks, vec![0, 500, 1000, 1500, 2000, 2500]);
        let ticks: Vec<u64> = note_ons_in(&c, 50, 501, 1001).iter().map(|x| x.0).collect();
        assert_eq!(ticks, vec![1000]);
        assert_eq!(next_note_on(&c, 50, 501), Some(1000));
        assert_eq!(next_note_on(&c, 50, 1000), Some(1000));
        assert_eq!(next_note_on(&clip(1000, &[]), 50, 0), None);
    }

    #[test]
    fn swing_moves_offbeat_sixteenths_only() {
        assert_eq!(swing_warp(240, 50), 240);
        assert_eq!(swing_warp(240, 66), 316);
        assert_eq!(swing_warp(0, 66), 0);
        assert_eq!(swing_warp(480, 66), 480);
        assert_eq!(swing_warp(720, 75), 840);
        // Polymeter: a 7-sixteenth clip; the trailing unpaired 16th stays put.
        let c = clip(1680, &[0, 240, 480, 720, 960, 1200, 1440]);
        let ticks: Vec<u64> = note_ons_in(&c, 66, 0, 1680).iter().map(|x| x.0).collect();
        assert_eq!(ticks, vec![0, 316, 480, 796, 960, 1276, 1440]);
        assert_eq!(next_note_on(&c, 66, 1), Some(316));
        // An on-beat 16th note gets longer; the swung one gets shorter.
        let sixteenth = |start| Note { id: 1, pitch: 60, start, length: 240, velocity: 100, muted: false, chance: 100 };
        assert_eq!(swung_length(&sixteenth(0), 66), 316);
        assert_eq!(swung_length(&sixteenth(240), 66), 164);
    }

    /// A backend whose ports take `open_ms` to open, like WinMM.
    struct SlowOpen {
        mock: Arc<Mock>,
        open_ms: u64,
    }
    impl MidiBackend for SlowOpen {
        fn output_names(&self) -> Vec<String> {
            self.mock.output_names()
        }
        fn input_names(&self) -> Vec<String> {
            vec![]
        }
        fn open_output(&self, pattern: &str) -> anyhow::Result<(String, Box<dyn MidiOut>)> {
            thread::sleep(Duration::from_millis(self.open_ms));
            self.mock.open_output(pattern)
        }
        fn open_input(&self, _: &str, _: Box<dyn FnMut(Instant, &[u8]) + Send>) -> anyhow::Result<(String, Box<dyn Send>)> {
            anyhow::bail!("no inputs")
        }
    }

    #[test]
    fn slow_port_opens_never_make_notes_late() {
        let mock = Arc::new(Mock::new(vec!["Synth A".into(), "Synth B".into()]));
        let sent = mock.sent.clone();
        let track = |port: &str| PlayTrack { port: port.into(), channel: 1, swing: 50, clip: clip(1920, &[0, 240, 480, 720, 960, 1200, 1440, 1680]) };
        let a = Snapshot { bpm: 600.0, tracks: vec![track("synth a")], ..Default::default() };
        let player = Player::spawn(Arc::new(SlowOpen { mock, open_ms: 120 }), a.clone());
        // Starting waits for the open; the first note is still on time.
        player.play(0);
        thread::sleep(Duration::from_millis(250));
        // Routing a second port mid-play opens it in the background.
        player.update(Snapshot { tracks: vec![track("synth a"), track("synth b")], ..a });
        thread::sleep(Duration::from_millis(400));
        player.stop();
        thread::sleep(Duration::from_millis(50));
        let jitter = player.status.jitter();
        drop(player);

        let sent = sent.lock().unwrap();
        let on = |port: &str| sent.iter().filter(|m| m.0 == port && m.2[0] == 0x90).count();
        assert!(on("Synth A") > 20, "track A kept playing: {}", on("Synth A"));
        assert!(on("Synth B") > 5, "track B joined once its port opened: {}", on("Synth B"));
        // Opens cost 120 ms each; none of that may land on a note.
        assert!(jitter.max_us < 40_000, "{jitter:?}");
    }

    #[test]
    fn plays_notes_and_clock_on_mock_ports() {
        let mock = Arc::new(Mock::new(vec!["Synth A".into()]));
        let sent = mock.sent.clone();
        // 600 bpm -> 9600 ticks/s; 8 notes per 1920-tick clip.
        let snap = Snapshot {
            bpm: 600.0,
            tracks: vec![PlayTrack {
                port: "synth".into(),
                channel: 2,
                swing: 50,
                clip: clip(1920, &[0, 240, 480, 720, 960, 1200, 1440, 1680]),
            }],
            clock_out: vec!["synth".into()],
            ..Default::default()
        };
        let player = Player::spawn(mock, snap);
        player.play(0);
        thread::sleep(Duration::from_millis(450));
        player.stop();
        thread::sleep(Duration::from_millis(50));
        let jitter = player.status.jitter();
        drop(player);

        let msgs: Vec<Vec<u8>> = sent.lock().unwrap().iter().map(|m| m.2.clone()).collect();
        assert_eq!(msgs.first().unwrap(), &vec![0xFA]);
        assert!(msgs.contains(&vec![0xFC]));
        let ons = msgs.iter().filter(|m| m[0] == 0x91).count();
        let offs = msgs.iter().filter(|m| m[0] == 0x81).count();
        let clocks = msgs.iter().filter(|m| m[0] == 0xF8).count();
        // ~4300 ticks in 450 ms -> ~18 notes and ~108 clocks; allow slack for CI.
        assert!((10..=24).contains(&ons), "ons {ons}");
        assert_eq!(ons, offs, "every note-on gets a note-off");
        assert!((60..=130).contains(&clocks), "clocks {clocks}");
        assert!(jitter.events > 0);
    }

    fn song(items: Vec<(u64, u64, Clip)>, end: u64, region: Option<(u64, u64)>) -> Snapshot {
        Snapshot {
            bpm: 120.0,
            song: vec![SongTrack {
                port: "a".into(),
                channel: 1,
                swing: 50,
                items: items.into_iter().map(|(start, length, clip)| SongItem { start, length, clip }).collect(),
            }],
            song_end: end,
            loop_region: region,
            ..Default::default()
        }
    }

    #[test]
    fn song_map_folds_ticks_into_the_loop() {
        let s = song(vec![], 4000, Some((1000, 2000)));
        assert_eq!(SongMap::new(&s, 0), (SongMap { start: 1000, end: 2000 }, 0));
        // Starting after the loop region plays the whole song instead.
        assert_eq!(SongMap::new(&s, 2500), (SongMap { start: 0, end: 4000 }, 2500));
        assert_eq!(SongMap::new(&s, 9000), (SongMap { start: 0, end: 4000 }, 0));
        let m = SongMap { start: 1000, end: 2000 };
        assert_eq!([m.pos(500), m.pos(1999), m.pos(2000), m.pos(2500), m.pos(3000)], [500, 1999, 1000, 1500, 1000]);
        assert_eq!(m.segments(1500, 3500), vec![(1500, 2000, 0), (2000, 3000, 1000), (3000, 3500, 2000)]);
    }

    #[test]
    fn song_events_loop_clips_inside_placements() {
        // A 1000-tick clip with notes at 0 and 600 (600 long), placed for 1500 ticks at 2000.
        let mut c = clip(1000, &[0, 600]);
        c.notes[1].length = 600;
        let s = song(vec![(2000, 1500, c)], 4000, None);
        let (map, _) = SongMap::new(&s, 0);
        let evs: Vec<(u64, u64)> = song_events(&s, &map, 0, 4000).iter().map(|e| (e.tick, e.off)).collect();
        // Note-offs are cut at the clip-loop seam only by the next note, and at the placement end.
        assert_eq!(evs, vec![(2000, 2100), (2600, 3200), (3000, 3100)]);
        // Second pass of the song loop is shifted by the song length.
        let evs: Vec<u64> = song_events(&s, &map, 4000, 8000).iter().map(|e| e.tick).collect();
        assert_eq!(evs, vec![6000, 6600, 7000]);
        // A loop region cuts notes at the loop end.
        let s2 = Snapshot { loop_region: Some((2000, 2800)), ..s };
        let (map, _) = SongMap::new(&s2, 2000);
        let evs: Vec<(u64, u64)> = song_events(&s2, &map, 2000, 3600).iter().map(|e| (e.tick, e.off)).collect();
        assert_eq!(evs, vec![(2000, 2100), (2600, 2800), (2800, 2900), (3400, 3600)]);
    }

    #[test]
    fn plays_song_on_mock_port() {
        let mock = Arc::new(Mock::new(vec!["Synth A".into()]));
        let sent = mock.sent.clone();
        // 600 bpm = 9600 ticks/s. One note per 480 ticks, placed for 1920 ticks; the song is 1 bar.
        let s = Snapshot {
            bpm: 600.0,
            song: vec![SongTrack {
                port: "synth".into(),
                channel: 1,
                swing: 50,
                items: vec![SongItem { start: 0, length: 1920, clip: clip(480, &[0]) }],
            }],
            song_end: 3840,
            ..Default::default()
        };
        let player = Player::spawn(mock, s);
        player.play_song(0);
        thread::sleep(Duration::from_millis(450));
        assert!(player.is_song());
        assert!(player.pos() < 3840);
        player.stop();
        thread::sleep(Duration::from_millis(50));
        drop(player);
        let ons = sent.lock().unwrap().iter().filter(|m| m.2[0] == 0x90).count();
        // ~4300 ticks: 4 notes in the first bar, silence in the second, then 1+ again.
        assert!((4..=8).contains(&ons), "ons {ons}");
    }

    #[test]
    fn mute_and_solo() {
        let mut p = Project::new("t");
        let mut t2 = p.meta.tracks[0].clone();
        t2.id = "track-2".into();
        p.meta.tracks.push(t2);
        p.meta.tracks[0].port = "a".into();
        p.meta.tracks[1].port = "b".into();
        assert_eq!(Snapshot::from_project(&p).tracks.len(), 2);
        p.meta.tracks[1].solo = true;
        let s = Snapshot::from_project(&p);
        assert_eq!(s.tracks.len(), 1);
        assert_eq!(s.tracks[0].port, "b");
        p.meta.tracks[1].mute = true;
        assert_eq!(Snapshot::from_project(&p).tracks.len(), 0);
    }

    #[test]
    fn chance_drops_notes_per_pass_and_is_stable() {
        let mut c = clip(PPQ, &[0]);
        c.notes[0].chance = 50;
        let played = (0..2000u64).filter(|&k| plays(&c.notes[0], k)).count();
        assert!((800..1200).contains(&played), "{played} of 2000 at 50%");
        // Same pass, same answer (the scheduler looks ahead more than once).
        assert_eq!(note_ons_in(&c, 50, 0, PPQ as u64 * 64).len(), note_ons_in(&c, 50, 0, PPQ as u64 * 64).len());
        c.notes[0].chance = 100;
        assert_eq!(note_ons_in(&c, 50, 0, PPQ as u64 * 64).len(), 64);
    }

    #[test]
    fn cc_events_loop_with_the_clip() {
        let mut c = clip(PPQ * 2, &[]);
        c.cc = vec![CcEvent { cc: 74, tick: 0, value: 10 }, CcEvent { cc: 74, tick: PPQ, value: 90 }];
        let got: Vec<_> = ccs_in(&c, 0, PPQ as u64 * 4).iter().map(|(t, e)| (*t, e.value)).collect();
        assert_eq!(got, vec![(0, 10), (960, 90), (1920, 10), (2880, 90)]);
        assert_eq!(next_cc(&c, 961), Some(1920));
        let snap = Snapshot {
            song: vec![SongTrack { port: "p".into(), channel: 1, swing: 50, items: vec![SongItem { start: PPQ as u64 * 4, length: PPQ as u64 * 2, clip: c }] }],
            song_end: PPQ as u64 * 8,
            ..Default::default()
        };
        let map = SongMap { start: 0, end: PPQ as u64 * 8 };
        let got: Vec<_> = song_ccs(&snap, &map, 0, PPQ as u64 * 8).iter().map(|x| (x.0, x.3)).collect();
        assert_eq!(got, vec![(3840, 10), (4800, 90)]);
    }
}
