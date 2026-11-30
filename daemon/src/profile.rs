//! Device profiles: what a synth can play. Built-ins are compiled in from
//! `daemon/devices/*.json`; a project may add or override them with its own
//! `devices/*.json`.

use crate::model::{Note, valid_id};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CcDef {
    pub cc: u8,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PatchCaps {
    None,
    ProgramChange,
    Dx7,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceProfile {
    pub id: String,
    pub name: String,
    /// Default output port pattern for new tracks on this device.
    #[serde(default)]
    pub port: String,
    pub channel: u8,
    /// Lowest and highest playable pitch.
    pub note_range: [u8; 2],
    pub voices: u8,
    /// Voices share one filter/envelope (MicroFreak).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paraphonic: bool,
    #[serde(default)]
    pub role: String,
    pub patch: PatchCaps,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware: Option<String>,
    /// Can serve as the note input keyboard.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub input: bool,
    #[serde(default)]
    pub cc: Vec<CcDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

const BUILTIN: &[&str] = &[
    include_str!("../devices/generic.json"),
    include_str!("../devices/microfreak.json"),
    include_str!("../devices/fm1.json"),
    include_str!("../devices/smk37.json"),
    include_str!("../devices/nts1mk2.json"),
];

pub type Profiles = BTreeMap<String, DeviceProfile>;

pub fn validate(p: &DeviceProfile) -> Result<(), String> {
    if !valid_id(&p.id) {
        return Err(format!("device id '{}' must be lowercase a-z, 0-9, '-' or '_'", p.id));
    }
    if !(1..=16).contains(&p.channel) {
        return Err(format!("device '{}': channel {} out of range 1-16", p.id, p.channel));
    }
    let [lo, hi] = p.note_range;
    if lo > hi || hi > 127 {
        return Err(format!("device '{}': bad note range {lo}-{hi}", p.id));
    }
    if p.voices == 0 {
        return Err(format!("device '{}': voices must be at least 1", p.id));
    }
    Ok(())
}

pub fn builtin() -> Profiles {
    BUILTIN
        .iter()
        .map(|s| {
            let p: DeviceProfile = serde_json::from_str(s).expect("built-in device profile parses");
            validate(&p).expect("built-in device profile is valid");
            (p.id.clone(), p)
        })
        .collect()
}

/// Built-ins plus the project's `devices/*.json`, which win on id clashes.
pub fn load(project_dir: &Path) -> Result<Profiles> {
    let mut all = builtin();
    let dir = project_dir.join("devices");
    if dir.is_dir() {
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                let p: DeviceProfile = serde_json::from_slice(&std::fs::read(&path)?)
                    .with_context(|| format!("parse {}", path.display()))?;
                validate(&p).map_err(anyhow::Error::msg).with_context(|| path.display().to_string())?;
                all.insert(p.id.clone(), p);
            }
        }
    }
    Ok(all)
}

/// Unknown device ids fall back to the generic profile.
pub fn get<'a>(profiles: &'a Profiles, id: &str) -> Option<&'a DeviceProfile> {
    profiles.get(id).or_else(|| profiles.get("generic"))
}

/// Move a pitch into `[lo, hi]` by octaves; clamp if the range is under an octave.
pub fn fold_pitch(pitch: u8, lo: u8, hi: u8) -> u8 {
    let mut p = pitch as i32;
    while p < lo as i32 {
        p += 12;
    }
    while p > hi as i32 {
        p -= 12;
    }
    p.clamp(lo as i32, hi as i32) as u8
}

#[derive(Debug, Default, PartialEq)]
pub struct Fit {
    /// Notes to replace (pitch folded or length shortened).
    pub changed: Vec<Note>,
    /// Notes that could not get a voice.
    pub dropped: Vec<u64>,
}

/// Make a clip playable on a device: octave-fold pitches into the note range,
/// then enforce the voice limit by stealing the oldest sounding voice (its
/// note is shortened to end where the new one starts). A note that starts
/// together with all the voices it would steal from is dropped instead, so
/// chords keep their lowest notes. Muted notes are ignored.
pub fn fit_notes(notes: &[Note], profile: &DeviceProfile) -> Fit {
    let [lo, hi] = profile.note_range;
    let mut work: Vec<Note> = notes.to_vec();
    for n in &mut work {
        n.pitch = fold_pitch(n.pitch, lo, hi);
    }
    work.sort_by_key(|n| (n.start, n.pitch, n.id));

    let voices = profile.voices.max(1) as usize;
    let mut dropped = vec![];
    // Indices into `work` of notes holding a voice.
    let mut active: Vec<usize> = vec![];
    for i in 0..work.len() {
        if work[i].muted {
            continue;
        }
        let start = work[i].start;
        active.retain(|&j| work[j].start + work[j].length > start);
        // A new note on a sounding pitch retriggers that voice.
        if let Some(pos) = active.iter().position(|&j| work[j].pitch == work[i].pitch) {
            let j = active.remove(pos);
            if work[j].start < start {
                work[j].length = start - work[j].start;
            } else {
                dropped.push(work[i].id);
                active.insert(pos, j);
                continue;
            }
        }
        if active.len() >= voices {
            // Oldest voice that started before this note.
            let steal = active
                .iter()
                .enumerate()
                .filter(|(_, j)| work[**j].start < start)
                .min_by_key(|(_, j)| (work[**j].start, work[**j].pitch))
                .map(|(k, _)| k);
            match steal {
                Some(k) => {
                    let j = active.remove(k);
                    work[j].length = start - work[j].start;
                }
                None => {
                    dropped.push(work[i].id);
                    continue;
                }
            }
        }
        active.push(i);
    }
    let by_id: BTreeMap<u64, &Note> = notes.iter().map(|n| (n.id, n)).collect();
    let changed = work
        .into_iter()
        .filter(|n| !dropped.contains(&n.id) && by_id.get(&n.id).is_some_and(|o| *o != n))
        .collect();
    Fit { changed, dropped }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: u64, pitch: u8, start: u32, length: u32) -> Note {
        Note { id, pitch, start, length, velocity: 100, muted: false, chance: 100 }
    }

    fn profile(voices: u8, lo: u8, hi: u8) -> DeviceProfile {
        DeviceProfile { voices, note_range: [lo, hi], ..builtin()["generic"].clone() }
    }

    #[test]
    fn builtins_load() {
        let p = builtin();
        for id in ["generic", "microfreak", "fm1", "smk37", "nts1mk2"] {
            assert!(p.contains_key(id), "{id}");
        }
        assert_eq!(p["nts1mk2"].voices, 1);
        assert!(p["smk37"].input);
        assert_eq!(get(&p, "nope").unwrap().id, "generic");
    }

    #[test]
    fn project_overrides() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("devices")).unwrap();
        let mut nts = builtin()["nts1mk2"].clone();
        nts.note_range = [24, 72];
        std::fs::write(dir.path().join("devices/nts.json"), serde_json::to_vec(&nts).unwrap()).unwrap();
        assert_eq!(load(dir.path()).unwrap()["nts1mk2"].note_range, [24, 72]);
    }

    #[test]
    fn folds_into_range() {
        assert_eq!(fold_pitch(20, 36, 84), 44);
        assert_eq!(fold_pitch(100, 36, 84), 76);
        assert_eq!(fold_pitch(50, 36, 84), 50);
        assert_eq!(fold_pitch(30, 60, 65), 60); // narrower than an octave: clamp
    }

    #[test]
    fn mono_steals_and_drops() {
        // Overlapping line plus a two-note chord at 960.
        let notes = vec![n(1, 40, 0, 600), n(2, 43, 480, 480), n(3, 36, 960, 240), n(4, 48, 960, 240)];
        let fit = fit_notes(&notes, &profile(1, 0, 127));
        assert_eq!(fit.dropped, vec![4]);
        assert_eq!(fit.changed, vec![n(1, 40, 0, 480)]);
    }

    #[test]
    fn poly_limit_keeps_lowest_of_chord() {
        let chord: Vec<Note> = (0..6).map(|i| n(i + 1, 60 + i as u8 * 3, 0, 960)).collect();
        let fit = fit_notes(&chord, &profile(4, 0, 127));
        assert_eq!(fit.dropped, vec![5, 6]);
        assert!(fit.changed.is_empty());
    }

    #[test]
    fn retrigger_same_pitch_and_range() {
        let notes = vec![n(1, 100, 0, 960), n(2, 100, 480, 480)];
        let fit = fit_notes(&notes, &profile(8, 0, 96));
        assert!(fit.dropped.is_empty());
        assert_eq!(fit.changed, vec![n(1, 88, 0, 480), n(2, 88, 480, 480)]);
    }

    #[test]
    fn muted_notes_take_no_voice() {
        let mut a = n(1, 40, 0, 960);
        a.muted = true;
        let fit = fit_notes(&[a, n(2, 43, 0, 960)], &profile(1, 0, 127));
        assert_eq!(fit, Fit::default());
    }
}
