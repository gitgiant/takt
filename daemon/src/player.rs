//! Master clock and note scheduler on a dedicated thread.
//!
//! Each track loops its clip; clip lengths may differ (polymeter). Swing is
//! applied here, at playback, so stored notes stay on the grid. Note-offs
//! are tracked per sounding note rather than recomputed from the clip, so
//! editing a clip mid-play never leaves a hanging note. The thread also
//! forwards play-through messages from the input keyboard.

use crate::midi::{MidiBackend, MidiOut};
use crate::model::{Clip, Note, PPQ, Project, SWING_MIN};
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

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub bpm: f64,
    pub tracks: Vec<PlayTrack>,
    pub clock_out: Vec<String>,
}

impl Snapshot {
    pub fn from_project(p: &Project) -> Self {
        let any_solo = p.meta.tracks.iter().any(|t| t.solo);
        let tracks = p
            .meta
            .tracks
            .iter()
            .filter(|t| !t.port.is_empty() && !t.mute && (!any_solo || t.solo))
            .filter_map(|t| {
                Some(PlayTrack {
                    port: t.port.clone(),
                    channel: t.channel,
                    swing: t.swing,
                    clip: p.clips.get(&t.clip)?.clone(),
                })
            })
            .collect();
        Snapshot { bpm: p.meta.bpm, tracks, clock_out: p.meta.clock_out.clone() }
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
            if t >= a && t < b {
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
    Play { from: u64 },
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
            anchor: Mutex::new(None),
            jitter: Mutex::new(Jitter::default()),
            port_errors: Mutex::new(vec![]),
        });
        let st = status.clone();
        let handle = thread::Builder::new()
            .name("steamtakt-clock".into())
            .spawn(move || run(backend, Arc::new(snapshot), rx, st))
            .expect("spawn clock thread");
        Player { tx, status, handle: Some(handle) }
    }
    pub fn play(&self, from: u64) {
        let _ = self.tx.send(Cmd::Play { from });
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

struct Ports {
    backend: Arc<dyn MidiBackend>,
    open: HashMap<String, Box<dyn MidiOut>>,
    failed: HashMap<String, Instant>,
    status: Arc<Status>,
}

impl Ports {
    fn send(&mut self, pattern: &str, msg: &[u8]) {
        if !self.open.contains_key(pattern) {
            if let Some(t) = self.failed.get(pattern) {
                if t.elapsed() < Duration::from_secs(3) {
                    return;
                }
            }
            match self.backend.open_output(pattern) {
                Ok((name, out)) => {
                    tracing::info!("opened MIDI output '{name}' for '{pattern}'");
                    self.failed.remove(pattern);
                    self.open.insert(pattern.to_string(), out);
                    self.publish_errors();
                }
                Err(e) => {
                    if !self.failed.contains_key(pattern) {
                        tracing::warn!("{e}");
                    }
                    self.failed.insert(pattern.to_string(), Instant::now());
                    self.publish_errors();
                    return;
                }
            }
        }
        if let Some(out) = self.open.get_mut(pattern) {
            if let Err(e) = out.send(msg) {
                tracing::warn!("send to '{pattern}' failed: {e}; reopening");
                self.open.remove(pattern);
                self.failed.insert(pattern.to_string(), Instant::now());
                self.publish_errors();
            }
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
    let mut ports = Ports { backend, open: HashMap::new(), failed: HashMap::new(), status: status.clone() };
    let mut playing = false;
    let mut anchor = Anchor { at: Instant::now(), tick: 0.0, bpm: snap.bpm.max(1.0) };
    let mut cursor: u64 = 0;
    let mut next_pulse: u64 = 0;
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
            Some(Cmd::Play { from }) => {
                all_off(&mut ports, &mut sounding);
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
                snap = s;
                // New notes may be due sooner than what we were waiting for.
                next_at = Instant::now();
            }
            Some(Cmd::Thru { port, msg }) => ports.send(&port, &msg),
            Some(Cmd::Shutdown) => {
                all_off(&mut ports, &mut sounding);
                break;
            }
            None => {}
        }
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
        for t in &snap.tracks {
            let ch = t.channel.clamp(1, 16) - 1;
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

        let mut next = if snap.clock_out.is_empty() { u64::MAX } else { next_pulse };
        for n in &sounding {
            next = next.min(n.off);
        }
        for t in &snap.tracks {
            if let Some(x) = next_note_on(&t.clip, t.swing, cursor) {
                next = next.min(x);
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
                .map(|(i, &s)| Note { id: i as u64 + 1, pitch: 60, start: s, length: 100, velocity: 100, muted: false })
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
        let sixteenth = |start| Note { id: 1, pitch: 60, start, length: 240, velocity: 100, muted: false };
        assert_eq!(swung_length(&sixteenth(0), 66), 316);
        assert_eq!(swung_length(&sixteenth(240), 66), 164);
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
}
