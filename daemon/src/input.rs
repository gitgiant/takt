//! The note input keyboard (SMK-37): play-through to the focused track's
//! device, and loop recording into that track's clip.
//!
//! Play-through goes out on the clock thread (see [`Thru`]), so it shares
//! the open output ports. Recording timestamps each message with the
//! player's tempo anchor at arrival time, so input is placed exactly where it
//! was played rather than where the 10 ms playhead last was. A take is held
//! here and committed by the server as one `addNotes` (one undo step) when
//! recording or playback stops.

use crate::midi::{self, MidiBackend};
use crate::model::{Note, PPQ, Project};
use crate::player::{Status, Thru};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub track: String,
    pub clip: String,
    pub clip_len: u32,
    pub port: String,
    pub channel: u8,
}

impl Target {
    fn resolve(p: &Project, track: &str) -> Option<Target> {
        let t = p.meta.tracks.iter().find(|t| t.id == track)?;
        let c = p.clips.get(&t.clip)?;
        Some(Target {
            track: t.id.clone(),
            clip: t.clip.clone(),
            clip_len: c.length_ticks,
            port: t.port.clone(),
            channel: t.channel,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeView {
    pub clip: String,
    pub notes: Vec<Note>,
}

#[derive(Debug)]
struct Take {
    clip: String,
    clip_len: u32,
    notes: Vec<Note>,
    /// Held keys: pitch -> (song tick at note-on, velocity).
    open: HashMap<u8, (f64, u8)>,
}

impl Take {
    fn close(&mut self, pitch: u8, end: f64) {
        if let Some((start, velocity)) = self.open.remove(&pitch) {
            let len = self.clip_len as f64;
            let local = (start.max(0.0) % len) as u32;
            let length = (end - start).round().clamp(1.0, len) as u32;
            self.notes.push(Note { id: 0, pitch, start: local.min(self.clip_len - 1), length, velocity, muted: false, chance: 100 });
        }
    }
}

#[derive(Default)]
struct State {
    focus: Option<String>,
    target: Option<Target>,
    armed: bool,
    take: Option<Take>,
    /// Play-through notes sounding: (port, channel, pitch).
    held: Vec<(String, u8, u8)>,
    /// Name of the open input port.
    port_name: Option<String>,
}

struct Conn {
    pattern: String,
    _handle: Box<dyn Send>,
}

pub struct Input {
    state: Mutex<State>,
    thru: Thru,
    status: Arc<Status>,
    conn: Mutex<Option<Conn>>,
    error: Mutex<Option<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputStatus {
    /// Name of the open input port, if any.
    pub port: Option<String>,
    pub error: Option<String>,
    pub armed: bool,
    pub focus: Option<String>,
    pub take: Option<TakeView>,
}

impl Input {
    pub fn new(thru: Thru, status: Arc<Status>) -> Arc<Self> {
        Arc::new(Input {
            state: Mutex::default(),
            thru,
            status,
            conn: Mutex::new(None),
            error: Mutex::new(None),
        })
    }

    /// Open the input matching `pattern`; empty closes it. Unchanged and open
    /// is a no-op; a pattern that failed before is retried. The MIDI callback
    /// only takes the state lock, so closing a port here cannot deadlock with it.
    pub fn open(self: &Arc<Self>, backend: &dyn MidiBackend, pattern: &str) {
        let mut conn = self.conn.lock().unwrap();
        if conn.as_ref().is_some_and(|c| c.pattern == pattern) {
            return;
        }
        if conn.take().is_some() {
            self.release_held();
            self.state.lock().unwrap().port_name = None;
        }
        if pattern.is_empty() {
            *self.error.lock().unwrap() = None;
            return;
        }
        let weak: Weak<Input> = Arc::downgrade(self);
        let cb = Box::new(move |at: Instant, msg: &[u8]| {
            if let Some(i) = weak.upgrade() {
                i.on_midi(at, msg);
            }
        });
        match backend.open_input(pattern, cb) {
            Ok((name, handle)) => {
                tracing::info!("opened MIDI input '{name}' for '{pattern}'");
                self.state.lock().unwrap().port_name = Some(name);
                *self.error.lock().unwrap() = None;
                *conn = Some(Conn { pattern: pattern.into(), _handle: handle });
            }
            Err(e) => {
                let e = e.to_string();
                let mut err = self.error.lock().unwrap();
                if err.as_deref() != Some(&e) {
                    tracing::warn!("{e}");
                }
                *err = Some(e);
            }
        }
    }

    /// Route input to `track` (the track a client is editing).
    pub fn focus(&self, track: Option<String>, p: &Project) {
        self.state.lock().unwrap().focus = track;
        self.refresh(p);
    }

    /// Re-resolve the focused track after any project change.
    pub fn refresh(&self, p: &Project) {
        let mut st = self.state.lock().unwrap();
        let focus = st.focus.clone().or_else(|| p.meta.tracks.first().map(|t| t.id.clone()));
        let target = focus.and_then(|f| Target::resolve(p, &f));
        let moved = |a: &Option<Target>, b: &Option<Target>| {
            a.as_ref().map(|t| (&t.port, t.channel)) != b.as_ref().map(|t| (&t.port, t.channel))
        };
        if moved(&st.target, &target) {
            for (port, ch, pitch) in st.held.drain(..) {
                self.thru.send(&port, &[0x80 | (ch - 1), pitch, 0]);
            }
        }
        st.target = target;
    }

    pub fn set_armed(&self, on: bool) {
        self.state.lock().unwrap().armed = on;
    }
    pub fn armed(&self) -> bool {
        self.state.lock().unwrap().armed
    }

    fn release_held(&self) {
        let mut st = self.state.lock().unwrap();
        for (port, ch, pitch) in st.held.drain(..) {
            self.thru.send(&port, &[0x80 | (ch - 1), pitch, 0]);
        }
    }

    pub fn on_midi(&self, at: Instant, msg: &[u8]) {
        let Some(&status) = msg.first() else { return };
        if !(0x80..0xF0).contains(&status) {
            return;
        }
        let kind = status & 0xF0;
        let tick = self.status.tick_at(at);
        let mut st = self.state.lock().unwrap();
        let Some(target) = st.target.clone() else { return };
        let same_device = st.port_name.clone();

        // Play-through, re-channelled to the track. Skipped when the track's
        // output is the input device itself: its keys already play it, and on
        // a loopback port it would feed back.
        let loops_back = same_device.is_some_and(|n| midi::matches(&n, &target.port));
        if !target.port.is_empty() && !loops_back {
            let mut out = msg.to_vec();
            out[0] = kind | (target.channel - 1);
            if msg.len() >= 3 && (kind == 0x90 || kind == 0x80) {
                let key = (target.port.clone(), target.channel, msg[1]);
                if kind == 0x90 && msg[2] > 0 {
                    if !st.held.contains(&key) {
                        st.held.push(key);
                    }
                } else {
                    st.held.retain(|k| *k != key);
                }
            }
            self.thru.send(&target.port, &out);
        }

        // Recording.
        if !st.armed || msg.len() < 3 {
            return;
        }
        let Some(tick) = tick else { return };
        let (pitch, vel) = (msg[1] & 0x7F, msg[2] & 0x7F);
        if kind == 0x90 && vel > 0 {
            let take = st.take.get_or_insert_with(|| Take {
                clip: target.clip.clone(),
                clip_len: target.clip_len.max(1),
                notes: vec![],
                open: HashMap::new(),
            });
            take.close(pitch, tick);
            take.open.insert(pitch, (tick, vel));
        } else if kind == 0x80 || kind == 0x90 {
            if let Some(take) = st.take.as_mut() {
                take.close(pitch, tick);
            }
        }
    }

    /// Close held notes and hand back the take, if anything was recorded.
    /// Call before stopping the player, while the tempo anchor still exists.
    pub fn finish_take(&self) -> Option<(String, Vec<Note>)> {
        let now = self.status.tick_at(Instant::now());
        let mut st = self.state.lock().unwrap();
        let mut take = st.take.take()?;
        let pitches: Vec<(u8, f64)> = take.open.iter().map(|(p, (s, _))| (*p, *s)).collect();
        for (p, s) in pitches {
            take.close(p, now.unwrap_or(s + (PPQ / 4) as f64));
        }
        (!take.notes.is_empty()).then_some((take.clip, take.notes))
    }

    pub fn status(&self) -> InputStatus {
        let now = self.status.tick_at(Instant::now());
        let st = self.state.lock().unwrap();
        let take = st.take.as_ref().map(|t| {
            // Show held keys growing up to the playhead.
            let mut preview = Take { clip: t.clip.clone(), clip_len: t.clip_len, notes: t.notes.clone(), open: t.open.clone() };
            let pitches: Vec<(u8, f64)> = t.open.iter().map(|(p, (s, _))| (*p, *s)).collect();
            for (p, s) in pitches {
                preview.close(p, now.unwrap_or(s + 1.0).max(s + 1.0));
            }
            TakeView { clip: preview.clip, notes: preview.notes }
        });
        InputStatus {
            port: st.port_name.clone(),
            error: self.error.lock().unwrap().clone(),
            armed: st.armed,
            focus: st.target.as_ref().map(|t| t.track.clone()),
            take,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi::Mock;
    use crate::player::{Player, Snapshot};
    use std::time::Duration;

    fn project() -> Project {
        let mut p = Project::new("t");
        p.meta.tracks[0].port = "Synth".into();
        p.meta.tracks[0].channel = 3;
        p.meta.input = "Keys".into();
        p
    }

    #[test]
    fn play_through_rechannels_and_releases_on_retarget() {
        let mock = Arc::new(Mock::with_inputs(vec!["Synth".into(), "Other".into()], vec!["Keys In".into()]));
        let player = Player::spawn(mock.clone(), Snapshot::default());
        let input = Input::new(player.thru(), player.status.clone());
        let mut p = project();
        input.open(mock.as_ref(), &p.meta.input);
        assert_eq!(mock.open_inputs(), 1);
        input.refresh(&p);

        mock.inject("Keys In", &[0x90, 60, 100]);
        mock.inject("Keys In", &[0xB0, 1, 64]);
        mock.inject("Keys In", &[0xF8]); // clock is ignored
        // Moving the track to another port releases the held key there.
        p.meta.tracks[0].port = "Other".into();
        input.refresh(&p);
        std::thread::sleep(Duration::from_millis(50));
        drop(player);
        let sent: Vec<(String, Vec<u8>)> = mock.sent.lock().unwrap().iter().map(|m| (m.0.clone(), m.2.clone())).collect();
        assert_eq!(
            sent,
            vec![
                ("Synth".to_string(), vec![0x92, 60, 100]),
                ("Synth".to_string(), vec![0xB2, 1, 64]),
                ("Synth".to_string(), vec![0x82, 60, 0]),
            ]
        );
    }

    #[test]
    fn records_a_take_while_playing() {
        let mock = Arc::new(Mock::with_inputs(vec!["Synth".into()], vec!["Keys".into()]));
        let mut p = project();
        p.meta.bpm = 600.0; // 9600 ticks/s; the 16-beat clip loops every 1.6 s
        let player = Player::spawn(mock.clone(), Snapshot::from_project(&p));
        let input = Input::new(player.thru(), player.status.clone());
        input.open(mock.as_ref(), "Keys");
        input.refresh(&p);

        // Not armed: nothing is kept.
        player.play(0);
        std::thread::sleep(Duration::from_millis(20));
        mock.inject("Keys", &[0x90, 60, 90]);
        mock.inject("Keys", &[0x80, 60, 0]);
        assert!(input.finish_take().is_none());

        input.set_armed(true);
        mock.inject("Keys", &[0x90, 62, 80]);
        std::thread::sleep(Duration::from_millis(50)); // ~480 ticks
        mock.inject("Keys", &[0x90, 62, 0]); // note-on, velocity 0 = note-off
        mock.inject("Keys", &[0x90, 65, 70]);
        let live = input.status().take.unwrap();
        assert_eq!(live.notes.len(), 2, "held key shows in the live take");
        let (clip, notes) = input.finish_take().unwrap();
        player.stop();
        assert_eq!(clip, "clip-1");
        assert_eq!(notes.len(), 2);
        assert_eq!((notes[0].pitch, notes[0].velocity), (62, 80));
        assert!((300..900).contains(&notes[0].length), "length {}", notes[0].length);
        assert!(notes[1].start >= notes[0].start + notes[0].length);
        assert!(input.finish_take().is_none());
    }
}
