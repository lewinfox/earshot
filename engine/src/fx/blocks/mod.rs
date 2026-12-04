//! The blocks effects are built from. Each kind lists its parameters
//! ([`BlockKind::params`]) and builds its sound processor ([`BlockKind::build`]);
//! the processor runs on short chunks of interleaved stereo, in place, with its
//! parameters' values for that chunk (after the LEVEL/DEPTH knob has moved them).
//!
//! A block allocates everything when it's built (on the app's thread) and nothing
//! while it runs.
//!
//! To add a block: a module with its `PARAMS` and a [`Block`], a [`BlockKind`]
//! variant, and its line in each of `BlockKind`'s matches. It's in the lab, saved in
//! effects and usable in presets from then on.

mod delay;
mod filter;
mod gate;
mod lfo;
mod modulation;
mod pitch;
mod reverb;
mod roll;
mod tape;
mod tone;

pub use lfo::SHAPES as LFO_SHAPES;

use serde::{Deserialize, Serialize};

use super::BeatClock;
use super::param::ParamDef;

/// Where a chunk is: the unit's clock, and which of the block's frames it is.
pub struct Cx<'a> {
    pub clock: &'a BeatClock,
    /// Frames in the whole block the clock is for, and where in it this chunk starts.
    pub n: usize,
    pub offset: usize,
    /// The unit's length in beats (the ◀ ▶ buttons).
    pub length: f64,
    pub sr: f64,
}

impl Cx<'_> {
    /// The beat (from the grid) at frame `f` of the chunk.
    #[inline]
    pub fn beat(&self, f: usize) -> f64 {
        self.clock.beat(self.offset + f, self.n)
    }

    /// Seconds in `b` of a [`super::param::Unit::Beats`] parameter: that many of the
    /// unit's length.
    #[inline]
    pub fn secs(&self, b: f64) -> f64 {
        b * self.length * self.clock.secs_per_beat
    }

    /// How many of the unit's lengths go by per frame (0 while stopped).
    #[inline]
    pub fn lengths_per_frame(&self) -> f64 {
        self.clock.beats_per_frame / self.length.max(1e-9)
    }
}

/// A block's sound processor.
pub trait Block: Send {
    /// Run on `buf` (interleaved stereo, at most [`super::program::CHUNK`] frames), in
    /// place, with its parameters `p` in its kind's order.
    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx);

    /// Starting from silence: go straight to what `p` asks (an echo's time), without
    /// gliding there.
    fn start(&mut self, _p: &[f64], _cx: &Cx) {}

    /// How many frames of sound it may still put out once its input is silent (an
    /// echo: its delay). What's ringing is over once the output has been silent this
    /// long.
    fn memory(&self) -> usize {
        0
    }

    /// Over and silent: clear what's left (filters' state), ready to start again.
    fn reset(&mut self) {}

    /// The effect is off and silent, and this is the sound going past it. Only for
    /// blocks that need what came before they start (a back spin plays it).
    fn idle(&mut self, _buf: &[f32]) {}

    /// Whether it wants [`Block::idle`].
    fn listens(&self) -> bool {
        false
    }

    /// Take over `old`'s sound (its delay line, its filters), when the effect is
    /// rebuilt with the same block here: the edit doesn't cut what's ringing.
    /// `old` is the same kind.
    fn absorb(&mut self, old: &mut dyn Block);

    /// For [`Block::absorb`].
    fn as_any(&mut self) -> &mut dyn std::any::Any;
}

/// What the effect's longest buffers must hold.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// The longest delay, seconds.
    pub max_delay_secs: f64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_delay_secs: super::MAX_ECHO_SECS,
        }
    }
}

/// Each kind of block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Delay,
    Reverb,
    Gate,
    Filter,
    Flanger,
    Phaser,
    Pitch,
    Roll,
    Tape,
    Crush,
    Drive,
    Eq,
    Pan,
    Noise,
    Oscillator,
}

impl BlockKind {
    pub const ALL: [BlockKind; 15] = [
        BlockKind::Delay,
        BlockKind::Reverb,
        BlockKind::Gate,
        BlockKind::Filter,
        BlockKind::Flanger,
        BlockKind::Phaser,
        BlockKind::Pitch,
        BlockKind::Roll,
        BlockKind::Tape,
        BlockKind::Crush,
        BlockKind::Drive,
        BlockKind::Eq,
        BlockKind::Pan,
        BlockKind::Noise,
        BlockKind::Oscillator,
    ];

    /// As saved ("delay").
    pub fn id(self) -> &'static str {
        match self {
            BlockKind::Delay => "delay",
            BlockKind::Reverb => "reverb",
            BlockKind::Gate => "gate",
            BlockKind::Filter => "filter",
            BlockKind::Flanger => "flanger",
            BlockKind::Phaser => "phaser",
            BlockKind::Pitch => "pitch",
            BlockKind::Roll => "roll",
            BlockKind::Tape => "tape",
            BlockKind::Crush => "crush",
            BlockKind::Drive => "drive",
            BlockKind::Eq => "eq",
            BlockKind::Pan => "pan",
            BlockKind::Noise => "noise",
            BlockKind::Oscillator => "oscillator",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            BlockKind::Delay => "Delay",
            BlockKind::Reverb => "Reverb",
            BlockKind::Gate => "Gate",
            BlockKind::Filter => "Filter",
            BlockKind::Flanger => "Flanger / chorus",
            BlockKind::Phaser => "Phaser",
            BlockKind::Pitch => "Pitch",
            BlockKind::Roll => "Roll",
            BlockKind::Tape => "Tape (brake, spin)",
            BlockKind::Crush => "Crush",
            BlockKind::Drive => "Drive",
            BlockKind::Eq => "EQ",
            BlockKind::Pan => "Pan",
            BlockKind::Noise => "Noise",
            BlockKind::Oscillator => "Oscillator",
        }
    }

    /// What it does, for the lab's guidance.
    pub fn help(self) -> &'static str {
        match self {
            BlockKind::Delay => delay::HELP,
            BlockKind::Reverb => reverb::HELP,
            BlockKind::Gate => gate::HELP,
            BlockKind::Filter => filter::HELP,
            BlockKind::Flanger => modulation::FLANGER_HELP,
            BlockKind::Phaser => modulation::PHASER_HELP,
            BlockKind::Pitch => pitch::PITCH_HELP,
            BlockKind::Roll => roll::HELP,
            BlockKind::Tape => tape::HELP,
            BlockKind::Crush => tone::CRUSH_HELP,
            BlockKind::Drive => tone::DRIVE_HELP,
            BlockKind::Eq => tone::EQ_HELP,
            BlockKind::Pan => tone::PAN_HELP,
            BlockKind::Noise => pitch::NOISE_HELP,
            BlockKind::Oscillator => pitch::OSC_HELP,
        }
    }

    pub fn params(self) -> &'static [ParamDef] {
        match self {
            BlockKind::Delay => &delay::PARAMS,
            BlockKind::Reverb => &reverb::PARAMS,
            BlockKind::Gate => &gate::PARAMS,
            BlockKind::Filter => &filter::PARAMS,
            BlockKind::Flanger => &modulation::FLANGER_PARAMS,
            BlockKind::Phaser => &modulation::PHASER_PARAMS,
            BlockKind::Pitch => &pitch::PITCH_PARAMS,
            BlockKind::Roll => &roll::PARAMS,
            BlockKind::Tape => &tape::PARAMS,
            BlockKind::Crush => &tone::CRUSH_PARAMS,
            BlockKind::Drive => &tone::DRIVE_PARAMS,
            BlockKind::Eq => &tone::EQ_PARAMS,
            BlockKind::Pan => &tone::PAN_PARAMS,
            BlockKind::Noise => &pitch::NOISE_PARAMS,
            BlockKind::Oscillator => &pitch::OSC_PARAMS,
        }
    }

    /// Its parameter `id`'s index.
    pub fn param(self, id: &str) -> Option<usize> {
        self.params().iter().position(|p| p.id == id)
    }

    pub fn build(self, sr: f64, limits: &Limits) -> Box<dyn Block> {
        match self {
            BlockKind::Delay => Box::new(delay::Delay::new(sr, limits.max_delay_secs)),
            BlockKind::Reverb => Box::new(reverb::Reverb::new(sr)),
            BlockKind::Gate => Box::new(gate::Gate::new(sr)),
            BlockKind::Filter => Box::new(filter::Filter::new(sr)),
            BlockKind::Flanger => Box::new(modulation::Flanger::new(sr)),
            BlockKind::Phaser => Box::new(modulation::Phaser::new(sr)),
            BlockKind::Pitch => Box::new(pitch::Pitch::new(sr)),
            BlockKind::Roll => Box::new(roll::Roll::new(sr, limits.max_delay_secs)),
            BlockKind::Tape => Box::new(tape::Tape::new(sr, limits.max_delay_secs)),
            BlockKind::Crush => Box::new(tone::Crush::new(sr)),
            BlockKind::Drive => Box::new(tone::Drive::new(sr)),
            BlockKind::Eq => Box::new(tone::Eq::new(sr)),
            BlockKind::Pan => Box::new(tone::Pan::new(sr)),
            BlockKind::Noise => Box::new(pitch::Noise::new(sr)),
            BlockKind::Oscillator => Box::new(pitch::Osc::new(sr)),
        }
    }
}

/// A one-pole low-pass, per channel, whose cutoff can move.
#[derive(Clone, Copy, Default)]
pub(crate) struct OnePole {
    a: f64,
    hz: f64,
    z: [f64; 2],
}

impl OnePole {
    pub(crate) fn new(hz: f64, sr: f64) -> OnePole {
        let mut f = OnePole::default();
        f.tune(hz, sr);
        f
    }

    /// Move the cutoff (only worked out again when it changes).
    pub(crate) fn tune(&mut self, hz: f64, sr: f64) {
        if hz != self.hz {
            self.hz = hz;
            self.a = 1.0 - (-2.0 * std::f64::consts::PI * hz.min(sr * 0.49) / sr).exp();
        }
    }

    #[inline]
    pub(crate) fn run(&mut self, ch: usize, x: f64) -> f64 {
        self.z[ch] += self.a * (x - self.z[ch]);
        self.z[ch]
    }

    pub(crate) fn reset(&mut self) {
        self.z = [0.0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::{BeatClock, Patch, Program};

    const SR: f64 = 48_000.0;

    /// One block of `kind` (with `params`), all wet, on; `frames` of `input` through
    /// it at 120 BPM; the left channel and the right.
    fn through(
        kind: BlockKind,
        params: &[(&str, f64)],
        frames: usize,
        input: impl Fn(usize) -> f32,
    ) -> (Vec<f32>, Vec<f32>) {
        let mut patch = Patch::new("t");
        let mut b = crate::fx::BlockSpec::new("b", kind);
        for (k, v) in params {
            b.params.insert(k.to_string(), *v);
        }
        patch.blocks.push(b);
        patch.mix.insert("dry".into(), 0.0);
        patch.mix.insert("trail".into(), 0.0);
        let mut p = Program::new(&patch, SR, &Limits::default(), 1, 0.5).unwrap();
        p.set_on(true);
        p.skip_fades();
        let (mut l, mut r) = (vec![], vec![]);
        let bpf = 120.0 / 60.0 / SR;
        for start in (0..frames).step_by(256) {
            let n = 256.min(frames - start);
            let mut buf: Vec<f32> = (0..n).flat_map(|f| [input(start + f); 2]).collect();
            let beat = (start + n) as f64 * bpf;
            p.process(&mut buf, &BeatClock::steady(120.0, beat, SR), 1.0);
            for c in buf.chunks(2) {
                l.push(c[0]);
                r.push(c[1]);
            }
        }
        (l, r)
    }

    fn sine(hz: f32) -> impl Fn(usize) -> f32 {
        move |f| (f as f32 / SR as f32 * hz * std::f32::consts::TAU).sin() * 0.5
    }

    fn rms(v: &[f32]) -> f32 {
        (v.iter().map(|x| x * x).sum::<f32>() / v.len().max(1) as f32).sqrt()
    }

    /// Frequency (Hz) of a steady tone from its upward zero crossings.
    fn frequency(x: &[f32]) -> f64 {
        let ups: Vec<usize> = (1..x.len())
            .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
            .collect();
        (ups.len() - 1) as f64 * SR / (ups[ups.len() - 1] - ups[0]) as f64
    }

    #[test]
    fn a_low_pass_takes_the_highs_off() {
        let n = 24_000;
        let lp = [("mode", 0.0), ("cutoff", 500.0), ("resonance", 0.0)];
        let (low, _) = through(BlockKind::Filter, &lp, n, sine(100.0));
        let (high, _) = through(BlockKind::Filter, &lp, n, sine(8000.0));
        assert!(rms(&low[n / 2..]) > 0.3, "{}", rms(&low[n / 2..]));
        assert!(rms(&high[n / 2..]) < 0.01, "{}", rms(&high[n / 2..]));
        let hp = [("mode", 1.0), ("cutoff", 2000.0), ("resonance", 0.0)];
        let (low, _) = through(BlockKind::Filter, &hp, n, sine(100.0));
        assert!(rms(&low[n / 2..]) < 0.01);
    }

    /// The LFO sweeps the cutoff: a high tone comes and goes once a cycle.
    #[test]
    fn the_filter_sweeps_in_time() {
        let p = [
            ("mode", 0.0),
            ("cutoff", 200.0),
            ("resonance", 0.0),
            ("depth", 7.0),
            ("rate", 1.0),
        ];
        // One cycle a beat (half a second): closed at the beat, open half way.
        let (out, _) = through(BlockKind::Filter, &p, 48_000, sine(4000.0));
        let at = |s: f64| rms(&out[(s * SR) as usize - 480..(s * SR) as usize + 480]);
        assert!(at(0.5) < 0.02, "{}", at(0.5));
        assert!(at(0.75) > 0.2, "{}", at(0.75));
    }

    #[test]
    fn a_reverb_rings_on() {
        let (out, _) = through(BlockKind::Reverb, &[("decay", 2000.0)], 48_000, |f| {
            (f < 2400) as u8 as f32 * 0.5
        });
        assert!(rms(&out[24_000..36_000]) > 1e-3, "a tail half a second on");
        assert!(
            rms(&out[24_000..36_000]) < rms(&out[2400..12_000]),
            "and it's dying"
        );
    }

    #[test]
    fn pitch_shifts_up_an_octave() {
        let (out, _) = through(
            BlockKind::Pitch,
            &[("semitones", 12.0)],
            24_000,
            sine(220.0),
        );
        let hz = frequency(&out[4800..]);
        assert!((hz - 440.0).abs() < 15.0, "{hz}");
    }

    /// A roll plays the first length (half a second) over and over.
    #[test]
    fn a_roll_repeats_its_catch() {
        let (out, _) = through(BlockKind::Roll, &[("length", 1.0)], 72_000, |f| {
            (f as f32 * 0.001).sin()
        });
        for f in [30_000, 40_000] {
            assert!((out[f] - out[f - 24_000]).abs() < 1e-4, "frame {f}");
            assert!(
                (out[f] - (f as f32 * 0.001).sin()).abs() > 1e-3,
                "not live at {f}"
            );
        }
    }

    /// A brake slows to silence; a spin, likewise; the speed mode at 50 % halves the
    /// pitch.
    #[test]
    fn the_tape_brakes_and_spins() {
        let (brake, _) = through(
            BlockKind::Tape,
            &[("mode", 0.0), ("time", 1.0)],
            48_000,
            sine(440.0),
        );
        assert!(rms(&brake[2000..6000]) > 0.2);
        assert!(rms(&brake[30_000..]) < 1e-4, "stopped after its length");
        let (spin, _) = through(
            BlockKind::Tape,
            &[("mode", 1.0), ("time", 1.0)],
            48_000,
            sine(440.0),
        );
        assert!(rms(&spin[30_000..]) < 1e-4);
        let (half, _) = through(
            BlockKind::Tape,
            &[("mode", 2.0), ("speed", 0.5)],
            24_000,
            sine(440.0),
        );
        let hz = frequency(&half[12_000..]);
        assert!((hz - 220.0).abs() < 10.0, "{hz}");
    }

    #[test]
    fn the_oscillator_sounds_on_silence() {
        let (out, _) = through(BlockKind::Oscillator, &[("level", 1.0)], 24_000, |_| 0.0);
        assert!(rms(&out) > 0.02, "{}", rms(&out));
        let (noise, _) = through(BlockKind::Noise, &[("level", 1.0)], 24_000, |_| 0.0);
        assert!(rms(&noise) > 0.02);
    }

    #[test]
    fn crush_quantises() {
        let (out, _) = through(BlockKind::Crush, &[("bits", 2.0)], 4800, sine(100.0));
        let mut levels: Vec<i32> = out.iter().map(|s| (s * 1000.0).round() as i32).collect();
        levels.sort();
        levels.dedup();
        assert!(levels.len() <= 3, "{levels:?}");
    }

    /// A pan swung all the way puts the sound on one side, then the other.
    #[test]
    fn pan_moves_it_across() {
        let p = [("depth", 1.0), ("rate", 1.0), ("shape", 4.0)];
        let (l, r) = through(BlockKind::Pan, &p, 24_000, |_| 0.5);
        // Square: one side for the first half beat, the other for the second.
        assert!(r[3000] > 0.6 && l[3000] < 0.01, "{} {}", l[3000], r[3000]);
        assert!(
            l[18_000] > 0.6 && r[18_000] < 0.01,
            "{} {}",
            l[18_000],
            r[18_000]
        );
    }

    /// Flanger and phaser change the sound (with the dry, they'd notch it).
    #[test]
    fn swirls_move() {
        for kind in [
            BlockKind::Flanger,
            BlockKind::Phaser,
            BlockKind::Drive,
            BlockKind::Eq,
        ] {
            let (out, _) = through(kind, &[("low", 0.0)], 24_000, sine(150.0));
            assert!(out.iter().all(|s| s.is_finite()), "{kind:?}");
        }
        let (eq, _) = through(BlockKind::Eq, &[("low", 0.0)], 24_000, sine(60.0));
        assert!(rms(&eq[12_000..]) < 0.03, "the low killed");
    }

    /// Every kind's parameters have ids of their own, defaults within range, and help.
    #[test]
    fn parameters_are_well_formed() {
        for k in BlockKind::ALL {
            let ps = k.params();
            for (i, p) in ps.iter().enumerate() {
                assert!(!p.help.is_empty(), "{k:?}.{}", p.id);
                assert!(p.min <= p.default && p.default <= p.max, "{k:?}.{}", p.id);
                assert!(ps[..i].iter().all(|o| o.id != p.id), "{k:?}.{}", p.id);
                assert!(!p.log || p.min > 0.0, "{k:?}.{}: log from 0", p.id);
            }
            assert!(!k.help().is_empty());
            let json = serde_json::to_string(&k).unwrap();
            assert_eq!(json, format!("\"{}\"", k.id()));
        }
    }
}
