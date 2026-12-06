//! Catch a length of the sound and repeat it: Roll, Slip Roll, Triplet Roll, Reverse
//! Roll, Helix.

use super::{Block, Cx};
use crate::fx::param::{ParamDef, Unit};

pub const HELP: &str = "Records the sound from the moment the effect comes on, for its \
    length, then plays that over and over. Roll keeps the first catch; Slip roll \
    catches again whenever the length changes; Helix keeps layering the new sound in \
    (Hold sets how much of the old stays: 100 % freezes it).";

pub const PARAMS: [ParamDef; 5] = [
    ParamDef::new(
        "length",
        "Length",
        Unit::Beats,
        (1.0 / 32.0, 16.0),
        1.0,
        "How long the caught piece is, as a share of the unit's length: 1/3 for a \
         triplet roll.",
    )
    .log(),
    ParamDef::choice(
        "mode",
        "Mode",
        &["Roll", "Slip roll", "Helix"],
        0,
        "Roll: the first catch repeats until it's off. Slip roll: a new length catches \
         afresh from that moment. Helix: each time round, the new sound is laid over \
         what's there (by Hold).",
    ),
    ParamDef::new(
        "hold",
        "Hold",
        Unit::Percent,
        (0.0, 1.0),
        0.8,
        "Helix only: how much of the loop stays each time round, against the sound \
         coming in. 100 %: frozen; 0: always the live sound, a length late.",
    ),
    ParamDef::toggle(
        "reverse",
        "Reverse",
        false,
        "Play the caught piece backwards (once it's caught).",
    ),
    ParamDef::new(
        "edge",
        "Edge",
        Unit::Ms,
        (0.5, 50.0),
        2.0,
        "Fade at each end of the loop, so the join doesn't click. Longer is smoother \
         but softens the attack.",
    )
    .log(),
];

const LENGTH: usize = 0;
const MODE: usize = 1;
const HOLD: usize = 2;
const REVERSE: usize = 3;
const EDGE: usize = 4;

pub struct Roll {
    sr: f64,
    /// The loop, interleaved stereo.
    buf: Vec<f32>,
    /// The loop's length in frames, and where in it we are (frames since the catch
    /// started; under `len` it's still catching).
    len: usize,
    t: usize,
    /// The length (beats) it was caught at, for Slip roll.
    caught_at: f64,
}

impl Roll {
    pub fn new(sr: f64, max_secs: f64) -> Roll {
        Roll {
            sr,
            buf: vec![0.0; ((max_secs * sr) as usize + 2) * 2],
            len: 1,
            t: 0,
            caught_at: 0.0,
        }
    }

    fn catch(&mut self, p: &[f64], cx: &Cx) {
        let frames = (cx.secs(p[LENGTH]) * self.sr) as usize;
        self.len = frames.clamp(16, self.buf.len() / 2 - 1);
        self.t = 0;
        self.caught_at = p[LENGTH] * cx.length;
    }
}

impl Block for Roll {
    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        let mode = p[MODE] as usize;
        if mode == 1 && (p[LENGTH] * cx.length - self.caught_at).abs() > 1e-9 {
            self.catch(p, cx);
        }
        let edge = ((p[EDGE] / 1000.0 * self.sr) as usize).max(1);
        let hold = p[HOLD] as f32;
        let reverse = p[REVERSE] >= 0.5;
        let len = self.len;
        for f in 0..buf.len() / 2 {
            let x = [buf[2 * f], buf[2 * f + 1]];
            let i = self.t % len;
            let y = if self.t < len {
                // Catching it: it's heard as it is, the first time.
                self.buf[2 * i] = x[0];
                self.buf[2 * i + 1] = x[1];
                x
            } else {
                let at = if reverse { len - 1 - i } else { i };
                let from_edge = i.min(len - 1 - i) as f32;
                let g = (from_edge / edge as f32).min(1.0);
                let y = [self.buf[2 * at] * g, self.buf[2 * at + 1] * g];
                if mode == 2 {
                    // Helix: the new sound laid over the old.
                    for ch in 0..2 {
                        let old = self.buf[2 * i + ch];
                        self.buf[2 * i + ch] = old * hold + x[ch] * (1.0 - hold);
                    }
                }
                y
            };
            buf[2 * f] = y[0];
            buf[2 * f + 1] = y[1];
            self.t += 1;
            if self.t >= 2 * len {
                self.t -= len;
            }
        }
    }

    fn start(&mut self, p: &[f64], cx: &Cx) {
        self.catch(p, cx);
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Roll>()
            && old.buf.len() == self.buf.len()
        {
            std::mem::swap(&mut self.buf, &mut old.buf);
            self.len = old.len;
            self.t = old.t;
            self.caught_at = old.caught_at;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
