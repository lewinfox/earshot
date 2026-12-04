//! A pitch shifter (two read heads sliding through a short delay, crossfaded), and
//! the generators: white noise through a filter, and an oscillator that rises (or
//! falls) forever in time with the beat (a Shepard tone: Mobius).

use super::filter::{damping, warp};
use super::{Block, Cx};
use crate::fx::param::{ParamDef, Unit};

// ---- pitch ----------------------------------------------------------------------------

pub const PITCH_HELP: &str = "Raises or lowers the pitch without changing the tempo \
    (Pioneer's Pitch: -50 % to +100 %, about an octave down to an octave up). A \
    little grainy, like any real-time shifter: a longer Window is smoother on pads, \
    a shorter one tighter on drums.";

pub const PITCH_PARAMS: [ParamDef; 3] = [
    ParamDef::new(
        "semitones",
        "Pitch",
        Unit::Semitones,
        (-24.0, 24.0),
        0.0,
        "How far, in semitones: 12 is an octave up (Pioneer's +100 %), -12 an octave \
         down (-50 %), 7 a fifth.",
    ),
    ParamDef::new(
        "cents",
        "Fine",
        Unit::Plain,
        (-100.0, 100.0),
        0.0,
        "Fine tuning, in cents (hundredths of a semitone). A few cents up on one side \
         and down on the other thickens the sound.",
    ),
    ParamDef::new(
        "window",
        "Window",
        Unit::Ms,
        (10.0, 200.0),
        60.0,
        "The length of the grains it's cut into.",
    )
    .log(),
];

pub struct Pitch {
    sr: f64,
    line: Vec<[f32; 2]>,
    write: usize,
    /// The first head's distance behind the write head, as a share of the window.
    phase: f64,
}

/// The longest window, seconds (with room).
const MAX_WINDOW_SECS: f64 = 0.21;

impl Pitch {
    pub fn new(sr: f64) -> Pitch {
        Pitch {
            sr,
            line: vec![[0.0; 2]; (MAX_WINDOW_SECS * sr) as usize + 4],
            write: 0,
            phase: 0.0,
        }
    }

    #[inline]
    fn read(&self, back: f64, ch: usize) -> f32 {
        let n = self.line.len();
        let whole = back.floor() as usize;
        let frac = (back - back.floor()) as f32;
        let i0 = (self.write + n - 1 - whole.min(n - 3)) % n;
        let i1 = (i0 + n - 1) % n;
        let (a, b) = (self.line[i0][ch], self.line[i1][ch]);
        a + (b - a) * frac
    }
}

impl Block for Pitch {
    fn process(&mut self, buf: &mut [f32], p: &[f64], _cx: &Cx) {
        let ratio = 2f64.powf((p[0] + p[1] / 100.0) / 12.0);
        let window = (p[2] / 1000.0 * self.sr).max(16.0);
        // The heads fall behind (or catch up) by 1 - ratio frames a frame.
        let step = (1.0 - ratio) / window;
        for f in 0..buf.len() / 2 {
            self.line[self.write] = [buf[2 * f], buf[2 * f + 1]];
            self.write = (self.write + 1) % self.line.len();
            self.phase = (self.phase + step).rem_euclid(1.0);
            let ph2 = (self.phase + 0.5) % 1.0;
            // Each head is loudest half way through its sweep, silent where it jumps.
            let g1 = (std::f64::consts::PI * self.phase).sin().powi(2) as f32;
            let g2 = (std::f64::consts::PI * ph2).sin().powi(2) as f32;
            for ch in 0..2 {
                let a = self.read(self.phase * window, ch);
                let b = self.read(ph2 * window, ch);
                buf[2 * f + ch] = a * g1 + b * g2;
            }
        }
    }

    fn memory(&self) -> usize {
        self.line.len()
    }

    fn reset(&mut self) {
        self.line.fill([0.0; 2]);
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Pitch>() {
            std::mem::swap(&mut self.line, &mut old.line);
            self.write = old.write;
            self.phase = old.phase;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---- noise ----------------------------------------------------------------------------

pub const NOISE_HELP: &str = "Adds white noise, through its own filter, to the sound \
    passing through: Pioneer's Noise. Sweep the filter's cutoff with the knob for a \
    riser (up) or a wash falling away (down).";

pub const NOISE_PARAMS: [ParamDef; 4] = [
    ParamDef::new(
        "level",
        "Level",
        Unit::Gain,
        (0.0, 1.0),
        0.25,
        "How loud the noise is (the sound passing through stays as it is).",
    ),
    ParamDef::choice(
        "mode",
        "Filter",
        &["Low-pass", "High-pass", "Band-pass"],
        1,
        "The noise's filter: high-pass leaves a hiss, low-pass a rumble.",
    ),
    ParamDef::new(
        "cutoff",
        "Cutoff",
        Unit::Hz,
        (20.0, 20000.0),
        2000.0,
        "Where the noise's filter bites.",
    )
    .log(),
    ParamDef::new(
        "resonance",
        "Resonance",
        Unit::Percent,
        (0.0, 1.0),
        0.3,
        "A peak at the cutoff: a whistle that sweeps with it.",
    ),
];

pub struct Noise {
    sr: f64,
    seed: u32,
    svf: [(f64, f64); 2],
}

impl Noise {
    pub fn new(sr: f64) -> Noise {
        Noise {
            sr,
            seed: 0x1234_5678,
            svf: [(0.0, 0.0); 2],
        }
    }

    #[inline]
    fn white(&mut self) -> f64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        self.seed as f64 / u32::MAX as f64 * 2.0 - 1.0
    }
}

impl Block for Noise {
    fn process(&mut self, buf: &mut [f32], p: &[f64], _cx: &Cx) {
        let (level, mode) = (p[0], p[1] as usize);
        let g = warp(p[2], self.sr);
        let k = damping(p[3]);
        let a1 = 1.0 / (1.0 + g * (g + k));
        let (a2, a3) = (g * a1, g * g * a1);
        for f in 0..buf.len() / 2 {
            for ch in 0..2 {
                let x = self.white() * 0.5;
                let (ic1, ic2) = &mut self.svf[ch];
                let v3 = x - *ic2;
                let v1 = a1 * *ic1 + a2 * v3;
                let v2 = *ic2 + a2 * *ic1 + a3 * v3;
                *ic1 = 2.0 * v1 - *ic1;
                *ic2 = 2.0 * v2 - *ic2;
                let y = match mode {
                    0 => v2,
                    1 => x - k * v1 - v2,
                    _ => v1 * k,
                };
                buf[2 * f + ch] += (y * level) as f32;
            }
        }
    }

    fn reset(&mut self) {
        self.svf = [(0.0, 0.0); 2];
    }

    fn absorb(&mut self, _old: &mut dyn Block) {}

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---- oscillator ------------------------------------------------------------------------

pub const OSC_HELP: &str = "Adds a tone that rises (or falls) forever in time with the \
    beat, one octave per cycle: a Shepard tone, as Pioneer's Mobius. It sounds even \
    with nothing playing.";

pub const OSC_PARAMS: [ParamDef; 5] = [
    ParamDef::new(
        "level",
        "Level",
        Unit::Gain,
        (0.0, 1.0),
        0.2,
        "How loud the tone is (Mobius' LEVEL/DEPTH: the oscillator's volume).",
    ),
    ParamDef::new(
        "rate",
        "Cycle",
        Unit::Beats,
        (1.0 / 16.0, 64.0),
        4.0,
        "How long it takes to climb an octave, as a share of the unit's length.",
    )
    .log(),
    ParamDef::choice(
        "direction",
        "Direction",
        &["Up", "Down"],
        0,
        "Rising forever, or falling forever (Pioneer's negative beat values).",
    ),
    ParamDef::choice(
        "wave",
        "Wave",
        &["Sine", "Triangle", "Saw"],
        2,
        "The tone's colour: sine pure, triangle soft, saw bright and buzzy.",
    ),
    ParamDef::new(
        "pitch",
        "Pitch",
        Unit::Hz,
        (30.0, 1000.0),
        110.0,
        "The middle of the climb: the tone is loudest around here.",
    )
    .log(),
];

/// Octaves the tone spans (one voice in each).
const VOICES: usize = 7;

pub struct Osc {
    sr: f64,
    phases: [f64; VOICES],
}

impl Osc {
    pub fn new(sr: f64) -> Osc {
        Osc {
            sr,
            phases: [0.0; VOICES],
        }
    }
}

impl Block for Osc {
    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        let (level, wave, centre) = (p[0], p[3] as usize, p[4]);
        let down = p[2] >= 0.5;
        let low = centre / 2f64.powi(VOICES as i32 / 2);
        for f in 0..buf.len() / 2 {
            // How far through the climb (0..1): the voices all move up an octave.
            let mut climb = (cx.beat(f) / (p[1] * cx.length).max(1e-9)).rem_euclid(1.0);
            if down {
                climb = 1.0 - climb;
            }
            let mut s = 0.0;
            for (v, ph) in self.phases.iter_mut().enumerate() {
                let oct = v as f64 + climb;
                let hz = low * 2f64.powf(oct);
                *ph = (*ph + hz / self.sr).fract();
                // Loud in the middle of the span, silent at its ends.
                let x = oct / VOICES as f64;
                let g = (std::f64::consts::PI * x).sin().powi(2);
                let y = match wave {
                    0 => (std::f64::consts::TAU * *ph).sin(),
                    1 => 1.0 - 4.0 * (*ph - 0.5).abs(),
                    _ => 2.0 * *ph - 1.0,
                };
                s += y * g;
            }
            let s = (s * level * 0.3) as f32;
            buf[2 * f] += s;
            buf[2 * f + 1] += s;
        }
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Osc>() {
            self.phases = old.phases;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
