//! Keys and scales, mirroring ui/src/music.ts.

pub const KEYS: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

pub fn scale_steps(scale: &str) -> &'static [u8] {
    match scale {
        "major" => &[0, 2, 4, 5, 7, 9, 11],
        "minor" => &[0, 2, 3, 5, 7, 8, 10],
        "dorian" => &[0, 2, 3, 5, 7, 9, 10],
        "phrygian" => &[0, 1, 3, 5, 7, 8, 10],
        "lydian" => &[0, 2, 4, 6, 7, 9, 11],
        "mixolydian" => &[0, 2, 4, 5, 7, 9, 10],
        "locrian" => &[0, 1, 3, 5, 6, 8, 10],
        "harmonic minor" => &[0, 2, 3, 5, 7, 8, 11],
        "melodic minor" => &[0, 2, 3, 5, 7, 9, 11],
        "major pentatonic" => &[0, 2, 4, 7, 9],
        "minor pentatonic" => &[0, 3, 5, 7, 10],
        "blues" => &[0, 3, 5, 6, 7, 10],
        _ => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    }
}

pub fn key_index(key: &str) -> u8 {
    let k = match key {
        "Db" => "C#",
        "Eb" => "D#",
        "Gb" => "F#",
        "Ab" => "G#",
        "Bb" => "A#",
        k => k,
    };
    KEYS.iter().position(|x| *x == k).unwrap_or(0) as u8
}

pub fn in_scale(pitch: u8, key: &str, scale: &str) -> bool {
    let pc = (pitch as i32 - key_index(key) as i32).rem_euclid(12) as u8;
    scale_steps(scale).contains(&pc)
}

/// Nearest pitch in the scale; ties go down.
pub fn snap_to_scale(pitch: u8, key: &str, scale: &str) -> u8 {
    for d in 0..12i32 {
        let down = pitch as i32 - d;
        if down >= 0 && in_scale(down as u8, key, scale) {
            return down as u8;
        }
        let up = pitch as i32 + d;
        if d > 0 && up <= 127 && in_scale(up as u8, key, scale) {
            return up as u8;
        }
    }
    pitch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_like_the_ui() {
        assert_eq!(snap_to_scale(61, "C", "major"), 60);
        assert_eq!(snap_to_scale(66, "C", "major"), 65);
        assert_eq!(snap_to_scale(68, "C", "minor pentatonic"), 67);
        assert!(in_scale(70, "Bb", "major"));
        assert_eq!(snap_to_scale(63, "C", "unknown"), 63);
    }
}
