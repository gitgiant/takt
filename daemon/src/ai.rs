//! AI clip writing. The model never writes MIDI bytes: it returns notes in
//! the clip contract as JSON-schema structured output, and the daemon
//! sanitizes them, applies the locks, and fits them to the device profile
//! before a client ever sees them. Candidates are shown as ghost notes; keeping
//! one is a single undo step.
//!
//! The provider sits behind [`Provider`] so tests (and future providers) do
//! not need the network. See `claude.rs` for the Claude API implementation.

use crate::model::{Clip, Note, PPQ, Project};
use crate::music;
use crate::profile::{self, DeviceProfile, Profiles};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;

pub const BAR: u32 = PPQ * 4;
/// Conversations longer than this start fresh instead of growing forever.
pub const MAX_TURNS: usize = 12;
const OTHER_TRACK_NOTE_CAP: usize = 512;

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;
pub type Progress = Box<dyn Fn(usize) + Send + Sync>;

pub trait Provider: Send + Sync {
    /// Send a Messages API request body and return the final message JSON.
    /// `progress` gets the number of output characters received so far.
    fn send(&self, body: Value, progress: Progress) -> BoxFut<Result<Value, String>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    /// Write from the prompt (replaces the editable notes).
    Generate,
    Vary,
    Harmonize,
    Continue,
    FillGaps,
    Simplify,
    /// Counter-melody or bassline for another track's device.
    Counter,
    /// Re-voice for the device's voice limit.
    Revoice,
}

impl Action {
    /// Additive actions keep every existing note and only add.
    pub fn additive(self) -> bool {
        matches!(self, Action::Harmonize | Action::Continue | Action::FillGaps)
    }

    fn instructions(self) -> &'static str {
        match self {
            Action::Generate => "Write new notes for the editable region from the prompt. Return the complete replacement for the editable notes.",
            Action::Vary => "Write variations of the editable notes. `amount` (0-1) is how far to move from the original: 0.1 is a light touch (a few notes changed), 1 is a free reinterpretation that keeps only the character. Return the complete replacement for the editable notes.",
            Action::Harmonize => "Add harmony to the editable notes (thirds, sixths, chord tones under or over the line), in key. Return only the added notes.",
            Action::Continue => "Continue the musical idea after the last existing note, to the end of the clip. Return only the added notes, all starting after the last existing note.",
            Action::FillGaps => "Fill the empty stretches of the clip in the style of the existing notes, without overlapping existing notes. Return only the added notes.",
            Action::Simplify => "Simplify the editable notes: fewer notes, clearer rhythm, keep the hook. Return the complete replacement for the editable notes.",
            Action::Counter => "Write a part for the target device that works against `source` (a counter-melody, or a bassline if the device's role suggests bass). Return the complete replacement for the editable notes of the target clip.",
            Action::Revoice => "Re-voice the editable notes so no more notes sound at once than the target device has voices, keeping the harmony and the top line. Return the complete replacement for the editable notes.",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Locks {
    /// Every note must be in the clip's key and scale.
    pub scale: bool,
    /// Keep the rhythm; only pitches may change.
    pub rhythm: bool,
    /// Keep the pitches (in order); only the rhythm may change.
    pub pitch: bool,
    /// 1-based bar numbers that must not change.
    pub bars: Vec<u32>,
    /// Note ids that must not change.
    pub notes: Vec<u64>,
}

fn half() -> f32 {
    0.5
}
fn three() -> u8 {
    3
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiRequest {
    /// The clip being edited (the source for `counter`).
    pub clip: String,
    pub action: Action,
    #[serde(default)]
    pub prompt: String,
    #[serde(default = "half")]
    pub amount: f32,
    /// Note ids to work on; empty means the whole clip.
    #[serde(default)]
    pub selection: Vec<u64>,
    /// For `counter`: the track whose clip receives the new part.
    #[serde(default)]
    pub target_track: Option<String>,
    #[serde(default)]
    pub locks: Locks,
    /// Number of candidates, 1-4.
    #[serde(default = "three")]
    pub count: u8,
    /// Continue this clip's conversation instead of starting a new one.
    #[serde(default)]
    pub follow_up: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// From-scratch writing (and later, song planning).
    pub model: String,
    /// Variations and other edits of existing notes.
    pub fast_model: String,
}

impl Default for Config {
    fn default() -> Self {
        Config { model: "claude-opus-5-5".into(), fast_model: "claude-haiku-5-5".into() }
    }
}

/// A turn resolved against the project: what may change and how to ask.
#[derive(Debug, Clone)]
pub struct Plan {
    pub req: AiRequest,
    pub target_clip: String,
    pub device: DeviceProfile,
    /// Ids of target notes the model may replace (empty for additive actions).
    pub scope: Vec<u64>,
    pub model: String,
    pub effort: &'static str,
    /// The user turn: context JSON followed by the prompt.
    pub user_text: String,
}

fn bar_of(tick: u32) -> u32 {
    tick / BAR + 1
}

fn compact(notes: &[Note]) -> Vec<[u32; 4]> {
    notes
        .iter()
        .filter(|n| !n.muted)
        .map(|n| [n.pitch as u32, n.start, n.length, n.velocity as u32])
        .collect()
}

pub fn plan(p: &Project, profiles: &Profiles, cfg: &Config, mut req: AiRequest) -> Result<Plan, String> {
    req.count = req.count.clamp(1, 4);
    req.amount = req.amount.clamp(0.0, 1.0);
    let source = p.clips.get(&req.clip).ok_or_else(|| format!("no clip '{}'", req.clip))?;
    let target_clip = if req.action == Action::Counter {
        let id = req.target_track.as_deref().ok_or("counter needs a target track")?;
        let t = p.meta.tracks.iter().find(|t| t.id == id).ok_or_else(|| format!("no track '{id}'"))?;
        if t.clip == req.clip {
            return Err("pick a different track for the counter part".into());
        }
        t.clip.clone()
    } else {
        req.clip.clone()
    };
    let target = p.clips.get(&target_clip).ok_or_else(|| format!("no clip '{target_clip}'"))?;
    let device = profile::get(profiles, &target.device).ok_or("no device profiles")?.clone();
    let l = &req.locks;
    if l.rhythm && l.pitch {
        return Err("rhythm lock and pitch lock together leave nothing to change".into());
    }
    if (l.rhythm || l.pitch) && req.action.additive() {
        return Err("rhythm and pitch locks apply to actions that rewrite notes, not ones that add".into());
    }
    let locked = |n: &Note| l.notes.contains(&n.id) || l.bars.contains(&bar_of(n.start));
    let scope: Vec<u64> = if req.action.additive() {
        vec![]
    } else if req.action != Action::Counter && !req.selection.is_empty() {
        target.notes.iter().filter(|n| req.selection.contains(&n.id) && !locked(n)).map(|n| n.id).collect()
    } else {
        target.notes.iter().filter(|n| !locked(n)).map(|n| n.id).collect()
    };
    if (l.rhythm || l.pitch) && scope.is_empty() {
        return Err("rhythm and pitch locks need existing notes to work from".into());
    }
    if req.action == Action::Generate && req.prompt.trim().is_empty() {
        return Err("describe what to write".into());
    }
    // Writing from scratch gets the larger model; edits of existing notes the fast one.
    let from_scratch = req.action == Action::Generate || (!req.action.additive() && target.notes.is_empty());
    let (model, effort) = if from_scratch { (cfg.model.clone(), "high") } else { (cfg.fast_model.clone(), "medium") };

    let (editable, fixed): (Vec<Note>, Vec<Note>) = target.notes.iter().cloned().partition(|n| scope.contains(&n.id));
    let others: Vec<Value> = p
        .meta
        .tracks
        .iter()
        .filter(|t| !t.mute && t.clip != target_clip && !(req.action == Action::Counter && t.clip == req.clip))
        .filter_map(|t| {
            let c = p.clips.get(&t.clip)?;
            let mut notes = compact(&c.notes);
            notes.truncate(OTHER_TRACK_NOTE_CAP);
            Some(json!({"track": t.name, "device": c.device, "lengthTicks": c.length_ticks, "notes": notes}))
        })
        .collect();
    let mut ctx = json!({
        "action": req.action,
        "instructions": req.action.instructions(),
        "amount": req.amount,
        "candidates": req.count,
        "clip": clip_info(target),
        "targetDevice": device.id,
        "noteFormat": "[pitch, start, length, velocity]",
        "editable": compact(&editable),
        "fixed": compact(&fixed),
        "otherTracks": others,
        "locks": {
            "scale": l.scale,
            "rhythm": l.rhythm,
            "pitch": l.pitch,
            "lockedBars": l.bars,
        },
    });
    if req.action == Action::Counter {
        ctx["source"] = json!({"clip": clip_info(source), "notes": compact(&source.notes)});
    }
    let prompt = if req.prompt.trim().is_empty() { "(no extra instructions)" } else { req.prompt.trim() };
    let user_text = format!("{}\n\nRequest: {prompt}", serde_json::to_string(&ctx).expect("context serializes"));
    Ok(Plan { req, target_clip, device, scope, model, effort, user_text })
}

fn clip_info(c: &Clip) -> Value {
    json!({
        "device": c.device,
        "lengthTicks": c.length_ticks,
        "bars": c.length_ticks as f64 / BAR as f64,
        "key": c.key,
        "scale": c.scale,
        "bpm": c.bpm,
    })
}

// ---- request ----

/// Fixed system prompt plus every device profile. It is the same for every
/// request (profiles are sorted by id), so it caches.
pub fn system_prompt(profiles: &Profiles) -> String {
    let devices: Vec<&DeviceProfile> = profiles.values().collect();
    format!(
        "{}\n\nDevice profiles (JSON):\n{}",
        SYSTEM,
        serde_json::to_string_pretty(&devices).expect("profiles serialize")
    )
}

const SYSTEM: &str = r#"You write MIDI note parts for Takt, a sequencer that plays external hardware synths in a loop. Each request gives you the clip being edited as JSON, then the musician's request in plain words.

Time is in ticks at 960 per quarter note: a 16th is 240, an 8th 480, a beat 960, a 4/4 bar 3840. Notes are [pitch, start, length, velocity] with MIDI pitch (60 = middle C), start in ticks from the clip start, length in ticks, velocity 1-127. The clip loops, so its end leads back into its start; write parts that loop well.

- `editable` notes are the ones you may change. `fixed` notes stay as they are; work with them. `otherTracks` play at the same time (each loops at its own length) - fit against them rhythmically and harmonically.
- Follow `instructions` for the action. When it says to return the complete replacement, the notes you return replace every editable note; when it says to return only added notes, they are added to what is there.
- Every note must start inside the clip (0 <= start < lengthTicks).
- Write for the target device's profile: stay within its note range, and never have more notes sounding at once than it has voices (a 1-voice device plays one note at a time - notes must not overlap). Suit the device's role.
- Locks: with `scale`, use only notes of the clip's key and scale. With `rhythm`, keep exactly the editable notes' starts and lengths, in order, and change only pitches. With `pitch`, keep the editable notes' pitches in the same order and change only the rhythm. Never place notes in `lockedBars` (1-based bar numbers).
- Return `candidates` distinct options, each with a short name and a one-sentence comment on what it does. Make them genuinely different from each other.
- Use dynamics: vary velocity with intent (accents, ghost notes), not all 100.
- If a follow-up asks for changes to an earlier candidate, start from that candidate and the current clip state given in the new request."#;

pub fn output_schema() -> Value {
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
            "candidates": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "comment": {"type": "string"},
                        "notes": {"type": "array", "items": note},
                    },
                    "required": ["name", "comment", "notes"],
                    "additionalProperties": false,
                },
            },
        },
        "required": ["candidates"],
        "additionalProperties": false,
    })
}

/// Models that accept server-side refusal fallbacks (`fallbacks: "default"`).
/// Haiku has no server-side fallback, so it gets none.
fn supports_fallbacks(model: &str) -> bool {
    ["claude-opus-5-5", "claude-opus-5", "claude-fable-5-2", "claude-fable-5-1", "claude-sonnet-5-5"].contains(&model)
}

pub fn request_body(model: &str, effort: &str, system: &str, messages: &[Value]) -> Value {
    request_with_schema(model, effort, system, messages, output_schema())
}

/// A streamed Messages API request with structured output in `schema`.
pub fn request_with_schema(model: &str, effort: &str, system: &str, messages: &[Value], schema: Value) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": 64000,
        "stream": true,
        "system": [{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}],
        "messages": messages,
        "output_config": {
            "effort": effort,
            "format": {"type": "json_schema", "schema": schema},
        },
    });
    if supports_fallbacks(model) {
        body["fallbacks"] = json!("default");
    }
    body
}

// ---- response ----

#[derive(Debug, Clone, Deserialize)]
pub struct RawNote {
    pub pitch: i64,
    pub start: i64,
    pub length: i64,
    pub velocity: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawCandidate {
    pub name: String,
    #[serde(default)]
    pub comment: String,
    pub notes: Vec<RawNote>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawOutput {
    pub candidates: Vec<RawCandidate>,
}

/// Pull the structured output out of a final message.
pub fn parse_output(msg: &Value) -> Result<RawOutput, String> {
    parse_json(msg)
}

/// Pull structured output of any shape out of a final message.
pub fn parse_json<T: serde::de::DeserializeOwned>(msg: &Value) -> Result<T, String> {
    let stop = msg["stop_reason"].as_str().unwrap_or("");
    if stop == "refusal" {
        let why = msg["stop_details"]["category"].as_str().map(|c| format!(" ({c})")).unwrap_or_default();
        return Err(format!("the model declined this request{why}"));
    }
    let content = msg["content"].as_array().cloned().unwrap_or_default();
    // After a mid-stream fallback, text before the last fallback block is the
    // declined model's partial output.
    let from = content.iter().rposition(|b| b["type"] == "fallback").map(|i| i + 1).unwrap_or(0);
    let text: String = content[from..].iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    match serde_json::from_str::<T>(text.trim()) {
        Ok(o) => Ok(o),
        Err(_) if stop == "max_tokens" => Err("the model ran out of output tokens; ask for less at once".into()),
        Err(e) => Err(format!("unreadable model output: {e}")),
    }
}

// ---- candidates ----

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub id: u32,
    pub name: String,
    pub comment: String,
    /// The proposed clip notes, as they would be after keeping.
    pub notes: Vec<Note>,
    /// Generated notes, after sanitizing and locks (applied again on keep).
    #[serde(skip)]
    pub generated: Vec<Note>,
    pub added: usize,
    pub removed: usize,
}

/// Temporary ids for generated notes, far above any real note id.
const GEN_ID: u64 = 1 << 48;

/// Sanitize generated notes and apply the locks.
pub fn shape_generated(raw: &[RawNote], plan: &Plan, target: &Clip) -> Vec<Note> {
    let len = target.length_ticks;
    let locks = &plan.req.locks;
    let mut out: Vec<Note> = raw
        .iter()
        .filter(|r| (0..=127).contains(&r.pitch) && r.start >= 0 && (r.start as u64) < len as u64)
        .map(|r| Note {
            id: 0,
            pitch: r.pitch as u8,
            start: r.start as u32,
            length: r.length.clamp(1, len as i64) as u32,
            velocity: r.velocity.clamp(1, 127) as u8,
            muted: false, chance: 100,
        })
        .filter(|n| !locks.bars.contains(&bar_of(n.start)))
        .collect();
    out.sort_by_key(|n| (n.start, n.pitch));
    let mut scope: Vec<Note> = target.notes.iter().filter(|n| plan.scope.contains(&n.id)).cloned().collect();
    scope.sort_by_key(|n| (n.start, n.pitch));
    if locks.rhythm {
        // Original timing, new pitches in order.
        out = scope
            .iter()
            .enumerate()
            .map(|(i, s)| Note { pitch: out.get(i).map(|g| g.pitch).unwrap_or(s.pitch), ..s.clone() })
            .collect();
    } else if locks.pitch && !scope.is_empty() {
        for (i, g) in out.iter_mut().enumerate() {
            g.pitch = scope[i % scope.len()].pitch;
        }
    }
    if locks.scale {
        for g in &mut out {
            g.pitch = music::snap_to_scale(g.pitch, &target.key, &target.scale);
        }
    }
    // Drop exact duplicates.
    let mut seen = BTreeSet::new();
    out.retain(|n| seen.insert((n.start, n.pitch)));
    for (i, n) in out.iter_mut().enumerate() {
        n.id = GEN_ID + i as u64;
    }
    out
}

/// The clip after keeping: target notes outside `scope` (optionally only
/// bars outside `bars`), plus the generated notes, fitted to the device.
pub fn combine(target: &Clip, scope: &[u64], generated: &[Note], device: &DeviceProfile, bars: Option<(u32, u32)>) -> Vec<Note> {
    let in_range = |n: &Note| bars.is_none_or(|(a, b)| (a..=b).contains(&bar_of(n.start)));
    let mut notes: Vec<Note> =
        target.notes.iter().filter(|n| !(scope.contains(&n.id) && in_range(n))).cloned().collect();
    notes.extend(generated.iter().filter(|n| in_range(n)).cloned());
    let fit = profile::fit_notes(&notes, device);
    notes.retain(|n| !fit.dropped.contains(&n.id));
    for c in fit.changed {
        if let Some(slot) = notes.iter_mut().find(|n| n.id == c.id) {
            *slot = c;
        }
    }
    notes.sort_by_key(|n| (n.start, n.pitch, n.id));
    notes
}

fn key(n: &Note) -> (u32, u8, u32, u8) {
    (n.start, n.pitch, n.length, n.velocity)
}

pub fn candidates(plan: &Plan, target: &Clip, out: &RawOutput) -> Vec<Candidate> {
    out.candidates
        .iter()
        .take(4)
        .enumerate()
        .map(|(i, c)| {
            let generated = shape_generated(&c.notes, plan, target);
            let notes = combine(target, &plan.scope, &generated, &plan.device, None);
            let before: BTreeSet<_> = target.notes.iter().filter(|n| !n.muted).map(key).collect();
            let after: BTreeSet<_> = notes.iter().filter(|n| !n.muted).map(key).collect();
            Candidate {
                id: i as u32 + 1,
                name: c.name.trim().chars().take(60).collect(),
                comment: c.comment.trim().chars().take(300).collect(),
                added: after.difference(&before).count(),
                removed: before.difference(&after).count(),
                notes,
                generated,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: u64, pitch: u8, start: u32, length: u32) -> Note {
        Note { id, pitch, start, length, velocity: 100, muted: false, chance: 100 }
    }
    fn raw(pitch: i64, start: i64, length: i64) -> RawNote {
        RawNote { pitch, start, length, velocity: 90 }
    }
    fn req(action: Action) -> AiRequest {
        serde_json::from_value(json!({"clip": "clip-1", "action": action, "prompt": "funky"})).unwrap()
    }
    fn project(notes: Vec<Note>) -> Project {
        let mut p = Project::new("t");
        let c = p.clips.get_mut("clip-1").unwrap();
        c.length_ticks = BAR * 2;
        c.key = "C".into();
        c.scale = "major".into();
        c.notes = notes;
        p
    }

    #[test]
    fn plan_picks_scope_model_and_context() {
        let p = project(vec![n(1, 60, 0, 240), n(2, 62, 3840, 240), n(3, 64, 480, 240)]);
        let prof = profile::builtin();
        let cfg = Config::default();

        let mut r = req(Action::Vary);
        r.selection = vec![1, 2];
        r.locks.bars = vec![2];
        let pl = plan(&p, &prof, &cfg, r).unwrap();
        assert_eq!(pl.scope, vec![1], "note 2 is in a locked bar");
        assert_eq!(pl.model, "claude-haiku-5-5");
        assert!(pl.user_text.contains(r#""editable":[[60,0,240,100]]"#), "{}", pl.user_text);
        assert!(pl.user_text.ends_with("Request: funky"));

        let pl = plan(&p, &prof, &cfg, req(Action::Generate)).unwrap();
        assert_eq!((pl.model.as_str(), pl.effort), ("claude-opus-5-5", "high"));
        assert_eq!(pl.scope.len(), 3);
        assert!(plan(&p, &prof, &cfg, req(Action::Harmonize)).unwrap().scope.is_empty());

        let mut r = req(Action::Vary);
        r.locks.rhythm = true;
        r.locks.pitch = true;
        assert!(plan(&p, &prof, &cfg, r).is_err());
        assert!(plan(&p, &prof, &cfg, AiRequest { prompt: " ".into(), ..req(Action::Generate) }).is_err());
        assert!(plan(&p, &prof, &cfg, req(Action::Counter)).is_err(), "counter needs a target");
    }

    #[test]
    fn counter_targets_other_track_and_device() {
        let mut p = project(vec![n(1, 60, 0, 240)]);
        let mut t2 = p.meta.tracks[0].clone();
        t2.id = "bass".into();
        t2.clip = "bass-a".into();
        let mut c2 = p.clips["clip-1"].clone();
        c2.clip = "bass-a".into();
        c2.device = "nts1mk2".into();
        c2.notes = vec![n(9, 36, 0, 960)];
        p.clips.insert("bass-a".into(), c2);
        p.meta.tracks.push(t2);
        let r = AiRequest { target_track: Some("bass".into()), ..req(Action::Counter) };
        let pl = plan(&p, &profile::builtin(), &Config::default(), r).unwrap();
        assert_eq!(pl.target_clip, "bass-a");
        assert_eq!(pl.device.id, "nts1mk2");
        assert_eq!(pl.scope, vec![9]);
        assert!(pl.user_text.contains(r#""source":"#));
        assert!(!pl.user_text.contains(r#""otherTracks":[{"#), "source is not repeated as another track");
    }

    #[test]
    fn locks_shape_generated_notes() {
        let p = project(vec![n(1, 60, 0, 240), n(2, 64, 480, 240), n(3, 67, 960, 240)]);
        let prof = profile::builtin();
        let target = p.clips["clip-1"].clone();
        let mut r = req(Action::Vary);
        r.locks.rhythm = true;
        let pl = plan(&p, &prof, &Config::default(), r).unwrap();
        let g = shape_generated(&[raw(62, 100, 50), raw(65, 300, 50)], &pl, &target);
        let got: Vec<_> = g.iter().map(|n| (n.pitch, n.start, n.length)).collect();
        assert_eq!(got, vec![(62, 0, 240), (65, 480, 240), (67, 960, 240)]);

        let mut r = req(Action::Vary);
        r.locks.pitch = true;
        r.locks.scale = true;
        let pl = plan(&p, &prof, &Config::default(), r).unwrap();
        let g = shape_generated(&[raw(1, 0, 120), raw(1, 120, 120), raw(1, 240, 120), raw(1, 360, 120)], &pl, &target);
        assert_eq!(g.iter().map(|n| n.pitch).collect::<Vec<_>>(), vec![60, 64, 67, 60]);

        // Out of clip, bad pitch, duplicates and locked bars are dropped; scale lock snaps.
        let mut r = req(Action::Generate);
        r.locks.scale = true;
        r.locks.bars = vec![2];
        let pl = plan(&p, &prof, &Config::default(), r).unwrap();
        let g = shape_generated(
            &[raw(61, 0, 240), raw(61, 0, 240), raw(200, 0, 240), raw(60, 99_999, 240), raw(60, 4000, 240), raw(72, -5, 240)],
            &pl,
            &target,
        );
        assert_eq!(g.iter().map(|n| (n.pitch, n.start)).collect::<Vec<_>>(), vec![(60, 0)]);
    }

    #[test]
    fn candidates_fit_device_and_count_changes() {
        let mut p = project(vec![n(1, 48, 0, 960), n(2, 50, 3840, 960)]);
        p.clips.get_mut("clip-1").unwrap().device = "nts1mk2".into();
        let prof = profile::builtin();
        let mut r = req(Action::Vary);
        r.selection = vec![1];
        let pl = plan(&p, &prof, &Config::default(), r).unwrap();
        let target = p.clips["clip-1"].clone();
        // A chord on a mono synth: the fit keeps the lowest note.
        let out = RawOutput {
            candidates: vec![RawCandidate {
                name: "Up".into(),
                comment: "".into(),
                notes: vec![raw(55, 0, 960), raw(52, 0, 960)],
            }],
        };
        let cs = candidates(&pl, &target, &out);
        assert_eq!(cs.len(), 1);
        let got: Vec<_> = cs[0].notes.iter().map(|n| (n.pitch, n.start)).collect();
        assert_eq!(got, vec![(52, 0), (50, 3840)]);
        assert_eq!((cs[0].added, cs[0].removed), (1, 1));
        // Keeping only bar 2 leaves bar 1 as it was.
        let merged = combine(&target, &pl.scope, &cs[0].generated, &pl.device, Some((2, 2)));
        assert_eq!(merged.iter().map(|n| n.pitch).collect::<Vec<_>>(), vec![48, 50]);
    }

    #[test]
    fn request_shape() {
        let msgs = vec![json!({"role": "user", "content": "hi"})];
        let b = request_body("claude-opus-5-5", "high", "sys", &msgs);
        assert_eq!(b["fallbacks"], "default");
        assert_eq!(b["stream"], true);
        assert_eq!(b["output_config"]["format"]["type"], "json_schema");
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        assert!(b.get("thinking").is_none() && b.get("temperature").is_none());
        let b = request_body("claude-haiku-5-5", "medium", "sys", &msgs);
        assert!(b.get("fallbacks").is_none(), "no server-side fallback for Haiku");
        // Stable prefix: same profiles, same system prompt.
        assert_eq!(system_prompt(&profile::builtin()), system_prompt(&profile::builtin()));
    }

    #[test]
    fn parses_output_refusals_and_fallback_partials() {
        let ok = json!({"stop_reason": "end_turn", "content": [
            {"type": "thinking", "thinking": "", "signature": "x"},
            {"type": "text", "text": "{\"candidates\":[{\"name\":\"A\",\"comment\":\"c\",\"notes\":[{\"pitch\":60,\"start\":0,\"length\":240,\"velocity\":90}]}]}"}
        ]});
        assert_eq!(parse_output(&ok).unwrap().candidates[0].notes.len(), 1);
        let refused = json!({"stop_reason": "refusal", "stop_details": {"category": "cyber"}, "content": []});
        assert!(parse_output(&refused).unwrap_err().contains("cyber"));
        let fell_back = json!({"stop_reason": "end_turn", "content": [
            {"type": "text", "text": "{\"cand"},
            {"type": "fallback", "from": {"model": "a"}, "to": {"model": "b"}},
            {"type": "text", "text": "{\"candidates\":[]}"}
        ]});
        assert!(parse_output(&fell_back).unwrap().candidates.is_empty());
        let cut = json!({"stop_reason": "max_tokens", "content": [{"type": "text", "text": "{\"candidates\":[{"}]});
        assert!(parse_output(&cut).unwrap_err().contains("output tokens"));
    }
}
