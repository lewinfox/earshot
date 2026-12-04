//! Swept effects: a short delay whose time an LFO sweeps (flanger, chorus: Flanger,
//! Enigma Jet), and a chain of all-passes whose frequency it sweeps (Phaser). Each
//! puts out only its swept copy: the mix stage adds the original, and the two
//! together make the moving notches.

use super::lfo::{self, Lfo};
use super::{Block, Cx};
use crate::fx::param::{ParamDef, Unit};

pub const FLANGER_HELP: &str = "A copy of the sound a few milliseconds late, the delay \
    swept by the LFO. Mixed with the original (dry and wet both up) it makes the \
    jet-plane whoosh of a flanger; with a longer delay and no feedback, a chorus.";

pub const PHASER_HELP: &str = "The sound through a chain of all-pass filters whose \
    frequency the LFO sweeps. Mixed with the original (dry and wet both up) it cuts \
    moving notches: a softer, vocal swirl than a flanger.";

const fn flanger() -> [ParamDef; 8] {
    let l = lfo::params(4.0);
    [
        ParamDef::new(
            "delay",
            "Delay",
            Unit::Ms,
            (0.1, 40.0),
            1.5,
            "The copy's shortest delay. Under 5 ms: a flanger; 10 to 30 ms: a chorus.",
        )
        .log(),
        ParamDef::new(
            "depth",
            "Depth",
            Unit::Ms,
            (0.0, 20.0),
            3.0,
            "How far the LFO stretches the delay beyond that: the width of the sweep.",
        ),
        ParamDef::new(
            "feedback",
            "Feedback",
            Unit::Plain,
            (-0.95, 0.95),
            0.6,
            "How much of the copy goes round again: higher makes it ring and whistle; \
             below 0 a hollower tone.",
        ),
        l[0],
        l[1],
        l[2],
        l[3],
        l[4],
    ]
}

pub const FLANGER_PARAMS: [ParamDef; 8] = flanger();

const fn phaser() -> [ParamDef; 9] {
    let l = lfo::params(4.0);
    [
        ParamDef::choice(
            "stages",
            "Stages",
            &["2", "4", "6", "8", "10", "12"],
            2,
            "How many all-passes: each two make one more notch. 4 is gentle, 12 dense.",
        ),
        ParamDef::new(
            "freq",
            "Frequency",
            Unit::Hz,
            (50.0, 8000.0),
            400.0,
            "Where the sweep starts (its lowest point).",
        )
        .log(),
        ParamDef::new(
            "depth",
            "Depth",
            Unit::Plain,
            (0.0, 7.0),
            3.0,
            "How far the LFO takes it up, in octaves.",
        ),
        ParamDef::new(
            "feedback",
            "Feedback",
            Unit::Plain,
            (-0.95, 0.95),
            0.5,
            "How much goes round again: sharper, more resonant notches.",
        ),
        l[0],
        l[1],
        l[2],
        l[3],
        l[4],
    ]
}

pub const PHASER_PARAMS: [ParamDef; 9] = phaser();

/// The longest flanger delay, seconds (delay plus depth, with room).
const MAX_SECS: f64 = 0.065;

pub struct Flanger {
    sr: f64,
    line: Vec<[f32; 2]>,
    write: usize,
    last: [f64; 2],
    lfo: Lfo,
}

impl Flanger {
    pub fn new(sr: f64) -> Flanger {
        Flanger {
            sr,
            line: vec![[0.0; 2]; (MAX_SECS * sr) as usize + 4],
            write: 0,
            last: [0.0; 2],
            lfo: Lfo::new(0xf1a9),
        }
    }

    #[inline]
    fn read(&self, back: f64, ch: usize) -> f64 {
        let n = self.line.len();
        let whole = back.floor() as usize;
        let frac = back - back.floor();
        let i0 = (self.write + n - whole.min(n - 2)) % n;
        let i1 = (i0 + n - 1) % n;
        let (a, b) = (self.line[i0][ch] as f64, self.line[i1][ch] as f64);
        a + (b - a) * frac
    }
}

impl Block for Flanger {
    fn start(&mut self, _p: &[f64], cx: &Cx) {
        self.lfo.restart(cx);
    }

    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        let (delay, depth, fb) = (p[0] / 1000.0 * self.sr, p[1] / 1000.0 * self.sr, p[2]);
        let lfo_p = &p[3..8];
        for f in 0..buf.len() / 2 {
            self.lfo.tick(lfo_p, self.sr);
            let w = self.lfo.at(lfo_p, cx, f);
            let mut into = [0f32; 2];
            let mut out = [0f64; 2];
            for ch in 0..2 {
                let back = (delay + depth * w[ch]).max(1.0);
                out[ch] = self.read(back, ch);
                into[ch] = (buf[2 * f + ch] as f64 + out[ch] * fb) as f32;
            }
            self.line[self.write] = into;
            self.write = (self.write + 1) % self.line.len();
            self.last = out;
            buf[2 * f] = out[0] as f32;
            buf[2 * f + 1] = out[1] as f32;
        }
    }

    fn memory(&self) -> usize {
        // With feedback near the top it rings a while.
        (self.sr * 0.5) as usize
    }

    fn reset(&mut self) {
        self.line.fill([0.0; 2]);
        self.last = [0.0; 2];
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Flanger>() {
            std::mem::swap(&mut self.line, &mut old.line);
            self.write = old.write;
            self.lfo = old.lfo;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// The most all-passes.
const STAGES: usize = 12;

pub struct Phaser {
    sr: f64,
    /// Each stage's last input and output, per channel.
    z: [[(f64, f64); STAGES]; 2],
    last: [f64; 2],
    lfo: Lfo,
}

impl Phaser {
    pub fn new(sr: f64) -> Phaser {
        Phaser {
            sr,
            z: [[(0.0, 0.0); STAGES]; 2],
            last: [0.0; 2],
            lfo: Lfo::new(0x9a5e),
        }
    }
}

impl Block for Phaser {
    fn start(&mut self, _p: &[f64], cx: &Cx) {
        self.lfo.restart(cx);
    }

    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        let stages = (2 + 2 * p[0] as usize).min(STAGES);
        let (freq, depth, fb) = (p[1], p[2], p[3]);
        let lfo_p = &p[4..9];
        for f in 0..buf.len() / 2 {
            self.lfo.tick(lfo_p, self.sr);
            let w = self.lfo.at(lfo_p, cx, f);
            for ch in 0..2 {
                let hz = (freq * 2f64.powf(depth * w[ch])).min(self.sr * 0.45);
                let t = (std::f64::consts::PI * hz / self.sr).tan();
                let a = (t - 1.0) / (t + 1.0);
                let mut s = buf[2 * f + ch] as f64 + self.last[ch] * fb;
                for z in &mut self.z[ch][..stages] {
                    let y = a * s + z.0 - a * z.1;
                    *z = (s, y);
                    s = y;
                }
                self.last[ch] = s;
                buf[2 * f + ch] = s as f32;
            }
        }
    }

    fn memory(&self) -> usize {
        (self.sr * 0.1) as usize
    }

    fn reset(&mut self) {
        self.z = [[(0.0, 0.0); STAGES]; 2];
        self.last = [0.0; 2];
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Phaser>() {
            self.z = old.z;
            self.last = old.last;
            self.lfo = old.lfo;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
