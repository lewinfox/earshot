//! Camelot keys: parsing, naming and moving round the wheel.

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Camelot {
    pub n: u8, // 1..12
    pub minor: bool,
}

const MAJOR_BY_PITCH: [u8; 12] = [8, 3, 10, 5, 12, 7, 2, 9, 4, 11, 6, 1]; // C, Db, D …

/// Parse "8A", "Am", "C#m", "Ebmin", "F#" or "F# major".
pub fn parse_key(raw: &str) -> Option<Camelot> {
    let s = raw.trim();
    if let Some(letter) = s
        .chars()
        .last()
        .filter(|c| matches!(c, 'A' | 'B' | 'a' | 'b'))
        && let Ok(n) = s[..s.len() - 1].trim().parse::<u8>()
    {
        return (1..=12).contains(&n).then_some(Camelot {
            n,
            minor: letter.eq_ignore_ascii_case(&'a'),
        });
    }
    let mut chars = s.chars();
    let note = chars.next()?.to_ascii_uppercase();
    let mut pitch: i32 = match note {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest: String = chars.collect();
    let mut rest = rest.as_str();
    if let Some(r) = rest.strip_prefix('#').or_else(|| rest.strip_prefix('♯')) {
        pitch += 1;
        rest = r;
    } else if let Some(r) = rest.strip_prefix('b').or_else(|| rest.strip_prefix('♭')) {
        pitch -= 1;
        rest = r;
    }
    let rest = rest.trim().to_lowercase();
    let minor = match rest.as_str() {
        "" | "maj" | "major" => false,
        "m" | "min" | "minor" => true,
        _ => return None,
    };
    // A minor key's Camelot number is that of its relative major (3 semitones up).
    let n = MAJOR_BY_PITCH[((pitch + if minor { 3 } else { 0 }).rem_euclid(12)) as usize];
    Some(Camelot { n, minor })
}

/// The tonic's pitch class, 0 (C) to 11 (B): what `tracks.key_pc` holds, with
/// `minor` in `tracks.key_minor`.
pub fn pitch_class(k: Camelot) -> u8 {
    let major = MAJOR_BY_PITCH
        .iter()
        .position(|&n| n == k.n)
        .expect("a Camelot number is 1..12") as u8;
    // A minor key's tonic is 3 semitones below its relative major's.
    if k.minor { (major + 9) % 12 } else { major }
}

/// The key with this tonic (pitch class 0-11) and mode.
pub fn from_pitch_class(pc: u8, minor: bool) -> Camelot {
    let pc = pc % 12 + if minor { 3 } else { 0 };
    Camelot {
        n: MAJOR_BY_PITCH[(pc % 12) as usize],
        minor,
    }
}

/// What analysis found a track's key to be, as its `track_features` hold it
/// (`key_pc`, `key_minor`), as a key.
pub fn analysed(pc: f64, minor: f64) -> Option<Camelot> {
    (0.0..12.0)
        .contains(&pc)
        .then(|| from_pitch_class(pc as u8, minor != 0.0))
}

/// The features a key found by analysis is saved as (`earshot_audio::key`).
pub fn features(k: &earshot_engine::key::Key) -> [(&'static str, f64); 3] {
    [
        ("key_pc", k.tonic as f64),
        ("key_minor", k.minor as u8 as f64),
        ("key_confidence", k.confidence),
    ]
}

pub fn key_name(k: Camelot) -> String {
    format!("{}{}", k.n, if k.minor { "A" } else { "B" })
}

/// Its name in letters: "Am", "Eb".
pub fn musical_name(k: Camelot) -> String {
    const NAMES: [&str; 12] = [
        "C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B",
    ];
    format!(
        "{}{}",
        NAMES[pitch_class(k) as usize],
        if k.minor { "m" } else { "" }
    )
}

/// Shift a key by semitones: each semitone is 7 steps round the wheel.
pub fn transpose(k: Camelot, semitones: i32) -> Camelot {
    Camelot {
        n: ((k.n as i32 - 1 + semitones * 7).rem_euclid(12) + 1) as u8,
        minor: k.minor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(parse_key("8A"), Some(Camelot { n: 8, minor: true }));
        assert_eq!(parse_key("Am"), Some(Camelot { n: 8, minor: true }));
        assert_eq!(parse_key("C"), Some(Camelot { n: 8, minor: false }));
        assert_eq!(parse_key("F#m"), Some(Camelot { n: 11, minor: true }));
        assert_eq!(parse_key("Ebmin"), Some(Camelot { n: 2, minor: true }));
    }

    #[test]
    fn pitch_classes() {
        let k = |s| parse_key(s).unwrap();
        assert_eq!(pitch_class(k("C")), 0);
        assert_eq!(pitch_class(k("Am")), 9);
        assert_eq!(pitch_class(k("F#m")), 6);
        assert_eq!(pitch_class(k("Bb")), 10);
        for n in 1..=12 {
            for minor in [false, true] {
                let c = Camelot { n, minor };
                assert_eq!(from_pitch_class(pitch_class(c), minor), c);
            }
        }
    }

    #[test]
    fn wheel() {
        let k = |s| parse_key(s).unwrap();
        assert_eq!(transpose(k("8A"), 1), k("3A")); // Am up a semitone is Bbm
        assert_eq!(transpose(k("8A"), -1), k("1A"));
    }
}
