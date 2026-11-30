//! Project data model. Times are ticks at [`PPQ`].

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PPQ: u32 = 960;
pub const PROJECT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    #[serde(default)]
    pub id: u64,
    pub pitch: u8,
    pub start: u32,
    pub length: u32,
    pub velocity: u8,
    /// Muted notes stay in the clip but do not play.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// Percent chance (1-100) the note plays each time the clip comes round.
    #[serde(default = "always", skip_serializing_if = "is_always")]
    pub chance: u8,
}

fn always() -> u8 {
    100
}
fn is_always(c: &u8) -> bool {
    *c >= 100
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CcEvent {
    pub cc: u8,
    pub tick: u32,
    pub value: u8,
}

/// The clip contract from the PRD. One file per clip in `clips/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Clip {
    pub clip: String,
    pub device: String,
    pub length_ticks: u32,
    pub key: String,
    pub scale: String,
    pub bpm: f64,
    #[serde(default)]
    pub notes: Vec<Note>,
    #[serde(default)]
    pub cc: Vec<CcEvent>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub id: String,
    pub name: String,
    /// Device profile id (see `profile.rs`).
    pub device: String,
    /// Substring match against MIDI output port names. Empty = not routed.
    #[serde(default)]
    pub port: String,
    /// MIDI channel 1-16.
    pub channel: u8,
    /// The track's current clip: what pattern mode loops, the piano roll
    /// edits and new playlist placements use.
    pub clip: String,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub solo: bool,
    /// MPC-style swing on 16ths: 50 is straight, 66 is a triplet feel, max 75.
    #[serde(default = "straight")]
    pub swing: u8,
    /// Patch (DX7 voice) sent to this track's device; FM tracks only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
}

fn straight() -> u8 {
    50
}

/// A synth voice stored with the project, one file per patch in `patches/`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Patch {
    pub id: String,
    pub voice: crate::dx7::Voice,
}

/// A clip placed on a track's playlist lane. The clip loops to fill `length`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    #[serde(default)]
    pub id: u64,
    pub track: String,
    pub clip: String,
    pub start: u32,
    pub length: u32,
}

/// A named position on the timeline (song sections).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Marker {
    #[serde(default)]
    pub id: u64,
    pub tick: u32,
    pub name: String,
}

/// One part of the song map: a named stretch of bars and what each track does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Section {
    pub name: String,
    pub bars: u32,
    #[serde(default)]
    pub description: String,
    /// What each track plays here. Tracks left out are not touched by a fill;
    /// a silent role ("rest") clears the track for the section.
    #[serde(default)]
    pub roles: Vec<Role>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Role {
    pub track: String,
    pub role: String,
}

impl Role {
    pub fn silent(&self) -> bool {
        let r = self.role.trim().to_ascii_lowercase();
        r.is_empty() || ["rest", "silent", "tacet", "none", "off", "-"].contains(&r.as_str())
    }
}

/// The approved song map. Sections run back to back from tick 0.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SongPlan {
    pub sections: Vec<Section>,
}

impl SongPlan {
    /// `[start, end)` in ticks of each section.
    pub fn ranges(&self) -> Vec<(u32, u32)> {
        let mut t = 0;
        self.sections
            .iter()
            .map(|s| {
                let a = t;
                t += s.bars * PPQ * 4;
                (a, t)
            })
            .collect()
    }
}

/// Longest song: 1024 bars.
pub const MAX_SONG_TICKS: u32 = PPQ * 4 * 1024;

pub const SWING_MIN: u8 = 50;
pub const SWING_MAX: u8 = 75;

/// Everything in `project.json` (clips live in their own files).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMeta {
    pub version: u32,
    pub name: String,
    pub bpm: f64,
    pub ppq: u32,
    pub key: String,
    pub scale: String,
    pub tracks: Vec<Track>,
    /// Ports that receive MIDI clock while playing.
    #[serde(default)]
    pub clock_out: Vec<String>,
    /// Input port pattern for the note keyboard (SMK-37). Empty = none.
    #[serde(default)]
    pub input: String,
    pub next_note_id: u64,
    /// The song: clips placed on track lanes.
    #[serde(default)]
    pub placements: Vec<Placement>,
    #[serde(default)]
    pub markers: Vec<Marker>,
    /// Song-mode loop `[start, end)` in ticks; none loops the whole song.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_region: Option<[u32; 2]>,
    /// Ids for placements and markers.
    #[serde(default = "one")]
    pub next_item_id: u64,
    /// The song map from song AI, once approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub song_plan: Option<SongPlan>,
}

fn one() -> u64 {
    1
}

impl ProjectMeta {
    /// End of the last placement, rounded up to a bar (at least one bar).
    pub fn song_end(&self) -> u32 {
        let bar = PPQ * 4;
        let end = self.placements.iter().map(|p| p.start + p.length).max().unwrap_or(0);
        end.div_ceil(bar).max(1) * bar
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    #[serde(flatten)]
    pub meta: ProjectMeta,
    pub clips: BTreeMap<String, Clip>,
    /// Kept in `patches/<id>.json` (with a `.syx` copy).
    #[serde(default)]
    pub patches: BTreeMap<String, Patch>,
}

impl Project {
    pub fn new(name: &str) -> Self {
        let clip = Clip {
            clip: "clip-1".into(),
            device: "generic".into(),
            length_ticks: PPQ * 16,
            key: "C".into(),
            scale: "minor".into(),
            bpm: 120.0,
            notes: vec![],
            cc: vec![],
        };
        let mut clips = BTreeMap::new();
        clips.insert(clip.clip.clone(), clip);
        Project {
            meta: ProjectMeta {
                version: PROJECT_VERSION,
                name: name.into(),
                bpm: 120.0,
                ppq: PPQ,
                key: "C".into(),
                scale: "minor".into(),
                tracks: vec![Track {
                    id: "track-1".into(),
                    name: "Track 1".into(),
                    device: "generic".into(),
                    port: String::new(),
                    channel: 1,
                    clip: "clip-1".into(),
                    mute: false,
                    solo: false,
                    swing: SWING_MIN,
                    patch: None,
                }],
                clock_out: vec![],
                input: String::new(),
                next_note_id: 1,
                placements: vec![Placement {
                    id: 1,
                    track: "track-1".into(),
                    clip: "clip-1".into(),
                    start: 0,
                    length: PPQ * 16,
                }],
                markers: vec![],
                loop_region: None,
                next_item_id: 2,
                song_plan: None,
            },
            clips,
            patches: BTreeMap::new(),
        }
    }
}

/// Ids end up as file names, so keep them boring.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

pub fn validate_cc(e: &CcEvent, clip_len: u32) -> Result<(), String> {
    if e.cc >= 120 {
        return Err(format!("CC {} is a channel mode message", e.cc));
    }
    if e.value > 127 {
        return Err(format!("CC value {} out of range", e.value));
    }
    if e.tick >= clip_len {
        return Err(format!("CC tick {} beyond clip length {clip_len}", e.tick));
    }
    Ok(())
}

pub fn validate_note(n: &Note, clip_len: u32) -> Result<(), String> {
    if n.pitch > 127 {
        return Err(format!("pitch {} out of range", n.pitch));
    }
    if n.velocity == 0 || n.velocity > 127 {
        return Err(format!("velocity {} out of range 1-127", n.velocity));
    }
    if n.length == 0 {
        return Err("note length must be > 0".into());
    }
    if n.chance == 0 || n.chance > 100 {
        return Err(format!("chance {} out of range 1-100", n.chance));
    }
    if n.start >= clip_len {
        return Err(format!("note start {} beyond clip length {}", n.start, clip_len));
    }
    Ok(())
}
