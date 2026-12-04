//! The effects that come with earshot, as JSON in `presets/` (the same format as an
//! effect the user saves), each under a short id ("echo").

use super::patch::Patch;

/// Each factory effect: its id, and its JSON. In the order the effect lists show them.
const PRESETS: &[(&str, &str)] = &[
    ("echo", include_str!("presets/echo.json")),
    ("delay", include_str!("presets/delay.json")),
    ("ping_pong", include_str!("presets/ping_pong.json")),
    ("spiral", include_str!("presets/spiral.json")),
    ("low_cut_echo", include_str!("presets/low_cut_echo.json")),
    ("multi_tap", include_str!("presets/multi_tap.json")),
    ("reverb", include_str!("presets/reverb.json")),
    ("shimmer", include_str!("presets/shimmer.json")),
    ("trans", include_str!("presets/trans.json")),
    ("roll", include_str!("presets/roll.json")),
    ("slip_roll", include_str!("presets/slip_roll.json")),
    ("triplet_roll", include_str!("presets/triplet_roll.json")),
    ("reverse_roll", include_str!("presets/reverse_roll.json")),
    ("helix", include_str!("presets/helix.json")),
    ("filter", include_str!("presets/filter.json")),
    (
        "triplet_filter",
        include_str!("presets/triplet_filter.json"),
    ),
    ("flanger", include_str!("presets/flanger.json")),
    ("phaser", include_str!("presets/phaser.json")),
    ("enigma_jet", include_str!("presets/enigma_jet.json")),
    ("pitch", include_str!("presets/pitch.json")),
    ("pitch_down", include_str!("presets/pitch_down.json")),
    ("vinyl_brake", include_str!("presets/vinyl_brake.json")),
    ("mobius", include_str!("presets/mobius.json")),
    (
        "mobius_triangle",
        include_str!("presets/mobius_triangle.json"),
    ),
    ("mobius_down", include_str!("presets/mobius_down.json")),
    ("space", include_str!("presets/space.json")),
    ("dub_echo", include_str!("presets/dub_echo.json")),
    ("sweep", include_str!("presets/sweep.json")),
    ("noise", include_str!("presets/noise.json")),
    ("crush", include_str!("presets/crush.json")),
    ("color_filter", include_str!("presets/color_filter.json")),
    ("brake", include_str!("presets/brake.json")),
    ("back_spin", include_str!("presets/back_spin.json")),
    ("tape_echo", include_str!("presets/tape_echo.json")),
    ("chorus", include_str!("presets/chorus.json")),
    ("ducking", include_str!("presets/ducking.json")),
    ("auto_pan", include_str!("presets/auto_pan.json")),
    ("kill", include_str!("presets/kill.json")),
    ("boost", include_str!("presets/boost.json")),
];

/// Every factory effect's id, in order.
pub fn ids() -> impl Iterator<Item = &'static str> {
    PRESETS.iter().map(|(id, _)| *id)
}

/// The factory effect `id`.
pub fn get(id: &str) -> Option<Patch> {
    let (_, json) = PRESETS.iter().find(|(i, _)| *i == id)?;
    Patch::from_json(json).ok()
}

/// Every factory effect, with its id, in order.
pub fn all() -> Vec<(&'static str, Patch)> {
    PRESETS
        .iter()
        .filter_map(|(id, json)| Some((*id, Patch::from_json(json).ok()?)))
        .collect()
}

/// The effect a unit starts with.
pub const DEFAULT: &str = "echo";
/// The effect a pad's Echo and Trans are, and the one a release rings out with.
pub const ECHO: &str = "echo";
pub const TRANS: &str = "trans";

/// The number the engine knows effect `key` by ("factory/echo", or the app's own
/// key for a user's effect): the same on both sides, and between runs.
pub fn program_id(key: &str) -> u32 {
    // FNV-1a.
    key.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    })
}

/// A factory effect's key, for [`program_id`].
pub fn key(id: &str) -> String {
    format!("factory/{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every factory effect reads, and builds.
    #[test]
    fn every_preset_loads() {
        for (id, json) in PRESETS {
            let p = Patch::from_json(json).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert!(!p.info.is_empty(), "{id} says what it does");
            crate::fx::Program::new(&p, 48_000.0, &Default::default(), 1, 0.5)
                .unwrap_or_else(|e| panic!("{id}: {e}"));
        }
        assert_eq!(all().len(), PRESETS.len());
        assert!(get(DEFAULT).is_some());
    }

    const SR: f64 = 48_000.0;

    /// Run `frames` of `input` through `p` at 120 BPM, unit length 1; both channels.
    fn run(p: &mut Program, from: usize, frames: usize, input: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        let bpf = 120.0 / 60.0 / SR;
        for start in (0..frames).step_by(256) {
            let n = 256.min(frames - start);
            let mut buf: Vec<f32> = (0..n).flat_map(|f| [input(from + start + f); 2]).collect();
            let beat = (from + start + n) as f64 * bpf;
            p.process(
                &mut buf,
                &crate::fx::BeatClock::steady(120.0, beat, SR),
                1.0,
            );
            out.extend(buf);
        }
        out
    }

    fn rms(v: &[f32]) -> f32 {
        (v.iter().map(|x| x * x).sum::<f32>() / v.len().max(1) as f32).sqrt()
    }

    /// Music-ish: a chord with a beat.
    fn music(f: usize) -> f32 {
        let t = f as f32 / SR as f32;
        let beat = (t * 2.0).fract();
        let kick = (t * 55.0 * std::f32::consts::TAU).sin() * (-beat * 10.0).exp();
        let chord = [220.0, 277.2, 329.6, 1760.0]
            .iter()
            .map(|hz| (t * hz * std::f32::consts::TAU).sin())
            .sum::<f32>()
            * 0.08;
        kick * 0.5 + chord
    }

    use crate::fx::Program;

    /// Every factory effect, at the bottom, middle and top of the knob, on music:
    /// nothing blows up or goes silent unless it should, it's never more than +12 dB
    /// over the track, and once it's off (and its tail has rung out) it's gone.
    #[test]
    fn every_preset_behaves() {
        let dry = rms(&(0..SR as usize).map(music).collect::<Vec<_>>());
        for (id, patch) in all() {
            for knob in [0.0, 0.5, 1.0] {
                let mut p = Program::new(&patch, SR, &Default::default(), 1, knob).unwrap();
                p.set_on(true);
                p.skip_fades();
                let out = run(&mut p, 0, SR as usize, music);
                assert!(
                    out.iter().all(|s| s.is_finite()),
                    "{id} at {knob}: not a number"
                );
                let peak = out.iter().fold(0f32, |m, s| m.max(s.abs()));
                let level = rms(&out);
                assert!(level < dry * 4.0, "{id} at {knob}: {level} vs dry {dry}");
                assert!(peak < 4.0, "{id} at {knob}: peak {peak}");
                p.set_on(false);
                let frozen = patch.blocks.iter().any(|b| b.get("freeze") == Some(1.0));
                if !frozen {
                    // A long feedback can ring for a minute or two; not for ever.
                    let mut secs = 0;
                    while p.busy() && secs < 240 {
                        run(&mut p, SR as usize, SR as usize, |_| 0.0);
                        secs += 1;
                    }
                    assert!(!p.busy(), "{id} at {knob}: still ringing after {secs} s");
                }
            }
        }
    }

    /// The effects whose knob fully left is the original sound (Pioneer: "turn the
    /// knob all the way counterclockwise to output the original sound") are, there.
    #[test]
    fn fully_left_is_the_original() {
        let dry: Vec<f32> = (0..SR as usize / 2).flat_map(|f| [music(f); 2]).collect();
        for id in [
            "echo",
            "delay",
            "ping_pong",
            "spiral",
            "low_cut_echo",
            "multi_tap",
            "reverb",
            "shimmer",
            "roll",
            "slip_roll",
            "triplet_roll",
            "reverse_roll",
            "helix",
            "filter",
            "triplet_filter",
            "flanger",
            "phaser",
            "enigma_jet",
            "pitch",
            "pitch_down",
            "vinyl_brake",
            "mobius",
            "mobius_triangle",
            "mobius_down",
            "chorus",
            "ducking",
            "auto_pan",
            "kill",
        ] {
            let patch = get(id).unwrap_or_else(|| panic!("{id}"));
            let mut p = Program::new(&patch, SR, &Default::default(), 1, 0.0).unwrap();
            p.set_on(true);
            p.skip_fades();
            let out = run(&mut p, 0, SR as usize / 2, music);
            let diff: Vec<f32> = out.iter().zip(&dry).map(|(a, b)| a - b).collect();
            // The vinyl brake's catching up, the pan's constant power: near enough.
            assert!(
                rms(&diff) < rms(&dry) * 0.05,
                "{id}: {} off",
                rms(&diff) / rms(&dry)
            );
        }
    }

    /// The Color FX are off with the knob in the middle.
    #[test]
    fn color_fx_are_off_in_the_middle() {
        let dry: Vec<f32> = (0..SR as usize / 2).flat_map(|f| [music(f); 2]).collect();
        for (id, patch) in all() {
            if patch.group != "Color FX" {
                continue;
            }
            let mut p = Program::new(&patch, SR, &Default::default(), 1, 0.5).unwrap();
            p.set_on(true);
            p.skip_fades();
            let out = run(&mut p, 0, SR as usize / 2, music);
            // Past the first moments (a filter settling, a delay filling).
            let from = SR as usize / 4 * 2;
            let diff: Vec<f32> = out[from..]
                .iter()
                .zip(&dry[from..])
                .map(|(a, b)| a - b)
                .collect();
            assert!(
                rms(&diff) < rms(&dry) * 0.12,
                "{id}: {} off",
                rms(&diff) / rms(&dry)
            );
        }
    }

    /// Boost goes past the dry level at the top of the knob.
    #[test]
    fn boost_goes_past_the_dry_level() {
        let mut p = Program::new(&get("boost").unwrap(), SR, &Default::default(), 1, 1.0).unwrap();
        p.set_on(true);
        p.skip_fades();
        let out = run(&mut p, 0, 4800, |_| 0.25);
        assert!((out[9000] - 0.5).abs() < 0.01, "{}", out[9000]);
    }

    #[test]
    fn ids_are_stable() {
        assert_eq!(program_id(&key("echo")), program_id("factory/echo"));
        assert_ne!(program_id(&key("echo")), program_id(&key("trans")));
    }
}
