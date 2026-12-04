//! The volume moved in time with the beat: open for the first part of each cycle,
//! down for the rest. Trans is built on it.

use super::{Block, Cx};
use crate::dsp::{self, Smoothed};
use crate::fx::param::{ParamDef, Unit};

pub const HELP: &str = "Turns the sound down and back up in time with the beat: open \
    for the first part of each cycle, down for the rest. Soft, it swells and dips; \
    hard, it chops.";

pub const PARAMS: [ParamDef; 5] = [
    ParamDef::new(
        "time",
        "Cycle",
        Unit::Beats,
        (1.0 / 16.0, 16.0),
        1.0,
        "How long one open-and-down cycle is, as a share of the unit's length.",
    )
    .log(),
    ParamDef::new(
        "depth",
        "Depth",
        Unit::Percent,
        (0.0, 1.0),
        1.0,
        "How far the volume comes down: 100 % to silence, 50 % to half.",
    ),
    ParamDef::new(
        "soft",
        "Softness",
        Unit::Plain,
        (0.01, 0.7),
        0.01,
        "The wave's shape: 0.01 is a square (a hard chop), 0.7 nearly a sine (a smooth \
         swell and dip).",
    )
    .log(),
    ParamDef::new(
        "duty",
        "Open",
        Unit::Percent,
        (0.05, 0.95),
        0.5,
        "How much of each cycle is open: 50 % half and half; less for short stabs.",
    ),
    ParamDef::new(
        "edge",
        "Edge",
        Unit::Ms,
        (0.1, 50.0),
        1.5,
        "How long each cut takes to open or close. Very short clicks; longer is \
         gentler.",
    )
    .log(),
];

const TIME: usize = 0;
const DEPTH: usize = 1;
const SOFT: usize = 2;
const DUTY: usize = 3;
const EDGE: usize = 4;

pub struct Gate {
    sr: f64,
    /// The gain, easing between open and down.
    gain: Smoothed,
    edge_ms: f64,
    edge: f64,
}

impl Gate {
    pub fn new(sr: f64) -> Gate {
        Gate {
            sr,
            gain: Smoothed::new(1.0),
            edge_ms: 0.0,
            edge: 1.0,
        }
    }
}

impl Block for Gate {
    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        if p[EDGE] != self.edge_ms {
            self.edge_ms = p[EDGE];
            self.edge = dsp::ease_per_sample(p[EDGE] / 1000.0, self.sr);
        }
        let cycle = p[TIME] * cx.length;
        let (depth, smooth, duty) = (p[DEPTH], p[SOFT], p[DUTY]);
        let norm = 2.0 * (1.0 / smooth).atan();
        for f in 0..buf.len() / 2 {
            let phase = (cx.beat(f) / cycle).rem_euclid(1.0);
            // The open part takes the first half of the wave, the rest the second.
            let phase = if phase < duty {
                0.5 * phase / duty
            } else {
                0.5 + 0.5 * (phase - duty) / (1.0 - duty)
            };
            // -0.5 (down) to 0.5 (up): a sine pushed towards a square. (Mixxx's
            // Tremolo's "smooth".)
            let wave = (std::f64::consts::TAU * phase).sin();
            let up = (wave / smooth).atan() / norm;
            self.gain.target = 1.0 - depth * (0.5 - up);
            let g = self.gain.next(self.edge) as f32;
            buf[2 * f] *= g;
            buf[2 * f + 1] *= g;
        }
    }

    fn reset(&mut self) {
        self.gain = Smoothed::new(1.0);
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Gate>() {
            self.gain = old.gain;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
