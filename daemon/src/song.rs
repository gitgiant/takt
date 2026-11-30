//! Song AI, in stages. First the model plans a section map (sections, bar
//! counts, a role per track per section); the user edits and approves it, and
//! the sections become timeline markers. Then the model fills one section at a
//! time: a clip per playing track, shown as ghost placements, auditioned in a
//! loop, and kept as one undo step or written again.
//!
//! As with clips, the model never writes MIDI bytes: parts come back as notes
//! in the clip contract and are sanitized and fitted to each device here.

use crate::ai::{BAR, RawNote};
use crate::engine::{self, Command};
use crate::model::{Note, Placement, Project, Role, Section, SongPlan, valid_id};
use crate::music;
use crate::profile::{self, DeviceProfile, Profiles};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Longest section the model may plan.
pub const MAX_PLAN_BARS: u32 = 64;
/// Longest song the model may plan, in bars.
pub const MAX_SONG_BARS: u32 = 256;
const CONTEXT_NOTE_CAP: usize = 256;
const CONTEXT_CLIP_CAP: usize = 24;

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRequest {
    pub prompt: String,
    /// Rough length in bars; none lets the model choose.
    #[serde(default)]
    pub bars: Option<u32>,
    /// The map as the user has it now (a draft they edited), to refine.
    #[serde(default)]
    pub current: Option<SongPlan>,
    /// Continue the planning conversation.
    #[serde(default)]
    pub follow_up: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FillRequest {
    /// Index into the approved song map.
    pub section: usize,
    #[serde(default)]
    pub prompt: String,
    /// Snap every note to the project's key and scale.
    #[serde(default = "yes")]
    pub scale_lock: bool,
}

// ---- prompts ----

pub fn system_prompt(profiles: &Profiles) -> String {
    let devices: Vec<&DeviceProfile> = profiles.values().collect();
    format!("{}\n\nDevice profiles (JSON):\n{}", SYSTEM, serde_json::to_string_pretty(&devices).expect("profiles serialize"))
}

const SYSTEM: &str = r#"You arrange songs for Takt, a sequencer that plays external hardware synths. Each track is one device. You work in two stages, and each request says which one in `task`.

Time is in ticks at 960 per quarter note: a 16th is 240, an 8th 480, a beat 960, a 4/4 bar 3840. Notes are [pitch, start, length, velocity] with MIDI pitch (60 = middle C), start in ticks from the clip start, length in ticks, velocity 1-127.

## task "plan"

Return a section map for the song described: sections in playing order, each with a short name (Intro, Verse 1, Build, Drop...), a bar count, a one-sentence description of its energy and what happens, and a role for every track. A role says what that track plays in the section in a few words ("driving 8th-note bass", "pad holding chords", "lead hook, call and response"). Use "rest" when the track is silent. Bar counts are usually 4, 8 or 16. Not every track plays in every section: arrangement is mostly about what is left out. If `currentMap` is given, it is the map as the musician has it now (they may have edited it); change only what the request asks for. Keep the total length near `targetBars` when it is given.

## task "fill"

Write the clips for one section (`section`) of the approved map. Return one part for each track listed in `write`, following its role and the section's description. Each part is a clip of `bars` bars (1 up to the section length) that loops to fill the section, so a 2-bar riff in an 8-bar section plays four times; write a clip as long as the section when it should develop. Notes start inside the clip (0 <= start < bars * 3840).

- `placed` is what the other sections already play (clips by id, and which clip each track plays in each section). Keep the song coherent: reuse motifs and the harmony, vary them where the map calls for it. Sections with the same name usually share material.
- Write for each device's profile: stay in its note range, never have more notes sounding at once than it has voices (a 1-voice device plays one note at a time - notes must not overlap), suit its role.
- With `scaleLock`, use only notes of the key and scale.
- Use dynamics: vary velocity with intent (accents, ghost notes), not all 100.
- Give a one-sentence comment on the section as written."#;

fn tracks_info(p: &Project, profiles: &Profiles) -> Vec<Value> {
    p.meta
        .tracks
        .iter()
        .map(|t| {
            let role = profile::get(profiles, &t.device).map(|d| d.role.clone()).unwrap_or_default();
            json!({"id": t.id, "name": t.name, "device": t.device, "deviceRole": role})
        })
        .collect()
}

pub fn plan_text(p: &Project, profiles: &Profiles, req: &PlanRequest) -> String {
    let ctx = json!({
        "task": "plan",
        "song": {"bpm": p.meta.bpm, "key": p.meta.key, "scale": p.meta.scale},
        "tracks": tracks_info(p, profiles),
        "targetBars": req.bars.map(|b| b.clamp(4, MAX_SONG_BARS)),
        "currentMap": req.current.as_ref().or(p.meta.song_plan.as_ref()),
    });
    let prompt = if req.prompt.trim().is_empty() { "(no extra instructions)" } else { req.prompt.trim() };
    format!("{}\n\nRequest: {prompt}", serde_json::to_string(&ctx).expect("context serializes"))
}

fn compact(notes: &[Note]) -> Vec<[u32; 4]> {
    notes.iter().filter(|n| !n.muted).take(CONTEXT_NOTE_CAP).map(|n| [n.pitch as u32, n.start, n.length, n.velocity as u32]).collect()
}

/// The clip a track plays at the start of `[a, b)`, if any.
fn clip_in(p: &Project, track: &str, a: u32, b: u32) -> Option<String> {
    p.meta.placements.iter().find(|x| x.track == track && x.start < b && x.start + x.length > a).map(|x| x.clip.clone())
}

/// Tracks a fill writes: in the section's roles, not silent, still in the project.
pub fn playing<'a>(p: &Project, section: &'a Section) -> Vec<&'a Role> {
    section.roles.iter().filter(|r| !r.silent() && p.meta.tracks.iter().any(|t| t.id == r.track)).collect()
}

pub fn fill_text(p: &Project, req: &FillRequest) -> Result<String, String> {
    let plan = p.meta.song_plan.as_ref().ok_or("approve a song map first")?;
    let section = plan.sections.get(req.section).ok_or("no such section")?;
    let ranges = plan.ranges();
    let write: Vec<Value> = playing(p, section)
        .iter()
        .map(|r| {
            let t = p.meta.tracks.iter().find(|t| t.id == r.track).unwrap();
            json!({"track": t.id, "device": t.device, "role": r.role})
        })
        .collect();
    if write.is_empty() {
        return Err(format!("no track plays in {}; give one a role in the song map", section.name));
    }
    // What the other sections play, nearest first, so the cap keeps the most useful.
    let mut order: Vec<usize> = (0..plan.sections.len()).filter(|&j| j != req.section).collect();
    order.sort_by_key(|&j| (plan.sections[j].name != section.name, j.abs_diff(req.section)));
    let mut clips = serde_json::Map::new();
    let mut placed = vec![];
    for j in order {
        let (a, b) = ranges[j];
        let mut uses = serde_json::Map::new();
        for t in &p.meta.tracks {
            let Some(id) = clip_in(p, &t.id, a, b) else { continue };
            if !clips.contains_key(&id) {
                if clips.len() >= CONTEXT_CLIP_CAP {
                    continue;
                }
                let Some(c) = p.clips.get(&id) else { continue };
                clips.insert(id.clone(), json!({"device": c.device, "bars": c.length_ticks as f64 / BAR as f64, "notes": compact(&c.notes)}));
            }
            uses.insert(t.id.clone(), json!(id));
        }
        if !uses.is_empty() {
            placed.push(json!({"section": j, "name": plan.sections[j].name, "tracks": uses}));
        }
    }
    let map: Vec<Value> = plan
        .sections
        .iter()
        .zip(&ranges)
        .enumerate()
        .map(|(i, (s, (a, _)))| json!({"index": i, "name": s.name, "startBar": a / BAR + 1, "bars": s.bars, "description": s.description, "roles": s.roles}))
        .collect();
    let ctx = json!({
        "task": "fill",
        "song": {"bpm": p.meta.bpm, "key": p.meta.key, "scale": p.meta.scale},
        "map": map,
        "section": req.section,
        "sectionBars": section.bars,
        "write": write,
        "scaleLock": req.scale_lock,
        "noteFormat": "[pitch, start, length, velocity]",
        "placed": {"clips": clips, "sections": placed},
    });
    let prompt = if req.prompt.trim().is_empty() { "(no extra instructions)" } else { req.prompt.trim() };
    Ok(format!("{}\n\nRequest: {prompt}", serde_json::to_string(&ctx).expect("context serializes")))
}

pub fn plan_schema() -> Value {
    let role = json!({
        "type": "object",
        "properties": {"track": {"type": "string"}, "role": {"type": "string"}},
        "required": ["track", "role"],
        "additionalProperties": false,
    });
    json!({
        "type": "object",
        "properties": {
            "comment": {"type": "string"},
            "sections": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "name": {"type": "string"},
                    "bars": {"type": "integer"},
                    "description": {"type": "string"},
                    "roles": {"type": "array", "items": role},
                },
                "required": ["name", "bars", "description", "roles"],
                "additionalProperties": false,
            }},
        },
        "required": ["comment", "sections"],
        "additionalProperties": false,
    })
}

pub fn fill_schema() -> Value {
    let note = json!({
        "type": "object",
        "properties": {
            "pitch": {"type": "integer"},
            "start": {"type": "integer"},
            "length": {"type": "integer"},
            "velocity": {"type": "integer"},
        },
        "required": ["pitch", "start", "length", "velocity"],
        "additionalProperties": false,
    });
    json!({
        "type": "object",
        "properties": {
            "comment": {"type": "string"},
            "parts": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "track": {"type": "string"},
                    "bars": {"type": "integer"},
                    "notes": {"type": "array", "items": note},
                },
                "required": ["track", "bars", "notes"],
                "additionalProperties": false,
            }},
        },
        "required": ["comment", "parts"],
        "additionalProperties": false,
    })
}

// ---- plan ----

#[derive(Debug, Clone, Deserialize)]
pub struct RawPlan {
    #[serde(default)]
    pub comment: String,
    pub sections: Vec<Section>,
}

fn trim(s: &str, n: usize) -> String {
    s.trim().chars().take(n).collect()
}

/// Clean up a map from the model or a client: names and lengths in range,
/// roles only for existing tracks (once each), at most 1024 bars in all.
pub fn sanitize_plan(p: &Project, sections: Vec<Section>, max_bars: u32) -> Result<SongPlan, String> {
    let mut out = vec![];
    let mut total = 0;
    for (i, s) in sections.into_iter().take(engine::MAX_SECTIONS).enumerate() {
        let bars = s.bars.clamp(1, max_bars);
        if total + bars > 1024 {
            break;
        }
        total += bars;
        let mut seen = BTreeSet::new();
        let roles = s
            .roles
            .into_iter()
            .filter(|r| p.meta.tracks.iter().any(|t| t.id == r.track) && seen.insert(r.track.clone()))
            .map(|r| Role { track: r.track, role: trim(&r.role, 120) })
            .collect();
        let name = trim(&s.name, 64);
        out.push(Section {
            name: if name.is_empty() { format!("Section {}", i + 1) } else { name },
            bars,
            description: trim(&s.description, 300),
            roles,
        });
    }
    if out.is_empty() {
        return Err("the song map has no sections".into());
    }
    Ok(SongPlan { sections: out })
}

/// Approving: store the map and make its sections the timeline markers.
pub fn approve_commands(p: &Project, plan: &SongPlan) -> Vec<Command> {
    let mut cmds = vec![Command::SetSongPlan { plan: Some(plan.clone()) }];
    cmds.extend(p.meta.markers.iter().map(|m| Command::DeleteMarker { id: m.id }));
    cmds.extend(
        plan.sections
            .iter()
            .zip(plan.ranges())
            .map(|(s, (a, _))| Command::AddMarker { marker: crate::model::Marker { id: 0, tick: a, name: s.name.clone() } }),
    );
    cmds
}

// ---- fill ----

#[derive(Debug, Clone, Deserialize)]
pub struct RawPart {
    pub track: String,
    pub bars: i64,
    pub notes: Vec<RawNote>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawFill {
    #[serde(default)]
    pub comment: String,
    pub parts: Vec<RawPart>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub track: String,
    /// The clip id it will get when kept.
    pub clip: String,
    pub length_ticks: u32,
    pub notes: Vec<Note>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionCandidate {
    pub section: usize,
    pub name: String,
    pub comment: String,
    pub parts: Vec<Part>,
    /// The map it was written for; keeping fails if the map changed since.
    #[serde(skip)]
    pub plan: SongPlan,
}

/// Lowercase a-z, 0-9 and '-', for clip ids.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').chars().take(30).collect::<String>().trim_matches('-').to_string()
}

fn unique_id(taken: &BTreeSet<String>, base: &str) -> String {
    let base = if valid_id(base) { base.to_string() } else { "part".to_string() };
    if !taken.contains(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|id| !taken.contains(id)).unwrap()
}

/// Temporary ids for generated notes (fitting needs ids), far above real ones.
const GEN_ID: u64 = 1 << 48;

/// Turn the model's parts into clips for the section: only playing tracks,
/// one part each, notes inside the clip, in scale if locked, fitted to the device.
pub fn shape_fill(p: &Project, profiles: &Profiles, req: &FillRequest, raw: &RawFill) -> Result<SectionCandidate, String> {
    let plan = p.meta.song_plan.as_ref().ok_or("approve a song map first")?;
    let section = plan.sections.get(req.section).ok_or("no such section")?;
    let allowed: Vec<String> = playing(p, section).iter().map(|r| r.track.clone()).collect();
    let mut taken: BTreeSet<String> = p.clips.keys().cloned().collect();
    let mut parts: Vec<Part> = vec![];
    for rp in &raw.parts {
        if !allowed.contains(&rp.track) || parts.iter().any(|x| x.track == rp.track) {
            continue;
        }
        let t = p.meta.tracks.iter().find(|t| t.id == rp.track).unwrap();
        let device = profile::get(profiles, &t.device).ok_or("no device profiles")?;
        let len = rp.bars.clamp(1, section.bars as i64) as u32 * BAR;
        let mut notes: Vec<Note> = rp
            .notes
            .iter()
            .filter(|r| (0..=127).contains(&r.pitch) && r.start >= 0 && r.start < len as i64)
            .map(|r| Note {
                id: 0,
                pitch: r.pitch as u8,
                start: r.start as u32,
                length: r.length.clamp(1, len as i64) as u32,
                velocity: r.velocity.clamp(1, 127) as u8,
                muted: false, chance: 100,
            })
            .collect();
        if req.scale_lock {
            for n in &mut notes {
                n.pitch = music::snap_to_scale(n.pitch, &p.meta.key, &p.meta.scale);
            }
        }
        notes.sort_by_key(|n| (n.start, n.pitch));
        let mut seen = BTreeSet::new();
        notes.retain(|n| seen.insert((n.start, n.pitch)));
        for (i, n) in notes.iter_mut().enumerate() {
            n.id = GEN_ID + i as u64;
        }
        let fit = profile::fit_notes(&notes, device);
        notes.retain(|n| !fit.dropped.contains(&n.id));
        for c in fit.changed {
            if let Some(slot) = notes.iter_mut().find(|n| n.id == c.id) {
                *slot = c;
            }
        }
        notes.sort_by_key(|n| (n.start, n.pitch, n.id));
        let clip = unique_id(&taken, &format!("{}-{}", slug(&section.name), slug(&t.id)));
        taken.insert(clip.clone());
        parts.push(Part { track: t.id.clone(), clip, length_ticks: len, notes });
    }
    if parts.is_empty() {
        return Err("the model wrote no parts for the playing tracks".into());
    }
    // Keep the track order of the project.
    parts.sort_by_key(|x| p.meta.tracks.iter().position(|t| t.id == x.track));
    Ok(SectionCandidate {
        section: req.section,
        name: section.name.clone(),
        comment: trim(&raw.comment, 300),
        parts,
        plan: plan.clone(),
    })
}

/// Keeping a section: new clips placed over the section on their tracks.
/// Tracks the section names (playing or resting) are cleared over the section
/// first: placements that start before it are cut at its start, ones that
/// start inside it are removed. Track's current clips stay as they were.
pub fn fill_commands(p: &Project, cand: &SectionCandidate) -> Result<Vec<Command>, String> {
    let plan = p.meta.song_plan.as_ref().ok_or("the song map was removed")?;
    if *plan != cand.plan {
        return Err("the song map changed since this section was written; fill it again".into());
    }
    let section = &plan.sections[cand.section];
    let (a, b) = plan.ranges()[cand.section];
    let has_track = |id: &str| p.meta.tracks.iter().any(|t| t.id == id);
    let parts: Vec<&Part> = cand.parts.iter().filter(|x| has_track(&x.track)).collect();
    if parts.is_empty() {
        return Err("the tracks of this section were removed".into());
    }
    let mut clear: BTreeSet<&str> = section.roles.iter().map(|r| r.track.as_str()).filter(|t| has_track(t)).collect();
    clear.extend(parts.iter().map(|x| x.track.as_str()));
    let mut cmds = vec![];
    let mut cut = vec![];
    let mut gone = vec![];
    for x in &p.meta.placements {
        if !clear.contains(x.track.as_str()) || x.start >= b || x.start + x.length <= a {
            continue;
        }
        if x.start < a {
            cut.push(Placement { length: a - x.start, ..x.clone() });
        } else {
            gone.push(x.id);
        }
    }
    if !cut.is_empty() {
        cmds.push(Command::UpdatePlacements { placements: cut });
    }
    if !gone.is_empty() {
        cmds.push(Command::DeletePlacements { ids: gone });
    }
    let mut taken: BTreeSet<String> = p.clips.keys().cloned().collect();
    let mut placements = vec![];
    for x in &parts {
        // Ids are picked again in case clips were made since the candidate.
        let clip = unique_id(&taken, &x.clip);
        taken.insert(clip.clone());
        cmds.push(Command::NewClip { clip: clip.clone(), track: x.track.clone(), copy_from: None, length_ticks: Some(x.length_ticks) });
        if !x.notes.is_empty() {
            cmds.push(Command::AddNotes { clip: clip.clone(), notes: x.notes.iter().map(|n| Note { id: 0, ..n.clone() }).collect() });
        }
        placements.push(Placement { id: 0, track: x.track.clone(), clip, start: a, length: b - a });
    }
    cmds.push(Command::AddPlacements { placements });
    // NewClip makes the clip current; put each track's current clip back.
    for t in &p.meta.tracks {
        if parts.iter().any(|x| x.track == t.id) {
            cmds.push(Command::SelectClip { track: t.id.clone(), clip: t.clip.clone() });
        }
    }
    Ok(cmds)
}

/// The project as it would be after keeping `cand`, for auditioning.
pub fn preview(p: &Project, profiles: &Profiles, cand: &SectionCandidate) -> Result<Project, String> {
    let mut q = p.clone();
    engine::apply_to(&mut q, profiles, Command::Batch { cmds: fill_commands(p, cand)? })?;
    Ok(q)
}

/// Section `[start, end)` in ticks, if the map has it.
pub fn range(p: &Project, section: usize) -> Option<(u32, u32)> {
    p.meta.song_plan.as_ref()?.ranges().get(section).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use crate::model::Track;

    fn raw(pitch: i64, start: i64, length: i64) -> RawNote {
        RawNote { pitch, start, length, velocity: 90 }
    }
    fn role(track: &str, role: &str) -> Role {
        Role { track: track.into(), role: role.into() }
    }
    fn section(name: &str, bars: u32, roles: Vec<Role>) -> Section {
        Section { name: name.into(), bars, description: String::new(), roles }
    }
    fn project() -> Project {
        let mut p = Project::new("t");
        p.meta.key = "C".into();
        p.meta.scale = "major".into();
        let mut bass: Track = p.meta.tracks[0].clone();
        bass.id = "bass".into();
        bass.name = "Bass".into();
        bass.device = "nts1mk2".into();
        bass.clip = "bass-a".into();
        let mut c = p.clips["clip-1"].clone();
        c.clip = "bass-a".into();
        c.device = "nts1mk2".into();
        p.clips.insert("bass-a".into(), c);
        p.meta.tracks.push(bass);
        p
    }

    #[test]
    fn sanitize_cleans_names_lengths_and_roles() {
        let p = project();
        let plan = sanitize_plan(
            &p,
            vec![
                section("  ", 0, vec![role("bass", "root notes"), role("bass", "again"), role("ghost", "x")]),
                section("Verse", 500, vec![]),
            ],
            MAX_PLAN_BARS,
        )
        .unwrap();
        assert_eq!(plan.sections[0].name, "Section 1");
        assert_eq!(plan.sections[0].bars, 1);
        assert_eq!(plan.sections[0].roles, vec![role("bass", "root notes")]);
        assert_eq!(plan.sections[1].bars, MAX_PLAN_BARS);
        assert_eq!(plan.ranges(), vec![(0, BAR), (BAR, BAR * 65)]);
        assert!(sanitize_plan(&p, vec![], MAX_PLAN_BARS).is_err());
        assert!(role("x", " Rest ").silent() && role("x", "").silent() && !role("x", "pad").silent());
    }

    #[test]
    fn approve_replaces_markers_in_one_undo_step() {
        let mut e = Engine::new(project());
        e.apply(Command::AddMarker { marker: crate::model::Marker { id: 0, tick: 0, name: "old".into() } }).unwrap();
        let plan = SongPlan { sections: vec![section("Intro", 4, vec![]), section("Drop", 8, vec![])] };
        let cmds = approve_commands(&e.project, &plan);
        e.apply(Command::Batch { cmds }).unwrap();
        let m: Vec<_> = e.project.meta.markers.iter().map(|m| (m.tick, m.name.as_str())).collect();
        assert_eq!(m, vec![(0, "Intro"), (BAR * 4, "Drop")]);
        assert_eq!(e.project.meta.song_plan.as_ref(), Some(&plan));
        e.apply(Command::Undo).unwrap();
        assert_eq!(e.project.meta.markers[0].name, "old");
        assert!(e.project.meta.song_plan.is_none());
    }

    fn planned() -> Project {
        let mut p = project();
        p.meta.song_plan = Some(SongPlan {
            sections: vec![
                section("Intro", 4, vec![role("track-1", "pad"), role("bass", "rest")]),
                section("Verse", 8, vec![role("track-1", "chords"), role("bass", "8th bass")]),
            ],
        });
        p
    }

    #[test]
    fn fill_context_lists_playing_tracks_and_placed_material() {
        let p = planned();
        let prof = profile::builtin();
        let text = fill_text(&p, &FillRequest { section: 0, prompt: "".into(), scale_lock: true }).unwrap();
        assert!(text.contains(r#""write":[{"device":"generic","role":"pad","track":"track-1"}]"#), "{text}");
        // clip-1 is placed over bars 1-4 (the intro); the verse sees it.
        let text = fill_text(&p, &FillRequest { section: 1, prompt: "".into(), scale_lock: true }).unwrap();
        assert!(text.contains(r#""tracks":{"track-1":"clip-1"}"#), "{text}");
        assert!(text.contains(r#""startBar":5"#));
    }

    #[test]
    fn shape_fill_fits_each_part() {
        let p = planned();
        let prof = profile::builtin();
        let req = FillRequest { section: 1, prompt: "".into(), scale_lock: true };
        let out = RawFill {
            comment: "ok".into(),
            parts: vec![
                // A chord on the mono bass keeps one note; C# snaps into C major.
                RawPart { track: "bass".into(), bars: 2, notes: vec![raw(37, 0, 480), raw(40, 0, 480), raw(36, 99_999, 10)] },
                RawPart { track: "bass".into(), bars: 1, notes: vec![] },
                RawPart { track: "ghost".into(), bars: 1, notes: vec![raw(60, 0, 10)] },
                RawPart { track: "track-1".into(), bars: 99, notes: vec![raw(60, 0, 960)] },
            ],
        };
        let c = shape_fill(&p, &prof, &req, &out).unwrap();
        assert_eq!(c.parts.iter().map(|x| (x.track.as_str(), x.clip.as_str(), x.length_ticks)).collect::<Vec<_>>(), vec![
            ("track-1", "verse-track-1", BAR * 8),
            ("bass", "verse-bass", BAR * 2)
        ]);
        assert_eq!(c.parts[1].notes.len(), 1);
        assert!([36, 40].contains(&c.parts[1].notes[0].pitch));
        // Resting tracks get no part.
        let req = FillRequest { section: 0, ..req };
        let only_bass = RawFill { comment: "".into(), parts: vec![RawPart { track: "bass".into(), bars: 1, notes: vec![] }] };
        assert!(shape_fill(&p, &prof, &req, &only_bass).is_err());
    }

    #[test]
    fn keeping_a_section_places_clips_in_one_undo_step() {
        let mut p = planned();
        // A placement that runs from the intro into the verse.
        p.meta.placements[0].length = BAR * 6;
        let prof = profile::builtin();
        let req = FillRequest { section: 1, prompt: "".into(), scale_lock: false };
        let out = RawFill {
            comment: "".into(),
            parts: vec![
                RawPart { track: "track-1".into(), bars: 4, notes: vec![raw(60, 0, 960)] },
                RawPart { track: "bass".into(), bars: 1, notes: vec![raw(36, 0, 240)] },
            ],
        };
        let cand = shape_fill(&p, &prof, &req, &out).unwrap();
        let before = p.clone();
        let preview = preview(&p, &prof, &cand).unwrap();
        let mut e = Engine::new(p);
        e.apply(Command::Batch { cmds: fill_commands(&e.project, &cand).unwrap() }).unwrap();
        assert_eq!(e.project, Project { ..preview.clone() }, "preview matches keeping");
        let pl: Vec<_> = e.project.meta.placements.iter().map(|x| (x.track.as_str(), x.clip.as_str(), x.start / BAR, x.length / BAR)).collect();
        assert_eq!(pl, vec![("track-1", "clip-1", 0, 4), ("track-1", "verse-track-1", 4, 8), ("bass", "verse-bass", 4, 8)]);
        assert_eq!(e.project.clips["verse-bass"].notes[0].pitch, 36);
        assert_eq!(e.project.meta.tracks[1].clip, "bass-a", "current clips stay");
        e.apply(Command::Undo).unwrap();
        assert_eq!(e.project.meta.placements, before.meta.placements);
        assert!(!e.project.clips.contains_key("verse-bass"));

        // A changed map refuses the stale candidate.
        let mut q = before.clone();
        q.meta.song_plan.as_mut().unwrap().sections[0].bars = 2;
        assert!(fill_commands(&q, &cand).unwrap_err().contains("changed"));
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Verse 1 (big!)"), "verse-1-big");
        assert_eq!(unique_id(&["a-b".to_string()].into(), "a-b"), "a-b-2");
        assert_eq!(unique_id(&BTreeSet::new(), ""), "part");
    }
}
