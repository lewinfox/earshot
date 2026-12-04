//! A reverb (Freeverb: eight combs side by side into four all-passes in a row, per
//! channel, the right a little longer than the left): Reverb, Space, Shimmer. Puts
//! out only the reverb; the mix stage adds the original.

use super::{Block, Cx, OnePole};
use crate::fx::param::{ParamDef, Unit};

pub const HELP: &str = "A room's reflections: puts out only the reverb, which the mix \
    stage adds to the original. Decay is how long it rings; Damping how quickly its \
    highs die; the filters shape what's left.";

pub const PARAMS: [ParamDef; 7] = [
    ParamDef::new(
        "decay",
        "Decay",
        Unit::Ms,
        (100.0, 20000.0),
        2000.0,
        "How long the reverb takes to die away (to -60 dB): a small room is a few \
         hundred ms, a hall two or three seconds, a cave far more.",
    )
    .log(),
    ParamDef::new(
        "damping",
        "Damping",
        Unit::Percent,
        (0.0, 0.95),
        0.2,
        "How quickly the highs die compared with the rest: 0 bright and metallic, high \
         dark and soft, like a room full of curtains.",
    ),
    ParamDef::new(
        "pre_delay",
        "Pre-delay",
        Unit::Ms,
        (0.0, 250.0),
        0.0,
        "A gap before the reverb starts: keeps the original clear of it, and makes the \
         space feel bigger.",
    ),
    ParamDef::new(
        "width",
        "Width",
        Unit::Percent,
        (0.0, 1.0),
        1.0,
        "0: the reverb in the middle; 100 %: spread wide, left and right different.",
    ),
    ParamDef::new(
        "low_cut",
        "Low cut",
        Unit::Hz,
        (20.0, 2000.0),
        20.0,
        "Takes the lows off the reverb, so it doesn't muddy the bass. 20 Hz: off.",
    )
    .log(),
    ParamDef::new(
        "high_cut",
        "High cut",
        Unit::Hz,
        (500.0, 20000.0),
        20000.0,
        "Takes the highs off the reverb (Pioneer's X-PAD on Reverb sets a filter like \
         this). 20 kHz: off.",
    )
    .log(),
    ParamDef::toggle(
        "freeze",
        "Freeze",
        false,
        "Hold the reverb as it is, ringing forever, and take nothing more in.",
    ),
];

const DECAY: usize = 0;
const DAMPING: usize = 1;
const PRE: usize = 2;
const WIDTH: usize = 3;
const LOW_CUT: usize = 4;
const HIGH_CUT: usize = 5;
const FREEZE: usize = 6;

/// The combs' and all-passes' lengths, in samples at 44.1 kHz, and how far the right
/// channel's are from the left's (Freeverb's tuning).
const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const STEREO_SPREAD: usize = 23;
/// How much of the input goes in (Freeverb's fixed gain).
const SEND: f32 = 0.015;
const ALLPASS_FEEDBACK: f32 = 0.5;
/// The longest pre-delay, seconds.
const MAX_PRE_SECS: f64 = 0.25;

struct Comb {
    buf: Vec<f32>,
    pos: usize,
    feedback: f32,
    low: f32,
}

impl Comb {
    #[inline]
    fn run(&mut self, x: f32, damp: f32) -> f32 {
        let out = self.buf[self.pos];
        self.low = out + (self.low - out) * damp;
        self.buf[self.pos] = x + self.low * self.feedback;
        self.pos = (self.pos + 1) % self.buf.len();
        out
    }
}

struct Allpass {
    buf: Vec<f32>,
    pos: usize,
}

impl Allpass {
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let delayed = self.buf[self.pos];
        self.buf[self.pos] = x + delayed * ALLPASS_FEEDBACK;
        self.pos = (self.pos + 1) % self.buf.len();
        delayed - x
    }
}

pub struct Reverb {
    sr: f64,
    combs: [Vec<Comb>; 2],
    allpasses: [Vec<Allpass>; 2],
    /// The pre-delay line (mono) and its write head.
    pre: Vec<f32>,
    pre_pos: usize,
    /// The decay the combs' feedback was last worked out for (and frozen or not).
    tuned: (f64, bool),
    low_cut: OnePole,
    high_cut: OnePole,
}

impl Reverb {
    pub fn new(sr: f64) -> Reverb {
        let len = |n: usize, ch: usize| {
            (((n + ch * STEREO_SPREAD) as f64 * sr / 44_100.0) as usize).max(1)
        };
        Reverb {
            sr,
            combs: [0, 1].map(|ch| {
                COMBS
                    .iter()
                    .map(|&n| Comb {
                        buf: vec![0.0; len(n, ch)],
                        pos: 0,
                        feedback: 0.0,
                        low: 0.0,
                    })
                    .collect()
            }),
            allpasses: [0, 1].map(|ch| {
                ALLPASSES
                    .iter()
                    .map(|&n| Allpass {
                        buf: vec![0.0; len(n, ch)],
                        pos: 0,
                    })
                    .collect()
            }),
            pre: vec![0.0; (MAX_PRE_SECS * sr) as usize + 2],
            pre_pos: 0,
            tuned: (0.0, false),
            low_cut: OnePole::new(20.0, sr),
            high_cut: OnePole::new(20000.0, sr),
        }
    }

    /// Set the combs' feedback for a tail `ms` long (to -60 dB), or to hold forever.
    fn tune(&mut self, ms: f64, freeze: bool) {
        if self.tuned == (ms, freeze) {
            return;
        }
        self.tuned = (ms, freeze);
        for comb in self.combs.iter_mut().flatten() {
            comb.feedback = if freeze {
                1.0
            } else {
                // Once round a comb is this much of the way down the tail.
                let round = comb.buf.len() as f64 / (ms / 1000.0 * self.sr);
                10f64.powf(-3.0 * round) as f32
            };
        }
    }
}

impl Block for Reverb {
    fn process(&mut self, buf: &mut [f32], p: &[f64], _cx: &Cx) {
        let freeze = p[FREEZE] >= 0.5;
        self.tune(p[DECAY], freeze);
        // Frozen, the combs don't lose their highs either.
        let damp = if freeze { 0.0 } else { p[DAMPING] as f32 };
        let pre = ((p[PRE] / 1000.0 * self.sr) as usize).min(self.pre.len() - 1);
        let (low, high) = (
            p[LOW_CUT] > PARAMS[LOW_CUT].min,
            p[HIGH_CUT] < PARAMS[HIGH_CUT].max,
        );
        self.low_cut.tune(p[LOW_CUT], self.sr);
        self.high_cut.tune(p[HIGH_CUT], self.sr);
        let width = p[WIDTH] as f32;
        let n = self.pre.len();
        for f in 0..buf.len() / 2 {
            let x = if freeze {
                0.0
            } else {
                (buf[2 * f] + buf[2 * f + 1]) * SEND
            };
            self.pre[self.pre_pos] = x;
            let x = self.pre[(self.pre_pos + n - pre) % n];
            self.pre_pos = (self.pre_pos + 1) % n;
            let mut out = [0f32; 2];
            for (ch, o) in out.iter_mut().enumerate() {
                let mut wet = 0.0;
                for comb in &mut self.combs[ch] {
                    wet += comb.run(x, damp);
                }
                for allpass in &mut self.allpasses[ch] {
                    wet = allpass.run(wet);
                }
                *o = wet;
            }
            // Width: each side mixed towards the middle.
            let mid = (out[0] + out[1]) * 0.5;
            for ch in 0..2 {
                let mut s = (mid + (out[ch] - mid) * width) as f64;
                if high {
                    s = self.high_cut.run(ch, s);
                }
                if low {
                    s -= self.low_cut.run(ch, s);
                }
                buf[2 * f + ch] = s as f32;
            }
        }
    }

    fn memory(&self) -> usize {
        if self.tuned.1 {
            usize::MAX / 4
        } else {
            (self.tuned.0 / 1000.0 * self.sr) as usize + self.pre.len()
        }
    }

    fn reset(&mut self) {
        for comb in self.combs.iter_mut().flatten() {
            comb.buf.fill(0.0);
            comb.low = 0.0;
        }
        for allpass in self.allpasses.iter_mut().flatten() {
            allpass.buf.fill(0.0);
        }
        self.pre.fill(0.0);
        self.low_cut.reset();
        self.high_cut.reset();
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Reverb>() {
            std::mem::swap(&mut self.combs, &mut old.combs);
            std::mem::swap(&mut self.allpasses, &mut old.allpasses);
            std::mem::swap(&mut self.pre, &mut old.pre);
            self.pre_pos = old.pre_pos;
            self.tuned = (0.0, false);
            self.low_cut = old.low_cut;
            self.high_cut = old.high_cut;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
