//! The authoritative project state. Every edit is a [`Command`]; the engine
//! applies it, records one undo step, and bumps the revision.

use crate::model::*;
use crate::profile::{self, Profiles};
use serde::{Deserialize, Serialize};

const UNDO_LIMIT: usize = 500;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Command {
    AddNotes { clip: String, notes: Vec<Note> },
    /// Replace notes by id. Unknown ids are ignored (last write wins per note).
    UpdateNotes { clip: String, notes: Vec<Note> },
    DeleteNotes { clip: String, ids: Vec<u64> },
    SetClip {
        clip: String,
        length_ticks: Option<u32>,
        key: Option<String>,
        scale: Option<String>,
    },
    SetBpm { bpm: f64 },
    AddTrack { track: Track },
    UpdateTrack { track: Track },
    RemoveTrack { id: String },
    SetClockOut { ports: Vec<String> },
    /// Input port pattern for the note keyboard; empty disables input.
    SetInput { port: String },
    /// Fold pitches into the device's range and enforce its voice limit.
    /// `device` defaults to the clip's own device.
    FitClip { clip: String, device: Option<String> },
    /// Several commands applied as a single undo step.
    Batch { cmds: Vec<Command> },
    Undo,
    Redo,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    /// Ids assigned to notes created by `addNotes`, in order.
    pub ids: Vec<u64>,
}

/// One undo step: the state of each touched item before and after.
#[derive(Debug, Clone)]
struct Step {
    clips: Vec<(String, Option<Clip>, Option<Clip>)>,
    meta: Option<(ProjectMeta, ProjectMeta)>,
}

pub struct Engine {
    pub project: Project,
    pub profiles: Profiles,
    pub rev: u64,
    pub dirty: bool,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl Engine {
    pub fn new(project: Project) -> Self {
        Self::with_profiles(project, profile::builtin())
    }

    pub fn with_profiles(project: Project, profiles: Profiles) -> Self {
        Engine { project, profiles, rev: 0, dirty: false, undo: vec![], redo: vec![] }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn apply(&mut self, cmd: Command) -> Result<Outcome, String> {
        match cmd {
            Command::Undo => {
                let step = self.undo.pop().ok_or("nothing to undo")?;
                self.restore(&step, false);
                self.redo.push(step);
                self.touch();
                Ok(Outcome::default())
            }
            Command::Redo => {
                let step = self.redo.pop().ok_or("nothing to redo")?;
                self.restore(&step, true);
                self.undo.push(step);
                self.touch();
                Ok(Outcome::default())
            }
            cmd => {
                // Work on a scratch copy so a failing command (or batch) changes nothing.
                let before = self.project.clone();
                let mut out = Outcome::default();
                if let Err(e) = apply_edit(&mut self.project, &self.profiles, cmd, &mut out) {
                    self.project = before;
                    return Err(e);
                }
                let step = diff(&before, &self.project);
                if step.clips.is_empty() && step.meta.is_none() {
                    return Ok(out);
                }
                self.undo.push(step);
                if self.undo.len() > UNDO_LIMIT {
                    self.undo.remove(0);
                }
                self.redo.clear();
                self.touch();
                Ok(out)
            }
        }
    }

    fn touch(&mut self) {
        self.rev += 1;
        self.dirty = true;
    }

    fn restore(&mut self, step: &Step, forward: bool) {
        for (id, before, after) in &step.clips {
            let target = if forward { after } else { before };
            match target {
                Some(c) => {
                    self.project.clips.insert(id.clone(), c.clone());
                }
                None => {
                    self.project.clips.remove(id);
                }
            }
        }
        if let Some((before, after)) = &step.meta {
            let mut m = if forward { after.clone() } else { before.clone() };
            // Never hand out a note id twice, even after undo.
            m.next_note_id = m.next_note_id.max(self.project.meta.next_note_id);
            self.project.meta = m;
        }
    }
}

fn diff(before: &Project, after: &Project) -> Step {
    let mut clips = vec![];
    let ids: std::collections::BTreeSet<&String> =
        before.clips.keys().chain(after.clips.keys()).collect();
    for id in ids {
        let (b, a) = (before.clips.get(id), after.clips.get(id));
        if b != a {
            clips.push((id.clone(), b.cloned(), a.cloned()));
        }
    }
    let meta = (before.meta != after.meta).then(|| (before.meta.clone(), after.meta.clone()));
    Step { clips, meta }
}

fn clip_mut<'a>(p: &'a mut Project, id: &str) -> Result<&'a mut Clip, String> {
    p.clips.get_mut(id).ok_or_else(|| format!("no clip '{id}'"))
}

fn sort_notes(c: &mut Clip) {
    c.notes.sort_by_key(|n| (n.start, n.pitch, n.id));
}

fn apply_edit(p: &mut Project, profiles: &Profiles, cmd: Command, out: &mut Outcome) -> Result<(), String> {
    match cmd {
        Command::AddNotes { clip, notes } => {
            let mut next = p.meta.next_note_id;
            let c = clip_mut(p, &clip)?;
            for mut n in notes {
                validate_note(&n, c.length_ticks)?;
                n.id = next;
                next += 1;
                out.ids.push(n.id);
                c.notes.push(n);
            }
            sort_notes(c);
            p.meta.next_note_id = next;
        }
        Command::UpdateNotes { clip, notes } => {
            let c = clip_mut(p, &clip)?;
            for n in notes {
                validate_note(&n, c.length_ticks)?;
                if let Some(slot) = c.notes.iter_mut().find(|x| x.id == n.id) {
                    *slot = n;
                }
            }
            sort_notes(c);
        }
        Command::DeleteNotes { clip, ids } => {
            let c = clip_mut(p, &clip)?;
            c.notes.retain(|n| !ids.contains(&n.id));
        }
        Command::SetClip { clip, length_ticks, key, scale } => {
            let c = clip_mut(p, &clip)?;
            if let Some(len) = length_ticks {
                if len < PPQ / 4 || len > PPQ * 4 * 256 {
                    return Err(format!("clip length {len} out of range"));
                }
                c.length_ticks = len;
                // Notes past the new end are dropped; undo brings them back.
                c.notes.retain(|n| n.start < len);
            }
            if let Some(k) = key {
                c.key = k;
            }
            if let Some(s) = scale {
                c.scale = s;
            }
        }
        Command::SetBpm { bpm } => {
            if !(20.0..=400.0).contains(&bpm) {
                return Err(format!("bpm {bpm} out of range 20-400"));
            }
            p.meta.bpm = bpm;
        }
        Command::AddTrack { track } => {
            check_track(&track)?;
            if p.meta.tracks.iter().any(|t| t.id == track.id) {
                return Err(format!("track '{}' exists", track.id));
            }
            if !p.clips.contains_key(&track.clip) {
                p.clips.insert(
                    track.clip.clone(),
                    Clip {
                        clip: track.clip.clone(),
                        device: track.device.clone(),
                        length_ticks: PPQ * 16,
                        key: p.meta.key.clone(),
                        scale: p.meta.scale.clone(),
                        bpm: p.meta.bpm,
                        notes: vec![],
                        cc: vec![],
                    },
                );
            }
            if let Some(c) = p.clips.get_mut(&track.clip) {
                c.device = track.device.clone();
            }
            p.meta.tracks.push(track);
        }
        Command::UpdateTrack { track } => {
            check_track(&track)?;
            if !p.clips.contains_key(&track.clip) {
                return Err(format!("no clip '{}'", track.clip));
            }
            let slot = p
                .meta
                .tracks
                .iter_mut()
                .find(|t| t.id == track.id)
                .ok_or_else(|| format!("no track '{}'", track.id))?;
            *slot = track.clone();
            // The clip follows its track's device, so it travels with the right profile.
            if let Some(c) = p.clips.get_mut(&track.clip) {
                c.device = track.device;
            }
        }
        Command::RemoveTrack { id } => {
            let before = p.meta.tracks.len();
            p.meta.tracks.retain(|t| t.id != id);
            if p.meta.tracks.len() == before {
                return Err(format!("no track '{id}'"));
            }
        }
        Command::SetClockOut { ports } => p.meta.clock_out = ports,
        Command::SetInput { port } => p.meta.input = port,
        Command::FitClip { clip, device } => {
            let c = clip_mut(p, &clip)?;
            let id = device.unwrap_or_else(|| c.device.clone());
            let prof = profile::get(profiles, &id).ok_or_else(|| format!("no device profile '{id}'"))?;
            let fit = profile::fit_notes(&c.notes, prof);
            c.notes.retain(|n| !fit.dropped.contains(&n.id));
            for n in fit.changed {
                if let Some(slot) = c.notes.iter_mut().find(|x| x.id == n.id) {
                    *slot = n;
                }
            }
            sort_notes(c);
        }
        Command::Batch { cmds } => {
            for c in cmds {
                if matches!(c, Command::Undo | Command::Redo | Command::Batch { .. }) {
                    return Err("batch may not contain undo, redo or batch".into());
                }
                apply_edit(p, profiles, c, out)?;
            }
        }
        Command::Undo | Command::Redo => unreachable!(),
    }
    Ok(())
}

fn check_track(t: &Track) -> Result<(), String> {
    if !valid_id(&t.id) || !valid_id(&t.clip) {
        return Err("track and clip ids must be lowercase a-z, 0-9, '-' or '_'".into());
    }
    if !(1..=16).contains(&t.channel) {
        return Err(format!("channel {} out of range 1-16", t.channel));
    }
    if !(SWING_MIN..=SWING_MAX).contains(&t.swing) {
        return Err(format!("swing {} out of range {SWING_MIN}-{SWING_MAX}", t.swing));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(pitch: u8, start: u32) -> Note {
        Note { id: 0, pitch, start, length: 240, velocity: 100, muted: false }
    }

    #[test]
    fn add_assigns_ids_and_undo_redo_roundtrip() {
        let mut e = Engine::new(Project::new("t"));
        let out = e
            .apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![note(60, 0), note(64, 0)] })
            .unwrap();
        assert_eq!(out.ids, vec![1, 2]);
        assert_eq!(e.project.clips["clip-1"].notes.len(), 2);
        e.apply(Command::Undo).unwrap();
        assert!(e.project.clips["clip-1"].notes.is_empty());
        e.apply(Command::Redo).unwrap();
        assert_eq!(e.project.clips["clip-1"].notes.len(), 2);
        // ids are never reused
        e.apply(Command::Undo).unwrap();
        let out = e.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![note(60, 0)] }).unwrap();
        assert_eq!(out.ids, vec![3]);
        assert!(!e.can_redo());
    }

    #[test]
    fn failing_batch_changes_nothing() {
        let mut e = Engine::new(Project::new("t"));
        let bad = Note { velocity: 0, ..note(60, 0) };
        let r = e.apply(Command::Batch {
            cmds: vec![
                Command::AddNotes { clip: "clip-1".into(), notes: vec![note(60, 0)] },
                Command::AddNotes { clip: "clip-1".into(), notes: vec![bad] },
            ],
        });
        assert!(r.is_err());
        assert!(e.project.clips["clip-1"].notes.is_empty());
        assert!(!e.can_undo());
        assert_eq!(e.rev, 0);
    }

    #[test]
    fn batch_is_one_undo_step() {
        let mut e = Engine::new(Project::new("t"));
        e.apply(Command::Batch {
            cmds: vec![
                Command::AddNotes { clip: "clip-1".into(), notes: vec![note(60, 0)] },
                Command::SetBpm { bpm: 90.0 },
            ],
        })
        .unwrap();
        e.apply(Command::Undo).unwrap();
        assert!(e.project.clips["clip-1"].notes.is_empty());
        assert_eq!(e.project.meta.bpm, 120.0);
        assert!(!e.can_undo());
    }

    #[test]
    fn update_and_delete() {
        let mut e = Engine::new(Project::new("t"));
        let ids = e.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![note(60, 0)] }).unwrap().ids;
        let mut n = e.project.clips["clip-1"].notes[0].clone();
        n.pitch = 62;
        n.start = 480;
        e.apply(Command::UpdateNotes { clip: "clip-1".into(), notes: vec![n] }).unwrap();
        assert_eq!(e.project.clips["clip-1"].notes[0].pitch, 62);
        e.apply(Command::DeleteNotes { clip: "clip-1".into(), ids }).unwrap();
        assert!(e.project.clips["clip-1"].notes.is_empty());
        e.apply(Command::Undo).unwrap();
        assert_eq!(e.project.clips["clip-1"].notes[0].pitch, 62);
    }

    #[test]
    fn rejects_bad_notes_and_ids() {
        let mut e = Engine::new(Project::new("t"));
        assert!(e.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![note(200, 0)] }).is_err());
        assert!(e.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![note(60, 999_999)] }).is_err());
        let mut t = e.project.meta.tracks[0].clone();
        t.id = "../evil".into();
        assert!(e.apply(Command::AddTrack { track: t }).is_err());
    }

    #[test]
    fn fit_clip_is_one_undo_step_and_track_device_syncs_clip() {
        let mut e = Engine::new(Project::new("t"));
        let mut t = e.project.meta.tracks[0].clone();
        t.device = "nts1mk2".into();
        e.apply(Command::UpdateTrack { track: t }).unwrap();
        assert_eq!(e.project.clips["clip-1"].device, "nts1mk2");
        let chord = vec![note(48, 0), note(52, 0), note(55, 0)];
        e.apply(Command::AddNotes { clip: "clip-1".into(), notes: chord }).unwrap();
        e.apply(Command::FitClip { clip: "clip-1".into(), device: None }).unwrap();
        let pitches: Vec<u8> = e.project.clips["clip-1"].notes.iter().map(|n| n.pitch).collect();
        assert_eq!(pitches, vec![48]);
        e.apply(Command::Undo).unwrap();
        assert_eq!(e.project.clips["clip-1"].notes.len(), 3);
    }

    #[test]
    fn swing_range_checked() {
        let mut e = Engine::new(Project::new("t"));
        let mut t = e.project.meta.tracks[0].clone();
        t.swing = 90;
        assert!(e.apply(Command::UpdateTrack { track: t.clone() }).is_err());
        t.swing = 66;
        e.apply(Command::UpdateTrack { track: t }).unwrap();
        // Old project files without swing still parse.
        let t: Track = serde_json::from_str(
            r#"{"id":"a","name":"A","device":"generic","channel":1,"clip":"c"}"#,
        )
        .unwrap();
        assert_eq!(t.swing, 50);
    }

    #[test]
    fn command_json_shape() {
        let c: Command = serde_json::from_str(
            r#"{"op":"setClip","clip":"clip-1","lengthTicks":7680}"#,
        )
        .unwrap();
        assert!(matches!(c, Command::SetClip { length_ticks: Some(7680), .. }));
    }
}
