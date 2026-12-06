//! A resonant filter (low-pass, high-pass, band-pass or notch) whose cutoff an LFO can
//! sweep in time with the beat: Filter, Triplet Filter, Sweep, the Color FX filter.

use super::lfo::{self, Lfo};
use super::{Block, Cx};
use crate::fx::param::{ParamDef, Unit};

pub const HELP: &str = "A resonant filter: low-pass keeps what's below the cutoff, \
    high-pass what's above, band-pass a band around it, notch everything but. Sweep \
    moves the cutoff up and down with the LFO, in time with the beat.";

pub const MODES: &[&str] = &["Low-pass", "High-pass", "Band-pass", "Notch"];

const fn all() -> [ParamDef; 9] {
    let l = lfo::params(1.0);
    [
        ParamDef::choice(
            "mode",
            "Type",
            MODES,
            0,
            "Low-pass: takes the highs off (dull, distant). High-pass: takes the lows off \
             (thin). Band-pass: only a band around the cutoff (telephone). Notch: \
             everything but that band (hollow).",
        ),
        ParamDef::new(
            "cutoff",
            "Cutoff",
            Unit::Hz,
            (20.0, 20000.0),
            1000.0,
            "Where the filter bites. Low-pass at 20 kHz or high-pass at 20 Hz lets \
             everything through.",
        )
        .log(),
        ParamDef::new(
            "resonance",
            "Resonance",
            Unit::Percent,
            (0.0, 1.0),
            0.3,
            "A peak at the cutoff: 0 smooth, higher a whistling edge that sings as it \
             sweeps. Near 100 % it rings loudly.",
        ),
        ParamDef::new(
            "depth",
            "Sweep",
            Unit::Plain,
            (-10.0, 10.0),
            0.0,
            "How far the LFO takes the cutoff, in octaves: 4 sweeps it from the cutoff up \
             four octaves and back; -4 down. 0: no sweep.",
        ),
        l[0],
        l[1],
        l[2],
        l[3],
        l[4],
    ]
}

pub const PARAMS: [ParamDef; 9] = all();

const MODE: usize = 0;
const CUTOFF: usize = 1;
const RES: usize = 2;
const DEPTH: usize = 3;
const LFO: usize = 4;

/// A state-variable filter (Simper's), per channel.
#[derive(Clone, Copy, Default)]
struct Svf {
    ic1: f64,
    ic2: f64,
}

impl Svf {
    /// One sample through, at `g` (tan of the cutoff) and `k` (1/Q); the mode's
    /// output.
    #[inline]
    fn run(&mut self, x: f64, g: f64, k: f64, mode: usize) -> f64 {
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        let v3 = x - self.ic2;
        let v1 = a1 * self.ic1 + a2 * v3;
        let v2 = self.ic2 + a2 * self.ic1 + a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        let (low, band) = (v2, v1);
        let high = x - k * band - low;
        match mode {
            0 => low,
            1 => high,
            2 => band * k,
            _ => low + high,
        }
    }
}

pub struct Filter {
    sr: f64,
    svf: [Svf; 2],
    lfo: Lfo,
}

impl Filter {
    pub fn new(sr: f64) -> Filter {
        Filter {
            sr,
            svf: [Svf::default(); 2],
            lfo: Lfo::new(0x5eed),
        }
    }
}

/// `tan(π·hz/sr)`, the filter's `g`, kept below Nyquist.
#[inline]
pub(crate) fn warp(hz: f64, sr: f64) -> f64 {
    (std::f64::consts::PI * hz.clamp(10.0, sr * 0.45) / sr).tan()
}

/// 1/Q from a 0..1 resonance: Q from 0.5 (smooth) to about 25.
#[inline]
pub(crate) fn damping(res: f64) -> f64 {
    2.0 * (1.0 - res.clamp(0.0, 1.0)).powi(2) + 0.04
}

impl Block for Filter {
    fn start(&mut self, _p: &[f64], cx: &Cx) {
        self.lfo.restart(cx);
    }

    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        let mode = p[MODE] as usize;
        let k = damping(p[RES]);
        let sweep = p[DEPTH];
        let lfo_p = &p[LFO..LFO + 5];
        for f in 0..buf.len() / 2 {
            self.lfo.tick(lfo_p, self.sr);
            let w = if sweep != 0.0 {
                self.lfo.at(lfo_p, cx, f)
            } else {
                [0.0; 2]
            };
            for (ch, w) in w.iter().enumerate() {
                let hz = p[CUTOFF] * 2f64.powf(sweep * w);
                let g = warp(hz, self.sr);
                let x = buf[2 * f + ch] as f64;
                buf[2 * f + ch] = self.svf[ch].run(x, g, k, mode) as f32;
            }
        }
    }

    fn memory(&self) -> usize {
        // A ringing resonance dies away within a few tenths of a second.
        (self.sr * 0.2) as usize
    }

    fn reset(&mut self) {
        self.svf = [Svf::default(); 2];
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Filter>() {
            self.svf = old.svf;
            self.lfo = old.lfo;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
