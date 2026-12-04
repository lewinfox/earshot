//! The low-frequency oscillator blocks share: a wave in time with the beat (or at a
//! set rate), for sweeping a filter, a flanger's delay, a pan.
//!
//! A block with an LFO puts [`params`] among its own and reads them back with
//! [`Lfo::at`].

use super::Cx;
use crate::fx::param::{ParamDef, Unit};

pub const SHAPES: &[&str] = &["Sine", "Triangle", "Saw up", "Saw down", "Square", "Random"];

/// An LFO's five parameters (`rate`, `sync`, `rate_hz`, `shape`, `spread`), for a
/// block's own list, its cycle `rate` lengths by default.
pub const fn params(rate: f64) -> [ParamDef; 5] {
    [
        ParamDef::new(
            "rate",
            "Cycle",
            Unit::Beats,
            (1.0 / 16.0, 64.0),
            rate,
            "How long one sweep takes, as a share of the unit's length (the ◀ ▶ \
             buttons): 1 sweeps once per length, 4 once every four.",
        )
        .log(),
        ParamDef::choice(
            "sync",
            "Timing",
            &["Free", "Beat grid", "From start"],
            1,
            "Beat grid: the sweep follows the track's beats (Cycle), each cycle on the \
             grid. From start: Cycle long, but starting from the top whenever the effect \
             comes on. Free: at Rate (Hz), whatever the tempo.",
        ),
        ParamDef::new(
            "rate_hz",
            "Rate (Hz)",
            Unit::Hz,
            (0.01, 20.0),
            0.5,
            "Sweeps per second with Timing on Free.",
        )
        .log(),
        ParamDef::choice(
            "shape",
            "Wave",
            SHAPES,
            0,
            "The sweep's shape. Sine and Triangle go back and forth; Saw up rises and \
             snaps back, Saw down falls; Square jumps between the ends; Random jumps to \
             a new place each cycle.",
        ),
        ParamDef::new(
            "spread",
            "Stereo",
            Unit::Percent,
            (0.0, 1.0),
            0.0,
            "How far apart the left and right sweeps are: 0 together, 50 % opposite \
             (the sound moves across).",
        ),
    ]
}

/// The LFO's state: its own phase while it runs free, and its random values.
#[derive(Clone, Copy, Default)]
pub struct Lfo {
    free: f64,
    /// The beat it started on (for "From start").
    start: f64,
    seed: u32,
    cycle: i64,
    held: [f64; 2],
}

impl Lfo {
    pub fn new(seed: u32) -> Lfo {
        Lfo {
            seed: seed | 1,
            cycle: i64::MIN,
            ..Lfo::default()
        }
    }

    /// Starting now (the block is starting): "From start" counts from here, and a free
    /// one starts at the top.
    pub fn restart(&mut self, cx: &Cx) {
        self.start = cx.beat(0);
        self.free = 0.0;
    }

    /// Step the free-running phase on by one frame (call once a frame, before `at`).
    #[inline]
    pub fn tick(&mut self, p: &[f64], sr: f64) {
        self.free = (self.free + p[2] / sr).fract();
    }

    /// Where both sides' waves are (0..1) at frame `f` of the chunk, with the LFO's
    /// parameters `p` (its five, in order).
    #[inline]
    pub fn at(&mut self, p: &[f64], cx: &Cx, f: usize) -> [f64; 2] {
        let cycle = (p[0] * cx.length).max(1e-9);
        let pos = match p[1] as usize {
            0 => self.free,
            1 => cx.beat(f) / cycle,
            _ => (cx.beat(f) - self.start) / cycle,
        };
        let spread = p[4];
        [self.wave(pos, p[3], 0), self.wave(pos + spread, p[3], 1)]
    }

    #[inline]
    fn wave(&mut self, pos: f64, shape: f64, ch: usize) -> f64 {
        let ph = pos.rem_euclid(1.0);
        match shape as usize {
            0 => 0.5 - 0.5 * (std::f64::consts::TAU * ph).cos(),
            1 => 1.0 - (2.0 * ph - 1.0).abs(),
            2 => ph,
            3 => 1.0 - ph,
            4 => (ph < 0.5) as u8 as f64,
            _ => {
                // A new value each cycle (per side), the same until the next.
                let cycle = pos.floor() as i64;
                if cycle != self.cycle {
                    self.cycle = cycle;
                    for h in &mut self.held {
                        self.seed ^= self.seed << 13;
                        self.seed ^= self.seed >> 17;
                        self.seed ^= self.seed << 5;
                        *h = self.seed as f64 / u32::MAX as f64;
                    }
                }
                self.held[ch]
            }
        }
    }
}
