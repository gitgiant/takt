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
    /// Change only the given fields of a track, so clients editing different
    /// fields at once do not overwrite each other. `patch: ""` clears the patch.
    EditTrack {
        id: String,
        name: Option<String>,
        device: Option<String>,
        port: Option<String>,
        channel: Option<u8>,
        clip: Option<String>,
        mute: Option<bool>,
        solo: Option<bool>,
        swing: Option<u8>,
        patch: Option<String>,
    },
    /// Replace one controller's events in a clip (a CC lane).
    SetCc { clip: String, cc: u8, events: Vec<CcEvent> },
    RemoveTrack { id: String },
    SetClockOut { ports: Vec<String> },
    /// Input port pattern for the note keyboard; empty disables input.
    SetInput { port: String },
    /// Fold pitches into the device's range and enforce its voice limit.
    /// `device` defaults to the clip's own device.
    FitClip { clip: String, device: Option<String> },
    /// New clip, made the track's current clip. `copyFrom` duplicates a clip;
    /// otherwise it is empty, `lengthTicks` long (default: the current clip's).
    NewClip { clip: String, track: String, copy_from: Option<String>, length_ticks: Option<u32> },
    /// Delete a clip that no track has as its current clip, with its placements.
    DeleteClip { clip: String },
    /// Make `clip` the track's current clip. Not an undo step.
    SelectClip { track: String, clip: String },
    /// Place clips on the playlist; ids are assigned and returned.
    AddPlacements { placements: Vec<Placement> },
    /// Replace placements by id.
    UpdatePlacements { placements: Vec<Placement> },
    DeletePlacements { ids: Vec<u64> },
    /// Add a marker; its id is returned.
    AddMarker { marker: Marker },
    UpdateMarker { marker: Marker },
    DeleteMarker { id: u64 },
    /// Song-mode loop region; none loops the whole song. Not an undo step.
    SetLoop { region: Option<[u32; 2]> },
    /// Create or replace a patch (a DX7 voice).
    SetPatch { patch: Patch },
    /// Delete a patch; tracks using it are left without one.
    DeletePatch { id: String },
    /// Set or clear the approved song map (song AI).
    SetSongPlan { plan: Option<SongPlan> },
    /// Several commands applied as a single undo step.
    Batch { cmds: Vec<Command> },
    Undo,
    Redo,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    /// Ids assigned to notes created by `addNotes` (or placements and
    /// markers by `addPlacements` and `addMarker`), in order.
    pub ids: Vec<u64>,
}

/// One undo step: the state of each touched item before and after.
#[derive(Debug, Clone)]
struct Step {
    clips: Vec<(String, Option<Clip>, Option<Clip>)>,
    patches: Vec<(String, Option<Patch>, Option<Patch>)>,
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
            // View state that is saved with the project but is not an edit.
            cmd @ (Command::SelectClip { .. } | Command::SetLoop { .. }) => {
                let mut out = Outcome::default();
                let before = self.project.meta.clone();
                apply_edit(&mut self.project, &self.profiles, cmd, &mut out)?;
                if self.project.meta != before {
                    self.touch();
                }
                Ok(out)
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
                if step.clips.is_empty() && step.patches.is_empty() && step.meta.is_none() {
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
        for (id, before, after) in &step.patches {
            match if forward { after } else { before } {
                Some(x) => {
                    self.project.patches.insert(id.clone(), x.clone());
                }
                None => {
                    self.project.patches.remove(id);
                }
            }
        }
        if let Some((before, after)) = &step.meta {
            let mut m = if forward { after.clone() } else { before.clone() };
            let cur = &self.project.meta;
            // Never hand out an id twice, even after undo.
            m.next_note_id = m.next_note_id.max(cur.next_note_id);
            m.next_item_id = m.next_item_id.max(cur.next_item_id);
            // Clip selection and the loop region are not undone.
            m.loop_region = cur.loop_region;
            for t in &mut m.tracks {
                if let Some(c) = cur.tracks.iter().find(|c| c.id == t.id) {
                    if self.project.clips.contains_key(&c.clip) {
                        t.clip = c.clip.clone();
                    }
                }
            }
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
    let mut patches = vec![];
    let ids: std::collections::BTreeSet<&String> = before.patches.keys().chain(after.patches.keys()).collect();
    for id in ids {
        let (b, a) = (before.patches.get(id), after.patches.get(id));
        if b != a {
            patches.push((id.clone(), b.cloned(), a.cloned()));
        }
    }
    let meta = (before.meta != after.meta).then(|| (before.meta.clone(), after.meta.clone()));
    Step { clips, patches, meta }
}

fn clip_mut<'a>(p: &'a mut Project, id: &str) -> Result<&'a mut Clip, String> {
    p.clips.get_mut(id).ok_or_else(|| format!("no clip '{id}'"))
}

fn sort_notes(c: &mut Clip) {
    c.notes.sort_by_key(|n| (n.start, n.pitch, n.id));
}

/// Apply an edit to a project outside any engine (previews). No undo step.
pub fn apply_to(p: &mut Project, profiles: &Profiles, cmd: Command) -> Result<Outcome, String> {
    if matches!(cmd, Command::Undo | Command::Redo) {
        return Err("undo and redo need an engine".into());
    }
    let mut out = Outcome::default();
    apply_edit(p, profiles, cmd, &mut out)?;
    Ok(out)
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
                // Notes and CC past the new end are dropped; undo brings them back.
                c.notes.retain(|n| n.start < len);
                c.cc.retain(|e| e.tick < len);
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
            if track.patch.as_ref().is_some_and(|id| !p.patches.contains_key(id)) {
                return Err("no such patch".into());
            }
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
            if let Some(id) = &track.patch {
                if !p.patches.contains_key(id) {
                    return Err(format!("no patch '{id}'"));
                }
            }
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
        Command::EditTrack { id, name, device, port, channel, clip, mute, solo, swing, patch } => {
            let mut t = p.meta.tracks.iter().find(|t| t.id == id).cloned().ok_or_else(|| format!("no track '{id}'"))?;
            if let Some(x) = name {
                t.name = x;
            }
            if let Some(x) = device {
                t.device = x;
            }
            if let Some(x) = port {
                t.port = x;
            }
            if let Some(x) = channel {
                t.channel = x;
            }
            if let Some(x) = clip {
                t.clip = x;
            }
            if let Some(x) = mute {
                t.mute = x;
            }
            if let Some(x) = solo {
                t.solo = x;
            }
            if let Some(x) = swing {
                t.swing = x;
            }
            if let Some(x) = patch {
                t.patch = (!x.is_empty()).then_some(x);
            }
            return apply_edit(p, profiles, Command::UpdateTrack { track: t }, out);
        }
        Command::SetCc { clip, cc, mut events } => {
            let c = clip_mut(p, &clip)?;
            for e in &mut events {
                e.cc = cc;
                validate_cc(e, c.length_ticks)?;
            }
            events.sort_by_key(|e| e.tick);
            events.dedup_by_key(|e| e.tick);
            c.cc.retain(|e| e.cc != cc);
            c.cc.extend(events);
            c.cc.sort_by_key(|e| (e.tick, e.cc));
        }
        Command::RemoveTrack { id } => {
            let before = p.meta.tracks.len();
            p.meta.tracks.retain(|t| t.id != id);
            if p.meta.tracks.len() == before {
                return Err(format!("no track '{id}'"));
            }
            p.meta.placements.retain(|x| x.track != id);
        }
        Command::NewClip { clip, track, copy_from, length_ticks } => {
            if !valid_id(&clip) {
                return Err("clip ids must be lowercase a-z, 0-9, '-' or '_'".into());
            }
            if p.clips.contains_key(&clip) {
                return Err(format!("clip '{clip}' exists"));
            }
            let t = p.meta.tracks.iter().find(|t| t.id == track).ok_or_else(|| format!("no track '{track}'"))?;
            let new = match copy_from {
                Some(src) => Clip { clip: clip.clone(), ..p.clips.get(&src).ok_or_else(|| format!("no clip '{src}'"))?.clone() },
                None => {
                    let len = length_ticks.or_else(|| p.clips.get(&t.clip).map(|c| c.length_ticks)).unwrap_or(PPQ * 16);
                    if !(PPQ / 4..=PPQ * 4 * 256).contains(&len) {
                        return Err(format!("clip length {len} out of range"));
                    }
                    Clip {
                        clip: clip.clone(),
                        device: t.device.clone(),
                        length_ticks: len,
                        key: p.meta.key.clone(),
                        scale: p.meta.scale.clone(),
                        bpm: p.meta.bpm,
                        notes: vec![],
                        cc: vec![],
                    }
                }
            };
            // Copied notes get fresh ids so ids stay unique across clips.
            let mut new = new;
            for n in &mut new.notes {
                n.id = p.meta.next_note_id;
                p.meta.next_note_id += 1;
            }
            p.clips.insert(clip.clone(), new);
            p.meta.tracks.iter_mut().find(|t| t.id == track).unwrap().clip = clip;
        }
        Command::DeleteClip { clip } => {
            if let Some(t) = p.meta.tracks.iter().find(|t| t.clip == clip) {
                return Err(format!("'{clip}' is the current clip of {}; pick another clip there first", t.name));
            }
            p.clips.remove(&clip).ok_or_else(|| format!("no clip '{clip}'"))?;
            p.meta.placements.retain(|x| x.clip != clip);
        }
        Command::SelectClip { track, clip } => {
            if !p.clips.contains_key(&clip) {
                return Err(format!("no clip '{clip}'"));
            }
            let t = p.meta.tracks.iter_mut().find(|t| t.id == track).ok_or_else(|| format!("no track '{track}'"))?;
            t.clip = clip;
        }
        Command::AddPlacements { placements } => {
            for mut x in placements {
                check_placement(p, &x)?;
                x.id = p.meta.next_item_id;
                p.meta.next_item_id += 1;
                out.ids.push(x.id);
                p.meta.placements.push(x);
            }
            sort_placements(p);
        }
        Command::UpdatePlacements { placements } => {
            for x in placements {
                check_placement(p, &x)?;
                if let Some(slot) = p.meta.placements.iter_mut().find(|y| y.id == x.id) {
                    *slot = x;
                }
            }
            sort_placements(p);
        }
        Command::DeletePlacements { ids } => p.meta.placements.retain(|x| !ids.contains(&x.id)),
        Command::AddMarker { mut marker } => {
            check_marker(&marker)?;
            marker.id = p.meta.next_item_id;
            p.meta.next_item_id += 1;
            out.ids.push(marker.id);
            p.meta.markers.push(marker);
            p.meta.markers.sort_by_key(|m| (m.tick, m.id));
        }
        Command::UpdateMarker { marker } => {
            check_marker(&marker)?;
            let slot = p.meta.markers.iter_mut().find(|m| m.id == marker.id).ok_or("no such marker")?;
            *slot = marker;
            p.meta.markers.sort_by_key(|m| (m.tick, m.id));
        }
        Command::DeleteMarker { id } => p.meta.markers.retain(|m| m.id != id),
        Command::SetLoop { region } => {
            if let Some([a, b]) = region {
                if a >= b || b > MAX_SONG_TICKS {
                    return Err("loop region must have start < end within the song".into());
                }
            }
            p.meta.loop_region = region;
        }
        Command::SetPatch { patch } => {
            if !valid_id(&patch.id) {
                return Err("patch ids must be lowercase a-z, 0-9, '-' or '_'".into());
            }
            patch.voice.to_vced()?;
            p.patches.insert(patch.id.clone(), patch);
        }
        Command::DeletePatch { id } => {
            p.patches.remove(&id).ok_or_else(|| format!("no patch '{id}'"))?;
            for t in &mut p.meta.tracks {
                if t.patch.as_deref() == Some(id.as_str()) {
                    t.patch = None;
                }
            }
        }
        Command::SetSongPlan { plan } => {
            if let Some(plan) = &plan {
                check_song_plan(plan)?;
            }
            p.meta.song_plan = plan;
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

fn check_placement(p: &Project, x: &Placement) -> Result<(), String> {
    if !p.meta.tracks.iter().any(|t| t.id == x.track) {
        return Err(format!("no track '{}'", x.track));
    }
    if !p.clips.contains_key(&x.clip) {
        return Err(format!("no clip '{}'", x.clip));
    }
    if x.length < PPQ / 4 {
        return Err("placement shorter than a 16th".into());
    }
    if x.start as u64 + x.length as u64 > MAX_SONG_TICKS as u64 {
        return Err("placement past the end of the song (1024 bars)".into());
    }
    Ok(())
}

fn sort_placements(p: &mut Project) {
    p.meta.placements.sort_by_key(|x| (x.start, x.id));
}

fn check_marker(m: &Marker) -> Result<(), String> {
    if m.tick >= MAX_SONG_TICKS {
        return Err("marker past the end of the song".into());
    }
    if m.name.chars().count() > 64 {
        return Err("marker names are at most 64 characters".into());
    }
    Ok(())
}

pub const MAX_SECTIONS: usize = 64;

pub fn check_song_plan(plan: &SongPlan) -> Result<(), String> {
    if plan.sections.is_empty() || plan.sections.len() > MAX_SECTIONS {
        return Err(format!("a song map has 1 to {MAX_SECTIONS} sections"));
    }
    if plan.sections.iter().any(|s| s.bars == 0 || s.bars > 256) {
        return Err("sections are 1 to 256 bars".into());
    }
    if plan.sections.iter().map(|s| s.bars as u64).sum::<u64>() * (PPQ as u64 * 4) > MAX_SONG_TICKS as u64 {
        return Err("the song map is longer than 1024 bars".into());
    }
    if plan.sections.iter().any(|s| s.name.chars().count() > 64) {
        return Err("section names are at most 64 characters".into());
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
        Note { id: 0, pitch, start, length: 240, velocity: 100, muted: false, chance: 100 }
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

    fn place(start: u32) -> Placement {
        Placement { id: 0, track: "track-1".into(), clip: "clip-1".into(), start, length: PPQ * 4 }
    }

    #[test]
    fn edit_track_changes_only_given_fields_and_cc_lanes_replace() {
        let mut e = Engine::new(Project::new("t"));
        let edit = |swing: Option<u8>, port: Option<&str>| Command::EditTrack {
            id: "track-1".into(), name: None, device: None, port: port.map(String::from), channel: None,
            clip: None, mute: None, solo: None, swing, patch: None,
        };
        // Two clients: one sets swing, the other the port; both survive.
        e.apply(edit(Some(60), None)).unwrap();
        e.apply(edit(None, Some("FM-1"))).unwrap();
        let t = &e.project.meta.tracks[0];
        assert_eq!((t.swing, t.port.as_str()), (60, "FM-1"));
        assert!(e.apply(edit(Some(99), None)).is_err(), "validated like updateTrack");

        let ev = |tick, value| CcEvent { cc: 0, tick, value };
        e.apply(Command::SetCc { clip: "clip-1".into(), cc: 74, events: vec![ev(960, 100), ev(0, 10), ev(0, 11)] }).unwrap();
        e.apply(Command::SetCc { clip: "clip-1".into(), cc: 1, events: vec![ev(0, 5)] }).unwrap();
        let cc: Vec<_> = e.project.clips["clip-1"].cc.iter().map(|x| (x.cc, x.tick, x.value)).collect();
        assert_eq!(cc, vec![(1, 0, 5), (74, 0, 10), (74, 960, 100)]);
        e.apply(Command::SetCc { clip: "clip-1".into(), cc: 74, events: vec![] }).unwrap();
        assert_eq!(e.project.clips["clip-1"].cc.len(), 1);
        e.apply(Command::Undo).unwrap();
        assert_eq!(e.project.clips["clip-1"].cc.len(), 3);
        assert!(e.apply(Command::SetCc { clip: "clip-1".into(), cc: 121, events: vec![ev(0, 0)] }).is_err());
        assert!(e.apply(Command::SetCc { clip: "clip-1".into(), cc: 7, events: vec![ev(PPQ * 99, 0)] }).is_err());
        let mut n = Note { id: 0, pitch: 60, start: 0, length: 10, velocity: 90, muted: false, chance: 0 };
        assert!(e.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![n.clone()] }).is_err());
        n.chance = 50;
        e.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![n] }).unwrap();
    }

    #[test]
    fn patches_undo_and_follow_tracks() {
        let mut e = Engine::new(Project::new("t"));
        let mut v = crate::dx7::Voice::init();
        v.name = "BRASS".into();
        e.apply(Command::SetPatch { patch: Patch { id: "brass".into(), voice: v.clone() } }).unwrap();
        let mut t = e.project.meta.tracks[0].clone();
        t.patch = Some("brass".into());
        e.apply(Command::UpdateTrack { track: t.clone() }).unwrap();
        v.algorithm = 40;
        assert!(e.apply(Command::SetPatch { patch: Patch { id: "brass".into(), voice: v.clone() } }).is_err());
        assert!(e.apply(Command::SetPatch { patch: Patch { id: "Bad Id".into(), voice: crate::dx7::Voice::init() } }).is_err());
        e.apply(Command::DeletePatch { id: "brass".into() }).unwrap();
        assert!(e.project.meta.tracks[0].patch.is_none());
        e.apply(Command::Undo).unwrap();
        assert_eq!(e.project.meta.tracks[0].patch.as_deref(), Some("brass"));
        assert_eq!(e.project.patches["brass"].voice.name, "BRASS");
        e.apply(Command::Undo).unwrap();
        e.apply(Command::Undo).unwrap();
        assert!(e.project.patches.is_empty());
        t.patch = Some("nope".into());
        assert!(e.apply(Command::UpdateTrack { track: t }).is_err());
    }

    #[test]
    fn arrangement_edits_undo_but_selection_and_loop_do_not() {
        let mut e = Engine::new(Project::new("t"));
        e.apply(Command::AddNotes { clip: "clip-1".into(), notes: vec![note(60, 0)] }).unwrap();
        let out = e.apply(Command::AddPlacements { placements: vec![place(PPQ * 16), place(PPQ * 32)] }).unwrap();
        assert_eq!(out.ids, vec![2, 3]);
        assert_eq!(e.project.meta.placements.len(), 3);
        let mut moved = e.project.meta.placements[1].clone();
        moved.start = PPQ * 64;
        e.apply(Command::UpdatePlacements { placements: vec![moved] }).unwrap();
        assert_eq!(e.project.meta.placements.last().unwrap().start, PPQ * 64, "kept sorted by start");

        // A copy of the clip with fresh note ids, selected on the track.
        e.apply(Command::NewClip { clip: "clip-2".into(), track: "track-1".into(), copy_from: Some("clip-1".into()), length_ticks: None }).unwrap();
        assert_eq!(e.project.meta.tracks[0].clip, "clip-2");
        assert_ne!(e.project.clips["clip-2"].notes[0].id, e.project.clips["clip-1"].notes[0].id);

        // Selecting and looping are saved but are not undo steps.
        e.apply(Command::SelectClip { track: "track-1".into(), clip: "clip-1".into() }).unwrap();
        e.apply(Command::SetLoop { region: Some([0, PPQ * 4]) }).unwrap();
        assert!(e.apply(Command::SetLoop { region: Some([PPQ, PPQ]) }).is_err());
        e.apply(Command::Undo).unwrap(); // undoes NewClip
        assert!(!e.project.clips.contains_key("clip-2"));
        assert_eq!(e.project.meta.tracks[0].clip, "clip-1");
        assert_eq!(e.project.meta.loop_region, Some([0, PPQ * 4]), "undo keeps the loop region");
        e.apply(Command::Undo).unwrap(); // undoes the move
        assert_eq!(e.project.meta.placements.last().unwrap().start, PPQ * 32);
        e.apply(Command::Redo).unwrap();
        e.apply(Command::Redo).unwrap();
        assert_eq!(e.project.meta.tracks[0].clip, "clip-1", "redo keeps the current selection");

        // Clips in use as a current clip cannot be deleted; others take their placements along.
        assert!(e.apply(Command::DeleteClip { clip: "clip-1".into() }).is_err());
        e.apply(Command::AddPlacements { placements: vec![Placement { clip: "clip-2".into(), ..place(0) }] }).unwrap();
        e.apply(Command::DeleteClip { clip: "clip-2".into() }).unwrap();
        assert!(e.project.meta.placements.iter().all(|x| x.clip == "clip-1"));

        // Bad placements are refused.
        assert!(e.apply(Command::AddPlacements { placements: vec![Placement { track: "nope".into(), ..place(0) }] }).is_err());
        assert!(e.apply(Command::AddPlacements { placements: vec![Placement { length: 10, ..place(0) }] }).is_err());

        // Markers.
        let id = e.apply(Command::AddMarker { marker: Marker { id: 0, tick: PPQ * 16, name: "Chorus".into() } }).unwrap().ids[0];
        e.apply(Command::UpdateMarker { marker: Marker { id, tick: PPQ * 8, name: "Verse".into() } }).unwrap();
        assert_eq!(e.project.meta.markers[0].name, "Verse");
        e.apply(Command::DeleteMarker { id }).unwrap();
        assert!(e.project.meta.markers.is_empty());

        // Removing a track removes its placements.
        e.apply(Command::RemoveTrack { id: "track-1".into() }).unwrap();
        assert!(e.project.meta.placements.is_empty());
        assert_eq!(e.project.meta.song_end(), PPQ * 4);
    }
}
