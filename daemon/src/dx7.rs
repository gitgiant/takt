//! DX7 single-voice SysEx (VCED, 155 bytes) and single-parameter changes.
//!
//! Byte layout follows the DX7 MIDI implementation: six operator blocks of
//! 21 bytes (OP6 first), then pitch EG, algorithm, LFO, transpose and name.

use serde::{Deserialize, Serialize};

pub const VCED_LEN: usize = 155;
pub const SINGLE_VOICE_SYX_LEN: usize = 6 + VCED_LEN + 2;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operator {
    pub eg_rates: [u8; 4],
    pub eg_levels: [u8; 4],
    pub kbd_break_point: u8,
    pub kbd_left_depth: u8,
    pub kbd_right_depth: u8,
    pub kbd_left_curve: u8,
    pub kbd_right_curve: u8,
    pub kbd_rate_scaling: u8,
    pub amp_mod_sens: u8,
    pub key_vel_sens: u8,
    pub output_level: u8,
    /// 0 = ratio, 1 = fixed.
    pub osc_mode: u8,
    pub freq_coarse: u8,
    pub freq_fine: u8,
    /// 0-14, 7 is centre.
    pub detune: u8,
}

/// A DX7 voice as named parameters. `operators[0]` is OP1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Voice {
    pub name: String,
    pub operators: [Operator; 6],
    pub pitch_eg_rates: [u8; 4],
    pub pitch_eg_levels: [u8; 4],
    /// 0-31 (DX7 algorithm 1-32).
    pub algorithm: u8,
    pub feedback: u8,
    pub osc_key_sync: u8,
    pub lfo_speed: u8,
    pub lfo_delay: u8,
    pub lfo_pitch_mod_depth: u8,
    pub lfo_amp_mod_depth: u8,
    pub lfo_sync: u8,
    /// 0 triangle, 1 saw down, 2 saw up, 3 square, 4 sine, 5 sample & hold.
    pub lfo_wave: u8,
    pub pitch_mod_sens: u8,
    /// 0-48, 24 = C3.
    pub transpose: u8,
}

const OP_MAX: [u8; 21] = [99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 3, 3, 7, 3, 7, 99, 1, 31, 99, 14];
const GLOBAL_MAX: [u8; 19] = [99, 99, 99, 99, 99, 99, 99, 99, 31, 7, 1, 99, 99, 99, 99, 1, 5, 7, 48];

impl Operator {
    fn to_bytes(&self) -> [u8; 21] {
        let mut b = [0u8; 21];
        b[0..4].copy_from_slice(&self.eg_rates);
        b[4..8].copy_from_slice(&self.eg_levels);
        b[8] = self.kbd_break_point;
        b[9] = self.kbd_left_depth;
        b[10] = self.kbd_right_depth;
        b[11] = self.kbd_left_curve;
        b[12] = self.kbd_right_curve;
        b[13] = self.kbd_rate_scaling;
        b[14] = self.amp_mod_sens;
        b[15] = self.key_vel_sens;
        b[16] = self.output_level;
        b[17] = self.osc_mode;
        b[18] = self.freq_coarse;
        b[19] = self.freq_fine;
        b[20] = self.detune;
        b
    }
    fn from_bytes(b: &[u8]) -> Self {
        Operator {
            eg_rates: b[0..4].try_into().unwrap(),
            eg_levels: b[4..8].try_into().unwrap(),
            kbd_break_point: b[8],
            kbd_left_depth: b[9],
            kbd_right_depth: b[10],
            kbd_left_curve: b[11],
            kbd_right_curve: b[12],
            kbd_rate_scaling: b[13],
            amp_mod_sens: b[14],
            key_vel_sens: b[15],
            output_level: b[16],
            osc_mode: b[17],
            freq_coarse: b[18],
            freq_fine: b[19],
            detune: b[20],
        }
    }
    fn init(level: u8) -> Self {
        Operator {
            eg_rates: [99, 99, 99, 99],
            eg_levels: [99, 99, 99, 0],
            kbd_break_point: 39,
            kbd_left_depth: 0,
            kbd_right_depth: 0,
            kbd_left_curve: 0,
            kbd_right_curve: 0,
            kbd_rate_scaling: 0,
            amp_mod_sens: 0,
            key_vel_sens: 0,
            output_level: level,
            osc_mode: 0,
            freq_coarse: 1,
            freq_fine: 0,
            detune: 7,
        }
    }
}

impl Voice {
    /// The DX7 "INIT VOICE": algorithm 1, only OP1 audible.
    pub fn init() -> Self {
        Voice {
            name: "INIT VOICE".into(),
            operators: [
                Operator::init(99),
                Operator::init(0),
                Operator::init(0),
                Operator::init(0),
                Operator::init(0),
                Operator::init(0),
            ],
            pitch_eg_rates: [99, 99, 99, 99],
            pitch_eg_levels: [50, 50, 50, 50],
            algorithm: 0,
            feedback: 0,
            osc_key_sync: 1,
            lfo_speed: 35,
            lfo_delay: 0,
            lfo_pitch_mod_depth: 0,
            lfo_amp_mod_depth: 0,
            lfo_sync: 1,
            lfo_wave: 0,
            pitch_mod_sens: 3,
            transpose: 24,
        }
    }

    /// Raw VCED bytes. Fails if any parameter is out of range.
    pub fn to_vced(&self) -> Result<[u8; VCED_LEN], String> {
        let v = self.raw_vced();
        for (i, &b) in v[..145].iter().enumerate() {
            let max = param_max(i as u16);
            if b > max {
                return Err(format!("parameter {} ({}) = {b}, max {max}", i, param_name(i as u16)));
            }
        }
        Ok(v)
    }

    /// Every parameter pulled into its range; the name is cut to 10 printable characters.
    pub fn clamped(&self) -> Voice {
        let mut v = self.raw_vced();
        for (i, b) in v[..145].iter_mut().enumerate() {
            *b = (*b).min(param_max(i as u16));
        }
        Voice::from_vced(&v).expect("clamped voice is in range")
    }

    fn raw_vced(&self) -> [u8; VCED_LEN] {
        let mut v = [0u8; VCED_LEN];
        // VCED stores OP6 first.
        for (slot, op) in self.operators.iter().rev().enumerate() {
            v[slot * 21..slot * 21 + 21].copy_from_slice(&op.to_bytes());
        }
        v[126..130].copy_from_slice(&self.pitch_eg_rates);
        v[130..134].copy_from_slice(&self.pitch_eg_levels);
        v[134] = self.algorithm;
        v[135] = self.feedback;
        v[136] = self.osc_key_sync;
        v[137] = self.lfo_speed;
        v[138] = self.lfo_delay;
        v[139] = self.lfo_pitch_mod_depth;
        v[140] = self.lfo_amp_mod_depth;
        v[141] = self.lfo_sync;
        v[142] = self.lfo_wave;
        v[143] = self.pitch_mod_sens;
        v[144] = self.transpose;
        let name = self.name.as_bytes();
        for i in 0..10 {
            let c = name.get(i).copied().unwrap_or(b' ');
            v[145 + i] = if (32..127).contains(&c) { c } else { b' ' };
        }
        v
    }

    pub fn from_vced(v: &[u8]) -> Result<Self, String> {
        if v.len() < VCED_LEN {
            return Err(format!("VCED needs {VCED_LEN} bytes, got {}", v.len()));
        }
        let mut ops: Vec<Operator> = (0..6).map(|s| Operator::from_bytes(&v[s * 21..s * 21 + 21])).collect();
        ops.reverse();
        let voice = Voice {
            name: String::from_utf8_lossy(&v[145..155]).trim_end().to_string(),
            operators: ops.try_into().unwrap(),
            pitch_eg_rates: v[126..130].try_into().unwrap(),
            pitch_eg_levels: v[130..134].try_into().unwrap(),
            algorithm: v[134],
            feedback: v[135],
            osc_key_sync: v[136],
            lfo_speed: v[137],
            lfo_delay: v[138],
            lfo_pitch_mod_depth: v[139],
            lfo_amp_mod_depth: v[140],
            lfo_sync: v[141],
            lfo_wave: v[142],
            pitch_mod_sens: v[143],
            transpose: v[144],
        };
        voice.to_vced()?; // range check
        Ok(voice)
    }

    /// Single-voice bulk dump to the edit buffer. `channel` is 1-16.
    pub fn to_syx(&self, channel: u8) -> Result<Vec<u8>, String> {
        let data = self.to_vced()?;
        let mut out = Vec::with_capacity(SINGLE_VOICE_SYX_LEN);
        out.extend_from_slice(&[0xF0, 0x43, (channel.clamp(1, 16) - 1), 0x00, 0x01, 0x1B]);
        out.extend_from_slice(&data);
        out.push(checksum(&data));
        out.push(0xF7);
        Ok(out)
    }

    pub fn from_syx(syx: &[u8]) -> Result<Self, String> {
        if syx.len() != SINGLE_VOICE_SYX_LEN
            || syx[0] != 0xF0
            || syx[1] != 0x43
            || syx[3] != 0x00
            || syx[4] != 0x01
            || syx[5] != 0x1B
            || syx[SINGLE_VOICE_SYX_LEN - 1] != 0xF7
        {
            return Err("not a DX7 single-voice dump (163 bytes, format 0)".into());
        }
        let data = &syx[6..6 + VCED_LEN];
        if checksum(data) != syx[6 + VCED_LEN] {
            return Err("checksum mismatch".into());
        }
        Voice::from_vced(data)
    }
}

pub const BANK_SYX_LEN: usize = 6 + 4096 + 2;

impl Voice {
    /// The 128-byte packed form used in 32-voice banks (VMEM).
    pub fn to_vmem(&self) -> [u8; 128] {
        let v = self.clamped().raw_vced();
        let mut m = [0u8; 128];
        for op in 0..6 {
            let (s, d) = (op * 21, op * 17);
            m[d..d + 11].copy_from_slice(&v[s..s + 11]);
            m[d + 11] = (v[s + 12] << 2) | v[s + 11];
            m[d + 12] = (v[s + 20] << 3) | v[s + 13];
            m[d + 13] = (v[s + 15] << 2) | v[s + 14];
            m[d + 14] = v[s + 16];
            m[d + 15] = (v[s + 18] << 1) | v[s + 17];
            m[d + 16] = v[s + 19];
        }
        m[102..110].copy_from_slice(&v[126..134]);
        m[110] = v[134];
        m[111] = (v[136] << 3) | v[135];
        m[112..116].copy_from_slice(&v[137..141]);
        m[116] = (v[143] << 4) | (v[142] << 1) | v[141];
        m[117] = v[144];
        m[118..128].copy_from_slice(&v[145..155]);
        m
    }

    /// Unpack a VMEM voice. Stray bits found in real banks are masked or clamped.
    pub fn from_vmem(m: &[u8]) -> Voice {
        let mut v = [0u8; VCED_LEN];
        for op in 0..6 {
            let (s, d) = (op * 21, op * 17);
            v[s..s + 11].copy_from_slice(&m[d..d + 11]);
            v[s + 11] = m[d + 11] & 3;
            v[s + 12] = (m[d + 11] >> 2) & 3;
            v[s + 13] = m[d + 12] & 7;
            v[s + 20] = (m[d + 12] >> 3) & 15;
            v[s + 14] = m[d + 13] & 3;
            v[s + 15] = (m[d + 13] >> 2) & 7;
            v[s + 16] = m[d + 14];
            v[s + 17] = m[d + 15] & 1;
            v[s + 18] = (m[d + 15] >> 1) & 31;
            v[s + 19] = m[d + 16];
        }
        v[126..134].copy_from_slice(&m[102..110]);
        v[134] = m[110] & 31;
        v[135] = m[111] & 7;
        v[136] = (m[111] >> 3) & 1;
        v[137..141].copy_from_slice(&m[112..116]);
        v[141] = m[116] & 1;
        v[142] = (m[116] >> 1) & 7;
        v[143] = (m[116] >> 4) & 7;
        v[144] = m[117];
        for i in 0..10 {
            v[145 + i] = m[118 + i] & 0x7F;
        }
        for (i, b) in v[..145].iter_mut().enumerate() {
            *b = (*b).min(param_max(i as u16));
        }
        Voice::from_vced(&v).expect("masked voice is in range")
    }
}

/// A 32-voice bank dump; missing voices are INIT VOICE, extra ones are dropped.
pub fn bank_syx(voices: &[Voice], channel: u8) -> Vec<u8> {
    let mut data = Vec::with_capacity(4096);
    for i in 0..32 {
        data.extend_from_slice(&voices.get(i).cloned().unwrap_or_else(Voice::init).to_vmem());
    }
    let mut out = vec![0xF0, 0x43, channel.clamp(1, 16) - 1, 0x09, 0x20, 0x00];
    out.extend_from_slice(&data);
    out.push(checksum(&data));
    out.push(0xF7);
    out
}

/// Every voice in a .syx file: single-voice dumps and 32-voice banks, in order.
pub fn parse_syx(bytes: &[u8]) -> Result<Vec<Voice>, String> {
    let mut voices = vec![];
    let mut errors = vec![];
    let mut i = 0;
    while let Some(start) = bytes[i..].iter().position(|&b| b == 0xF0).map(|p| p + i) {
        let Some(end) = bytes[start..].iter().position(|&b| b == 0xF7).map(|p| p + start) else { break };
        let msg = &bytes[start..=end];
        i = end + 1;
        if msg.len() == SINGLE_VOICE_SYX_LEN {
            match Voice::from_syx(msg) {
                Ok(v) => voices.push(v),
                Err(e) => errors.push(e),
            }
        } else if msg.len() == BANK_SYX_LEN && msg[1] == 0x43 && msg[3] == 0x09 {
            let data = &msg[6..6 + 4096];
            if checksum(data) != msg[6 + 4096] {
                errors.push("bank checksum mismatch".into());
            }
            // A bad checksum is common in old files; the voices usually still load.
            voices.extend(data.chunks(128).map(Voice::from_vmem));
        }
    }
    if voices.is_empty() {
        return Err(errors.pop().unwrap_or_else(|| "no DX7 voices in this file (expected a 163-byte voice or a 4104-byte bank)".into()));
    }
    Ok(voices)
}

/// Two's complement of the 7-bit sum.
pub fn checksum(data: &[u8]) -> u8 {
    let sum: u32 = data.iter().map(|&b| b as u32).sum();
    ((128 - (sum & 0x7F)) & 0x7F) as u8
}

/// Single VCED parameter change: `F0 43 1n 0g pp vv F7`, with the top two
/// bits of the parameter number in the group byte. 155 = operator on/off.
pub fn param_change(channel: u8, param: u16, value: u8) -> Result<[u8; 7], String> {
    if param > 155 {
        return Err(format!("parameter {param} out of range 0-155"));
    }
    let max = if param == 155 { 63 } else { param_max(param) };
    if value > max {
        return Err(format!("parameter {param} ({}) value {value} > {max}", param_name(param)));
    }
    Ok([
        0xF0,
        0x43,
        0x10 | (channel.clamp(1, 16) - 1),
        ((param >> 7) & 0x03) as u8,
        (param & 0x7F) as u8,
        value,
        0xF7,
    ])
}

pub fn param_max(param: u16) -> u8 {
    match param {
        0..=125 => OP_MAX[(param % 21) as usize],
        126..=144 => GLOBAL_MAX[(param - 126) as usize],
        145..=154 => 127,
        _ => 63,
    }
}

pub fn param_name(param: u16) -> String {
    const OP: [&str; 21] = [
        "EG R1", "EG R2", "EG R3", "EG R4", "EG L1", "EG L2", "EG L3", "EG L4", "break point",
        "left depth", "right depth", "left curve", "right curve", "rate scaling", "amp mod sens",
        "key vel sens", "output level", "osc mode", "coarse", "fine", "detune",
    ];
    const GLOBAL: [&str; 19] = [
        "PEG R1", "PEG R2", "PEG R3", "PEG R4", "PEG L1", "PEG L2", "PEG L3", "PEG L4",
        "algorithm", "feedback", "osc key sync", "LFO speed", "LFO delay", "LFO PMD", "LFO AMD",
        "LFO sync", "LFO wave", "pitch mod sens", "transpose",
    ];
    match param {
        0..=125 => format!("OP{} {}", 6 - param / 21, OP[(param % 21) as usize]),
        126..=144 => GLOBAL[(param - 126) as usize].into(),
        145..=154 => format!("name {}", param - 144),
        _ => "operator on/off".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_voice_dump_shape() {
        let syx = Voice::init().to_syx(1).unwrap();
        assert_eq!(syx.len(), 163);
        assert_eq!(&syx[..6], &[0xF0, 0x43, 0x00, 0x00, 0x01, 0x1B]);
        assert_eq!(*syx.last().unwrap(), 0xF7);
        // Data plus checksum sums to 0 mod 128.
        let s: u32 = syx[6..162].iter().map(|&b| b as u32).sum();
        assert_eq!(s % 128, 0);
        assert!(syx[1..162].iter().all(|&b| b < 0x80));
        // OP1 is the last operator block; its output level is 99.
        assert_eq!(syx[6 + 5 * 21 + 16], 99);
        assert_eq!(&syx[6 + 145..6 + 155], b"INIT VOICE");
    }

    #[test]
    fn syx_roundtrip() {
        let mut v = Voice::init();
        v.name = "BELLS".into();
        v.algorithm = 4;
        v.operators[2].freq_coarse = 14;
        let syx = v.to_syx(3).unwrap();
        assert_eq!(syx[2], 2);
        assert_eq!(Voice::from_syx(&syx).unwrap(), v);
    }

    #[test]
    fn bad_checksum_and_range_rejected() {
        let mut syx = Voice::init().to_syx(1).unwrap();
        syx[10] ^= 1;
        assert!(Voice::from_syx(&syx).is_err());
        let mut v = Voice::init();
        v.algorithm = 32;
        assert!(v.to_syx(1).is_err());
    }

    #[test]
    fn bank_roundtrip_and_parse() {
        let mut a = Voice::init();
        a.name = "E.PIANO 1".into();
        a.algorithm = 4;
        a.feedback = 6;
        a.osc_key_sync = 1;
        a.lfo_wave = 4;
        a.pitch_mod_sens = 5;
        a.operators[0].detune = 13;
        a.operators[0].kbd_rate_scaling = 6;
        a.operators[3].key_vel_sens = 7;
        a.operators[3].amp_mod_sens = 3;
        a.operators[5].freq_coarse = 31;
        a.operators[5].osc_mode = 1;
        a.operators[2].kbd_left_curve = 2;
        a.operators[2].kbd_right_curve = 3;
        assert_eq!(Voice::from_vmem(&a.to_vmem()), a);
        let bank = bank_syx(&[a.clone()], 1);
        assert_eq!(bank.len(), BANK_SYX_LEN);
        let vs = parse_syx(&bank).unwrap();
        assert_eq!(vs.len(), 32);
        assert_eq!(vs[0], a);
        assert_eq!(vs[1].name, "INIT VOICE");
        // Two single voices back to back.
        let mut two = a.to_syx(1).unwrap();
        two.extend(Voice::init().to_syx(1).unwrap());
        assert_eq!(parse_syx(&two).unwrap().len(), 2);
        assert!(parse_syx(b"hello").is_err());
        let mut wild = a.clone();
        wild.algorithm = 77;
        wild.operators[0].output_level = 200;
        let c = wild.clamped();
        assert_eq!((c.algorithm, c.operators[0].output_level), (31, 99));
    }

    #[test]
    fn param_change_bytes() {
        // Algorithm (134) = 0b1_0000110 -> group byte 1, low 6.
        assert_eq!(param_change(1, 134, 5).unwrap(), [0xF0, 0x43, 0x10, 0x01, 0x06, 0x05, 0xF7]);
        assert_eq!(param_change(16, 16, 99).unwrap()[2], 0x1F);
        assert!(param_change(1, 134, 40).is_err());
        assert_eq!(param_name(16), "OP6 output level");
        assert_eq!(param_name(121), "OP1 output level");
    }
}
