//! Patches: which tracks get a DX7 voice, and AI patch design. The model
//! returns a voice as named parameters (algorithm 1-32, as on the panel); the
//! daemon clamps every value into range and packs the SysEx itself.

use crate::dx7::{Operator, Voice};
use crate::model::Project;
use crate::profile::{self, DeviceProfile, PatchCaps, Profiles};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Carrier operators (1-based) of DX7 algorithms 1-32.
pub const CARRIERS: [&[u8]; 32] = [
    &[1, 3], &[1, 3], &[1, 4], &[1, 4], &[1, 3, 5], &[1, 3, 5], &[1, 3], &[1, 3],
    &[1, 3], &[1, 4], &[1, 4], &[1, 3], &[1, 3], &[1, 3], &[1, 3], &[1],
    &[1], &[1], &[1, 4, 5], &[1, 2, 4], &[1, 2, 4, 5], &[1, 3, 4, 5], &[1, 2, 4, 5], &[1, 2, 3, 4, 5],
    &[1, 2, 3, 4, 5], &[1, 2, 4], &[1, 2, 4], &[1, 3, 6], &[1, 2, 3, 5], &[1, 2, 3, 6], &[1, 2, 3, 4, 5], &[1, 2, 3, 4, 5, 6],
];

/// A track that takes DX7 voices: its device profile says so.
pub fn takes_dx7(p: &Project, profiles: &Profiles, track: &str) -> bool {
    p.meta
        .tracks
        .iter()
        .find(|t| t.id == track)
        .and_then(|t| profile::get(profiles, &t.device))
        .is_some_and(|d| d.patch == PatchCaps::Dx7)
}

/// (track, port, channel, voice) for every routed DX7 track with a patch.
pub fn routed(p: &Project, profiles: &Profiles) -> Vec<(String, String, u8, Voice)> {
    p.meta
        .tracks
        .iter()
        .filter(|t| !t.port.is_empty() && takes_dx7(p, profiles, &t.id))
        .filter_map(|t| {
            let patch = p.patches.get(t.patch.as_ref()?)?;
            Some((t.id.clone(), t.port.clone(), t.channel, patch.voice.clone()))
        })
        .collect()
}

// ---- AI ----

fn two() -> u8 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchRequest {
    /// The track whose device the voice is for.
    pub track: String,
    #[serde(default)]
    pub prompt: String,
    /// Start from the track's current voice instead of from scratch.
    #[serde(default)]
    pub mutate: bool,
    /// Number of candidates, 1-4.
    #[serde(default = "two")]
    pub count: u8,
}

/// A voice in the form the model reads and writes: algorithm 1-32.
pub fn to_ai(v: &Voice) -> Value {
    let mut j = serde_json::to_value(v).expect("voice serializes");
    j["algorithm"] = json!(v.algorithm + 1);
    j
}

fn num(v: &Value, k: &str, default: u8) -> u8 {
    v.get(k).and_then(Value::as_i64).map(|n| n.clamp(0, 255) as u8).unwrap_or(default)
}

fn four(v: &Value, k: &str, default: [u8; 4]) -> [u8; 4] {
    let mut out = default;
    if let Some(a) = v.get(k).and_then(Value::as_array) {
        for (i, x) in a.iter().take(4).enumerate() {
            if let Some(n) = x.as_i64() {
                out[i] = n.clamp(0, 255) as u8;
            }
        }
    }
    out
}

/// Read a voice from the model leniently: missing values come from INIT
/// VOICE, everything is clamped into range.
pub fn from_ai(j: &Value) -> Voice {
    let init = Voice::init();
    let ops = j.get("operators").and_then(Value::as_array).cloned().unwrap_or_default();
    let op = |i: usize| -> Operator {
        let d = &init.operators[i];
        let Some(o) = ops.get(i) else { return d.clone() };
        Operator {
            eg_rates: four(o, "egRates", d.eg_rates),
            eg_levels: four(o, "egLevels", d.eg_levels),
            kbd_break_point: num(o, "kbdBreakPoint", d.kbd_break_point),
            kbd_left_depth: num(o, "kbdLeftDepth", d.kbd_left_depth),
            kbd_right_depth: num(o, "kbdRightDepth", d.kbd_right_depth),
            kbd_left_curve: num(o, "kbdLeftCurve", d.kbd_left_curve),
            kbd_right_curve: num(o, "kbdRightCurve", d.kbd_right_curve),
            kbd_rate_scaling: num(o, "kbdRateScaling", d.kbd_rate_scaling),
            amp_mod_sens: num(o, "ampModSens", d.amp_mod_sens),
            key_vel_sens: num(o, "keyVelSens", d.key_vel_sens),
            output_level: num(o, "outputLevel", d.output_level),
            osc_mode: num(o, "oscMode", d.osc_mode),
            freq_coarse: num(o, "freqCoarse", d.freq_coarse),
            freq_fine: num(o, "freqFine", d.freq_fine),
            detune: num(o, "detune", d.detune),
        }
    };
    let alg = j.get("algorithm").and_then(Value::as_i64).unwrap_or(1).clamp(1, 32) as u8 - 1;
    Voice {
        name: j.get("name").and_then(Value::as_str).unwrap_or("AI VOICE").trim().to_uppercase().chars().take(10).collect(),
        operators: [op(0), op(1), op(2), op(3), op(4), op(5)],
        pitch_eg_rates: four(j, "pitchEgRates", init.pitch_eg_rates),
        pitch_eg_levels: four(j, "pitchEgLevels", init.pitch_eg_levels),
        algorithm: alg,
        feedback: num(j, "feedback", 0),
        osc_key_sync: num(j, "oscKeySync", 1),
        lfo_speed: num(j, "lfoSpeed", init.lfo_speed),
        lfo_delay: num(j, "lfoDelay", 0),
        lfo_pitch_mod_depth: num(j, "lfoPitchModDepth", 0),
        lfo_amp_mod_depth: num(j, "lfoAmpModDepth", 0),
        lfo_sync: num(j, "lfoSync", 1),
        lfo_wave: num(j, "lfoWave", 0),
        pitch_mod_sens: num(j, "pitchModSens", init.pitch_mod_sens),
        transpose: num(j, "transpose", 24),
    }
    .clamped()
}

pub fn system_prompt() -> String {
    let carriers: Vec<String> = CARRIERS
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{}: {}", i + 1, c.iter().map(u8::to_string).collect::<Vec<_>>().join(",")))
        .collect();
    format!("{SYSTEM}\n\nCarrier operators per algorithm (algorithm: carriers; every other operator is a modulator):\n{}", carriers.join("; "))
}

const SYSTEM: &str = r#"You design voices for Yamaha DX7-compatible FM synths (here, Baud Girl FM firmware on M-VAVE hardware), played from Takt, a MIDI sequencer. You return voices as named parameters; the sequencer packs and sends the SysEx.

Parameters (all integers):
- name: up to 10 characters, upper case.
- algorithm 1-32 (as printed on the DX7 panel). feedback 0-7. oscKeySync 0-1.
- operators: exactly 6, operators[0] is OP1 ... operators[5] is OP6. Each has:
  egRates [R1..R4] 0-99 (99 is fastest), egLevels [L1..L4] 0-99 (L4 is the release target, usually 0 for carriers);
  outputLevel 0-99 (on a log scale: carriers 85-99 to be heard, modulators set brightness - around 70-85 is bright, 99 is harsh);
  oscMode 0 ratio / 1 fixed; freqCoarse 0-31 (ratio: 0 means 0.5, 1 = 1x, 2 = 2x ...; fixed: 10^(coarse%4) Hz); freqFine 0-99 (adds fine/100 of the coarse ratio); detune 0-14 (7 is centre);
  kbdBreakPoint 0-99 (39 = C3), kbdLeftDepth/kbdRightDepth 0-99, kbdLeftCurve/kbdRightCurve 0-3 (0 -LIN, 1 -EXP, 2 +EXP, 3 +LIN), kbdRateScaling 0-7;
  ampModSens 0-3, keyVelSens 0-7.
- pitchEgRates [4] 0-99, pitchEgLevels [4] 0-99 (50 is no pitch change; keep all 50 unless the sound needs a pitch sweep).
- lfoSpeed 0-99, lfoDelay 0-99, lfoPitchModDepth 0-99, lfoAmpModDepth 0-99, lfoSync 0-1, lfoWave 0-5 (triangle, saw down, saw up, square, sine, sample & hold), pitchModSens 0-7.
- transpose 0-48 (24 is no transpose).

Design rules:
- Pick the algorithm for the sound, then make sure every carrier of that algorithm has a sensible outputLevel and envelope (a silent carrier is a common mistake), and modulators shape the timbre. Unused operators: outputLevel 0.
- Envelopes make the instrument: plucks and keys have fast attack and decaying L2/L3; pads have slow R1 and high sustain L3; basses have fast attack and short decay on the modulators.
- Use keyVelSens on modulators for expressive brightness and on carriers for loudness. Use slight detune on paired carriers for width.
- When `current` is given and the request is a variation, start from it and change what is asked; keep the character otherwise.
- Return `candidates` distinct voices, each with a short comment on how it is built."#;

pub fn user_text(p: &Project, profiles: &Profiles, req: &PatchRequest) -> Result<(String, DeviceProfile, Option<Voice>), String> {
    let t = p.meta.tracks.iter().find(|t| t.id == req.track).ok_or_else(|| format!("no track '{}'", req.track))?;
    let device = profile::get(profiles, &t.device).ok_or("no device profiles")?.clone();
    if device.patch != PatchCaps::Dx7 {
        return Err(format!("{} does not take DX7 voices", device.name));
    }
    let current = t.patch.as_ref().and_then(|id| p.patches.get(id)).map(|x| x.voice.clone());
    if req.mutate && current.is_none() {
        return Err("this track has no patch to vary yet".into());
    }
    if !req.mutate && req.prompt.trim().is_empty() {
        return Err("describe the sound".into());
    }
    let ctx = json!({
        "task": if req.mutate { "variation of current" } else { "new voice" },
        "device": {"name": device.name, "role": device.role, "firmware": device.firmware},
        "track": t.name,
        "candidates": req.count.clamp(1, 4),
        "current": current.as_ref().map(to_ai),
    });
    let prompt = if req.prompt.trim().is_empty() { "(a fresh take on the current voice)" } else { req.prompt.trim() };
    Ok((format!("{}\n\nRequest: {prompt}", serde_json::to_string(&ctx).expect("context serializes")), device, current))
}

pub fn schema() -> Value {
    let int = json!({"type": "integer"});
    let ints = json!({"type": "array", "items": {"type": "integer"}});
    let op_keys = [
        "outputLevel", "oscMode", "freqCoarse", "freqFine", "detune", "kbdBreakPoint", "kbdLeftDepth", "kbdRightDepth",
        "kbdLeftCurve", "kbdRightCurve", "kbdRateScaling", "ampModSens", "keyVelSens",
    ];
    let mut op_props = serde_json::Map::new();
    op_props.insert("egRates".into(), ints.clone());
    op_props.insert("egLevels".into(), ints.clone());
    for k in op_keys {
        op_props.insert(k.into(), int.clone());
    }
    let op_required: Vec<&str> = ["egRates", "egLevels"].into_iter().chain(op_keys).collect();
    let g_keys = [
        "algorithm", "feedback", "oscKeySync", "lfoSpeed", "lfoDelay", "lfoPitchModDepth", "lfoAmpModDepth", "lfoSync", "lfoWave",
        "pitchModSens", "transpose",
    ];
    let mut v_props = serde_json::Map::new();
    v_props.insert("name".into(), json!({"type": "string"}));
    v_props.insert(
        "operators".into(),
        json!({"type": "array", "items": {"type": "object", "properties": op_props, "required": op_required, "additionalProperties": false}}),
    );
    v_props.insert("pitchEgRates".into(), ints.clone());
    v_props.insert("pitchEgLevels".into(), ints);
    for k in g_keys {
        v_props.insert(k.into(), int.clone());
    }
    let v_required: Vec<&str> = ["name", "operators", "pitchEgRates", "pitchEgLevels"].into_iter().chain(g_keys).collect();
    json!({
        "type": "object",
        "properties": {
            "candidates": {"type": "array", "items": {
                "type": "object",
                "properties": {
                    "comment": {"type": "string"},
                    "voice": {"type": "object", "properties": v_props, "required": v_required, "additionalProperties": false},
                },
                "required": ["comment", "voice"],
                "additionalProperties": false,
            }},
        },
        "required": ["candidates"],
        "additionalProperties": false,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchCandidate {
    pub id: u32,
    pub comment: String,
    pub voice: Voice,
}

pub fn candidates(msg: &Value) -> Result<Vec<PatchCandidate>, String> {
    #[derive(Deserialize)]
    struct Raw {
        candidates: Vec<RawCand>,
    }
    #[derive(Deserialize)]
    struct RawCand {
        #[serde(default)]
        comment: String,
        voice: Value,
    }
    let raw: Raw = crate::ai::parse_json(msg)?;
    let out: Vec<PatchCandidate> = raw
        .candidates
        .iter()
        .take(4)
        .enumerate()
        .map(|(i, c)| PatchCandidate { id: i as u32 + 1, comment: c.comment.trim().chars().take(300).collect(), voice: from_ai(&c.voice) })
        .collect();
    if out.is_empty() {
        return Err("the model returned no voices".into());
    }
    Ok(out)
}

/// A free patch id from a voice name.
pub fn patch_id(p: &Project, name: &str) -> String {
    let base = crate::song::slug(name);
    let base = if base.is_empty() { "patch".to_string() } else { base };
    if !p.patches.contains_key(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|id| !p.patches.contains_key(id)).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Patch;

    #[test]
    fn ai_form_roundtrips_and_clamps() {
        let mut v = Voice::init();
        v.name = "BELL".into();
        v.algorithm = 4;
        v.operators[1].output_level = 80;
        let j = to_ai(&v);
        assert_eq!(j["algorithm"], 5);
        assert_eq!(from_ai(&j), v);
        let wild = json!({"name": "very long lowercase name", "algorithm": 99, "feedback": -3,
            "operators": [{"egRates": [99, 1000], "outputLevel": 120, "detune": 30}]});
        let w = from_ai(&wild);
        assert_eq!(w.name, "VERY LONG");
        assert_eq!((w.algorithm, w.feedback), (31, 0));
        assert_eq!(w.operators[0].eg_rates, [99, 99, 99, 99]);
        assert_eq!((w.operators[0].output_level, w.operators[0].detune), (99, 14));
        assert_eq!(w.operators[1], Voice::init().operators[1], "missing operators default");
    }

    #[test]
    fn requests_need_a_dx7_track() {
        let mut p = Project::new("t");
        let prof = profile::builtin();
        let req = |mutate| PatchRequest { track: "track-1".into(), prompt: "glassy bells".into(), mutate, count: 2 };
        assert!(user_text(&p, &prof, &req(false)).unwrap_err().contains("does not take"));
        p.meta.tracks[0].device = "fm1".into();
        assert!(user_text(&p, &prof, &req(true)).unwrap_err().contains("no patch"));
        let (text, _, cur) = user_text(&p, &prof, &req(false)).unwrap();
        assert!(cur.is_none() && text.ends_with("glassy bells"));
        p.patches.insert("bells".into(), Patch { id: "bells".into(), voice: Voice::init() });
        p.meta.tracks[0].patch = Some("bells".into());
        let (text, _, cur) = user_text(&p, &prof, &req(true)).unwrap();
        assert!(cur.is_some() && text.contains(r#""algorithm":1"#));
        assert_eq!(patch_id(&p, "Bells"), "bells-2");
        assert!(system_prompt().contains("32: 1,2,3,4,5,6"));
        // Schema lists every voice field the reader looks for.
        let s = schema().to_string();
        for k in ["egRates", "kbdRateScaling", "pitchEgLevels", "lfoWave", "transpose"] {
            assert!(s.contains(k), "{k}");
        }
    }
}
