//! Standard MIDI File import and export.

use crate::model::{CcEvent, Note, PPQ, Project};
use crate::player::{swung_length, swung_start};
use midly::num::{u4, u7, u15, u24, u28};
use midly::{Format, Header, MetaMessage, MidiMessage, Smf, Timing, TrackEvent, TrackEventKind};
use std::collections::HashMap;

const BAR: u32 = PPQ * 4;

#[derive(Debug)]
pub struct Imported {
    /// All tracks and channels merged, rescaled to [`PPQ`], ids unset.
    pub notes: Vec<Note>,
    /// Controller changes (all channels merged; later values at a tick win).
    pub cc: Vec<CcEvent>,
    /// Whole bars covering the notes, between one bar and `max_len`.
    pub length_ticks: u32,
    pub bpm: Option<f64>,
    pub dropped: usize,
}

/// Parse a `.mid` file. Notes starting at or past `max_len` are dropped.
pub fn import(bytes: &[u8], max_len: u32) -> Result<Imported, String> {
    let smf = Smf::parse(bytes).map_err(|e| format!("not a MIDI file: {e}"))?;
    let ppq = match smf.header.timing {
        Timing::Metrical(t) if t.as_int() > 0 => t.as_int() as u64,
        _ => return Err("SMPTE-timed MIDI files are not supported".into()),
    };
    let scale = |t: u64| (t * PPQ as u64 + ppq / 2) / ppq;
    let mut notes = vec![];
    let mut cc: Vec<CcEvent> = vec![];
    let mut bpm = None;
    let mut dropped = 0;
    for track in &smf.tracks {
        let mut now: u64 = 0;
        let mut open: HashMap<(u8, u8), (u64, u8)> = HashMap::new();
        let mut close = |open: &mut HashMap<(u8, u8), (u64, u8)>, key: (u8, u8), end: u64, notes: &mut Vec<Note>| {
            if let Some((start, velocity)) = open.remove(&key) {
                let (s, e) = (scale(start), scale(end));
                if s >= max_len as u64 {
                    dropped += 1;
                    return;
                }
                notes.push(Note {
                    id: 0,
                    pitch: key.1,
                    start: s as u32,
                    length: e.saturating_sub(s).clamp(1, max_len as u64) as u32,
                    velocity: velocity.clamp(1, 127),
                    muted: false, chance: 100,
                });
            }
        };
        for ev in track {
            now += ev.delta.as_int() as u64;
            match ev.kind {
                TrackEventKind::Meta(MetaMessage::Tempo(us)) if bpm.is_none() && us.as_int() > 0 => {
                    bpm = Some(60_000_000.0 / us.as_int() as f64);
                }
                TrackEventKind::Midi { channel, message } => {
                    let ch = channel.as_int();
                    match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                            let k = (ch, key.as_int());
                            close(&mut open, k, now, &mut notes);
                            open.insert(k, (now, vel.as_int()));
                        }
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                            close(&mut open, (ch, key.as_int()), now, &mut notes);
                        }
                        MidiMessage::Controller { controller, value } if controller.as_int() < 120 => {
                            let t = scale(now);
                            if t < max_len as u64 {
                                cc.push(CcEvent { cc: controller.as_int(), tick: t as u32, value: value.as_int() });
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let keys: Vec<(u8, u8)> = open.keys().copied().collect();
        for k in keys {
            close(&mut open, k, now, &mut notes);
        }
    }
    notes.sort_by_key(|n| (n.start, n.pitch));
    let end = notes.iter().map(|n| n.start + n.length).max().unwrap_or(0);
    let length_ticks = end.div_ceil(BAR).max(1).saturating_mul(BAR).min(max_len / BAR * BAR).max(BAR);
    // One value per controller and tick, within the clip.
    cc.retain(|e| e.tick < length_ticks);
    cc.reverse();
    let mut seen = std::collections::HashSet::new();
    cc.retain(|e| seen.insert((e.cc, e.tick)));
    cc.sort_by_key(|e| (e.tick, e.cc));
    Ok(Imported { notes, cc, length_ticks, bpm, dropped })
}

/// Export tracks as a format-1 file at [`PPQ`], each clip looped (with its
/// track's swing) to `length` ticks, or to the longest exported clip.
/// `tracks` = None exports what playback would play (mute and solo apply).
/// Export tracks to a type-1 file. Pattern export loops each track's current
/// clip to `length` (default: the longest clip); song export writes the
/// playlist to its end.
pub fn export(p: &Project, tracks: Option<&[String]>, length: Option<u32>, song: bool) -> Result<Vec<u8>, String> {
    let any_solo = p.meta.tracks.iter().any(|t| t.solo);
    let chosen: Vec<_> = match tracks {
        Some(ids) => p.meta.tracks.iter().filter(|t| ids.contains(&t.id)).collect(),
        None => p.meta.tracks.iter().filter(|t| !t.mute && (!any_solo || t.solo)).collect(),
    };
    if chosen.is_empty() {
        return Err("no tracks to export".into());
    }
    let longest = chosen.iter().filter_map(|t| p.clips.get(&t.clip)).map(|c| c.length_ticks).max().unwrap_or(BAR);
    let total = if song { p.meta.song_end() } else { length.unwrap_or(longest) } as u64;

    let names: Vec<Vec<u8>> = std::iter::once(p.meta.name.clone().into_bytes())
        .chain(chosen.iter().map(|t| t.name.clone().into_bytes()))
        .collect();
    let mut smf = Smf::new(Header::new(Format::Parallel, Timing::Metrical(u15::new(PPQ as u16))));
    let tempo = (60_000_000.0 / p.meta.bpm).round() as u32;
    smf.tracks.push(vec![
        meta(0, MetaMessage::TrackName(&names[0])),
        meta(0, MetaMessage::Tempo(u24::new(tempo))),
        meta(0, MetaMessage::EndOfTrack),
    ]);
    for (i, t) in chosen.iter().enumerate() {
        let ch = u4::new(t.channel.clamp(1, 16) - 1);
        // Spans of a clip looped from `at` for `span` ticks.
        let spans: Vec<(&crate::model::Clip, u64, u64)> = if song {
            p.meta
                .placements
                .iter()
                .filter(|x| x.track == t.id)
                .filter_map(|x| Some((p.clips.get(&x.clip)?, x.start as u64, x.length as u64)))
                .collect()
        } else {
            p.clips.get(&t.clip).map(|c| (c, 0, total)).into_iter().collect()
        };
        // (on, off, pitch, velocity) over the whole export.
        let mut played: Vec<(u64, u64, u8, u8)> = vec![];
        let mut ccs: Vec<(u64, u8, u8)> = vec![];
        for (clip, at, span) in spans {
            let len = clip.length_ticks.max(1) as u64;
            let end = (at + span).min(total);
            for k in 0..span.div_ceil(len) {
                for e in clip.cc.iter().filter(|e| (e.tick as u64) < len) {
                    let t = at + k * len + e.tick as u64;
                    if t < end {
                        ccs.push((t, e.cc, e.value));
                    }
                }
            }
            for k in 0..span.div_ceil(len) {
                for n in clip.notes.iter().filter(|n| !n.muted && (n.start as u64) < len) {
                    let on = at + k * len + swung_start(n.start, t.swing, clip.length_ticks);
                    if on < end {
                        played.push((on, (on + swung_length(n, t.swing)).min(end), n.pitch, n.velocity));
                    }
                }
            }
        }
        played.sort_by_key(|x| (x.0, x.2));
        // A repeated pitch cuts the previous one short, as on playback.
        let mut last: HashMap<u8, usize> = HashMap::new();
        for j in 0..played.len() {
            if let Some(&prev) = last.get(&played[j].2) {
                played[prev].1 = played[prev].1.min(played[j].0);
            }
            last.insert(played[j].2, j);
        }
        // (tick, note-offs first, message)
        let mut evs: Vec<(u64, u8, MidiMessage)> = ccs
            .into_iter()
            .map(|(t, c, v)| (t, 0, MidiMessage::Controller { controller: u7::new(c), value: u7::new(v.min(127)) }))
            .collect();
        for (on, off, pitch, vel) in played {
            evs.push((on, 1, MidiMessage::NoteOn { key: u7::new(pitch), vel: u7::new(vel.clamp(1, 127)) }));
            evs.push((off.max(on + 1), 0, MidiMessage::NoteOff { key: u7::new(pitch), vel: u7::new(0) }));
        }
        evs.sort_by_key(|e| (e.0, e.1));
        let mut track = vec![meta(0, MetaMessage::TrackName(&names[i + 1]))];
        let mut now = 0;
        for (tick, _, message) in evs {
            track.push(TrackEvent {
                delta: u28::new((tick - now) as u32),
                kind: TrackEventKind::Midi { channel: ch, message },
            });
            now = tick;
        }
        track.push(meta(total.saturating_sub(now) as u32, MetaMessage::EndOfTrack));
        smf.tracks.push(track);
    }
    let mut out = vec![];
    smf.write_std(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn meta<'a>(delta: u32, m: MetaMessage<'a>) -> TrackEvent<'a> {
    TrackEvent { delta: u28::new(delta), kind: TrackEventKind::Meta(m) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(pitch: u8, start: u32, length: u32) -> Note {
        Note { id: 1, pitch, start, length, velocity: 100, muted: false, chance: 100 }
    }

    #[test]
    fn cc_roundtrips() {
        let mut p = Project::new("song");
        let clip = p.clips.get_mut("clip-1").unwrap();
        clip.length_ticks = BAR;
        clip.notes = vec![n(60, 0, 480)];
        clip.cc = vec![CcEvent { cc: 74, tick: 0, value: 20 }, CcEvent { cc: 74, tick: 960, value: 100 }];
        let bytes = export(&p, None, Some(BAR * 2), false).unwrap();
        let im = import(&bytes, BAR * 256).unwrap();
        let got: Vec<_> = im.cc.iter().map(|e| (e.cc, e.tick, e.value)).collect();
        assert_eq!(got, vec![(74, 0, 20), (74, 960, 100), (74, 3840, 20), (74, 4800, 100)]);
    }

    #[test]
    fn roundtrip_loops_clip_to_longest() {
        let mut p = Project::new("song");
        p.meta.bpm = 92.0;
        let clip = p.clips.get_mut("clip-1").unwrap();
        clip.length_ticks = BAR;
        clip.notes = vec![n(38, 0, 480), n(41, 960, 480)];
        let mut long = clip.clone();
        long.clip = "clip-2".into();
        long.length_ticks = BAR * 2;
        long.notes = vec![n(60, 0, 240)];
        p.clips.insert("clip-2".into(), long);
        let mut t2 = p.meta.tracks[0].clone();
        t2.id = "track-2".into();
        t2.clip = "clip-2".into();
        t2.channel = 2;
        p.meta.tracks.push(t2);

        let bytes = export(&p, None, None, false).unwrap();
        let im = import(&bytes, BAR * 256).unwrap();
        assert_eq!(im.bpm.map(|b| b.round()), Some(92.0));
        assert_eq!(im.length_ticks, BAR * 2);
        let got: Vec<(u8, u32, u32)> = im.notes.iter().map(|n| (n.pitch, n.start, n.length)).collect();
        assert_eq!(got, vec![(38, 0, 480), (60, 0, 240), (41, 960, 480), (38, 3840, 480), (41, 4800, 480)]);

        // One track only, cut to one bar.
        let bytes = export(&p, Some(&["track-2".into()]), Some(BAR), false).unwrap();
        assert_eq!(import(&bytes, BAR * 256).unwrap().notes.len(), 1);
    }

    #[test]
    fn song_export_plays_placements() {
        let mut p = Project::new("song");
        let clip = p.clips.get_mut("clip-1").unwrap();
        clip.length_ticks = BAR;
        clip.notes = vec![n(38, 0, 480), n(41, 2880, 1920)];
        // Bar 1, and bars 3-4 + a beat (looped); the long note is cut at each placement end.
        p.meta.placements = vec![
            crate::model::Placement { id: 1, track: "track-1".into(), clip: "clip-1".into(), start: 0, length: BAR },
            crate::model::Placement { id: 2, track: "track-1".into(), clip: "clip-1".into(), start: BAR * 2, length: BAR + BAR / 4 },
        ];
        let im = import(&export(&p, None, None, true).unwrap(), BAR * 256).unwrap();
        let got: Vec<(u8, u32, u32)> = im.notes.iter().map(|n| (n.pitch, n.start, n.length)).collect();
        assert_eq!(got, vec![(38, 0, 480), (41, 2880, 960), (38, BAR * 2, 480), (41, BAR * 2 + 2880, 1920), (38, BAR * 3, 480)]);
        assert_eq!(im.length_ticks, BAR * 4);
    }

    #[test]
    fn import_rescales_and_handles_overlaps() {
        // 96 PPQ file: a quarter at 0, the same key again at beat 1 before the first ends.
        let mut smf = Smf::new(Header::new(Format::SingleTrack, Timing::Metrical(u15::new(96))));
        let on = |d, k| TrackEvent {
            delta: u28::new(d),
            kind: TrackEventKind::Midi { channel: u4::new(9), message: MidiMessage::NoteOn { key: u7::new(k), vel: u7::new(90) } },
        };
        let off = |d, k| TrackEvent {
            delta: u28::new(d),
            kind: TrackEventKind::Midi { channel: u4::new(9), message: MidiMessage::NoteOn { key: u7::new(k), vel: u7::new(0) } },
        };
        smf.tracks.push(vec![on(0, 36), on(96, 36), off(48, 36), on(48, 38), meta(0, MetaMessage::EndOfTrack)]);
        let mut bytes = vec![];
        smf.write_std(&mut bytes).unwrap();
        let im = import(&bytes, BAR).unwrap();
        let got: Vec<(u8, u32, u32)> = im.notes.iter().map(|n| (n.pitch, n.start, n.length)).collect();
        // The open note 38 closes at end of track with the minimum length.
        assert_eq!(got, vec![(36, 0, 960), (36, 960, 480), (38, 1920, 1)]);
        assert_eq!(im.length_ticks, BAR);
        assert!(import(b"nope", BAR).is_err());
    }
}
