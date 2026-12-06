//! A delay line with feedback, in time with the beat (or in milliseconds): Echo,
//! Delay, Ping Pong, Spiral and the rest are built on it. It puts out only the
//! repeats; the mix stage adds the original.

use super::{Block, Cx, OnePole};
use crate::dsp::{self, Smoothed};
use crate::fx::param::{ParamDef, Unit};

pub const HELP: &str = "Plays what goes in back later, and again, each repeat quieter by \
    Feedback. Puts out only the repeats: the mix stage adds the original. The filters \
    in the feedback loop take the lows and highs off each time round, like tape.";

pub const PARAMS: [ParamDef; 8] = [
    ParamDef::new(
        "time",
        "Time",
        Unit::Beats,
        (1.0 / 16.0, 16.0),
        1.0,
        "How far apart the repeats are, as a share of the unit's length (1: the length \
         the ◀ ▶ buttons set; 0.75 for a dotted echo at 1/2 and ×1.5…).",
    )
    .log(),
    ParamDef::toggle(
        "sync",
        "Beat sync",
        true,
        "On: Time follows the beat. Off: Time (ms) sets it, whatever the tempo.",
    ),
    ParamDef::new(
        "time_ms",
        "Time (ms)",
        Unit::Ms,
        (1.0, 4000.0),
        500.0,
        "How far apart the repeats are with Beat sync off (Pioneer's TIME: 1 to 4000 ms).",
    )
    .log(),
    ParamDef::new(
        "feedback",
        "Feedback",
        Unit::Percent,
        (0.0, 1.0),
        0.6,
        "How much of each repeat goes round again. 0: one repeat (Pioneer's Delay); \
         60 %: a few; near 100 %: on and on (what's lost is only what the filters take).",
    ),
    ParamDef::new(
        "low_cut",
        "Low cut",
        Unit::Hz,
        (20.0, 2000.0),
        120.0,
        "Each time round, the lows below this go: repeats get thinner, and the bass \
         doesn't pile up. 20 Hz: off.",
    )
    .log(),
    ParamDef::new(
        "high_cut",
        "High cut",
        Unit::Hz,
        (500.0, 20000.0),
        7000.0,
        "Each time round, the highs above this go: repeats get duller, like tape. \
         20 kHz: off.",
    )
    .log(),
    ParamDef::new(
        "glide",
        "Glide",
        Unit::Ms,
        (1.0, 1000.0),
        80.0,
        "How long the time takes to follow a new length or tempo. Short: it jumps; \
         long: the repeats bend in pitch as they stretch (tape-style).",
    )
    .log(),
    ParamDef::choice(
        "stereo",
        "Stereo",
        &["Stereo", "Ping pong"],
        0,
        "Stereo: each side repeats on its own side. Ping pong: the input (both sides \
         together) bounces left, right, left…",
    ),
];

const TIME: usize = 0;
const SYNC: usize = 1;
const TIME_MS: usize = 2;
const FEEDBACK: usize = 3;
const LOW_CUT: usize = 4;
const HIGH_CUT: usize = 5;
const GLIDE: usize = 6;
const STEREO: usize = 7;

pub struct Delay {
    sr: f64,
    /// Interleaved stereo, a power of two of frames long.
    line: Vec<f32>,
    mask: usize,
    write: usize,
    /// The delay in frames, gliding to its target.
    delay: Smoothed,
    glide_ms: f64,
    glide: f64,
    /// Feedback filters: a low-pass, and a low-pass whose output is taken away (a
    /// high-pass).
    high_cut: OnePole,
    low_cut: OnePole,
}

impl Delay {
    pub fn new(sr: f64, max_secs: f64) -> Delay {
        let frames = ((max_secs * sr) as usize + 2).next_power_of_two();
        Delay {
            sr,
            line: vec![0.0; frames * 2],
            mask: frames - 1,
            write: 0,
            delay: Smoothed::new(sr * 0.5),
            glide_ms: 0.0,
            glide: 1.0,
            high_cut: OnePole::new(PARAMS[HIGH_CUT].default, sr),
            low_cut: OnePole::new(PARAMS[LOW_CUT].default, sr),
        }
    }

    fn max_delay(&self) -> f64 {
        (self.mask - 1) as f64
    }

    /// The delay `p` asks for, in frames.
    fn target(&self, p: &[f64], cx: &Cx) -> f64 {
        let secs = if p[SYNC] >= 0.5 {
            cx.secs(p[TIME])
        } else {
            p[TIME_MS] / 1000.0
        };
        (secs * self.sr).clamp(1.0, self.max_delay())
    }

    /// The line's sample `back` frames (fractional) before the write head.
    #[inline]
    fn read(&self, back: f64, ch: usize) -> f64 {
        let whole = back.floor();
        let frac = back - whole;
        let i0 = self.write.wrapping_sub(whole as usize) & self.mask;
        let i1 = i0.wrapping_sub(1) & self.mask;
        let a = self.line[2 * i0 + ch] as f64;
        let b = self.line[2 * i1 + ch] as f64;
        a + (b - a) * frac
    }
}

impl Block for Delay {
    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        self.delay.target = self.target(p, cx);
        if p[GLIDE] != self.glide_ms {
            self.glide_ms = p[GLIDE];
            self.glide = dsp::ease_per_sample(p[GLIDE] / 1000.0, self.sr);
        }
        // At the ends of their ranges the filters are out of the way.
        let low = p[LOW_CUT] > PARAMS[LOW_CUT].min;
        let high = p[HIGH_CUT] < PARAMS[HIGH_CUT].max;
        self.low_cut.tune(p[LOW_CUT], self.sr);
        self.high_cut.tune(p[HIGH_CUT], self.sr);
        let feedback = p[FEEDBACK];
        let ping_pong = p[STEREO] >= 0.5;
        for f in 0..buf.len() / 2 {
            let d = self.delay.next(self.glide);
            let mut fb = [0.0; 2];
            let mut wet = [0.0; 2];
            for (ch, w) in wet.iter_mut().enumerate() {
                *w = self.read(d, ch);
                // The repeat goes back in, duller each time round.
                let mut r = *w;
                if high {
                    r = self.high_cut.run(ch, r);
                }
                if low {
                    r -= self.low_cut.run(ch, r);
                }
                fb[ch] = r * feedback;
            }
            let x = [buf[2 * f] as f64, buf[2 * f + 1] as f64];
            let into = if ping_pong {
                // Both sides in on the left; each side's repeat goes to the other.
                [(x[0] + x[1]) * 0.5 + fb[1], fb[0]]
            } else {
                [x[0] + fb[0], x[1] + fb[1]]
            };
            let w = 2 * (self.write & self.mask);
            self.line[w] = into[0] as f32;
            self.line[w + 1] = into[1] as f32;
            self.write = self.write.wrapping_add(1);
            buf[2 * f] = wet[0] as f32;
            buf[2 * f + 1] = wet[1] as f32;
        }
    }

    fn start(&mut self, p: &[f64], cx: &Cx) {
        self.delay = Smoothed::new(self.target(p, cx));
    }

    fn memory(&self) -> usize {
        self.delay.current.max(self.delay.target) as usize + 1
    }

    fn reset(&mut self) {
        // What's left in the line is silent, so it needn't be cleared.
        self.high_cut.reset();
        self.low_cut.reset();
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Delay>()
            && old.line.len() == self.line.len()
        {
            std::mem::swap(&mut self.line, &mut old.line);
            self.write = old.write;
            self.delay = old.delay;
            self.high_cut = old.high_cut;
            self.low_cut = old.low_cut;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
