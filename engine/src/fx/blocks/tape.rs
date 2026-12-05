//! The sound slowed like a turntable: Vinyl Brake (slows to a stop), Back Spin
//! (fast backwards, slowing to a stop), and a speed the knob sets (Pioneer's DJM
//! Vinyl Brake, whose LEVEL/DEPTH is the playback speed). It works on a recording
//! of what comes in, kept even while the effect is off (a back spin plays what came
//! before it).

use super::{Block, Cx};
use crate::dsp::{self, Smoothed};
use crate::fx::param::{ParamDef, Unit};

pub const HELP: &str = "Slows the sound like a turntable. Brake slows it to a stop over \
    Time; Spin plays it backwards, fast, slowing to a stop; Speed holds it at the \
    Speed the knob sets, and catches up when it's back at 100 %. Works on a recording \
    of the sound: the track plays on underneath.";

pub const PARAMS: [ParamDef; 5] = [
    ParamDef::choice(
        "mode",
        "Mode",
        &["Brake", "Spin", "Speed"],
        0,
        "Brake: slows to a stop. Spin: backwards, fast, slowing to a stop. Speed: at \
         the speed set (map the knob onto it for a hand-on-the-platter brake).",
    ),
    ParamDef::new(
        "time",
        "Time",
        Unit::Beats,
        (1.0 / 16.0, 16.0),
        1.0,
        "How long a brake or spin takes to stop, as a share of the unit's length.",
    )
    .log(),
    ParamDef::new(
        "speed",
        "Speed",
        Unit::Percent,
        (0.0, 1.0),
        1.0,
        "Speed mode: how fast it plays, 100 % normal, 0 stopped.",
    ),
    ParamDef::new(
        "spin",
        "Spin speed",
        Unit::Plain,
        (1.0, 8.0),
        4.0,
        "Spin mode: how fast it starts backwards, times normal speed.",
    ),
    ParamDef::choice(
        "curve",
        "Curve",
        &["Even", "Late", "Early"],
        0,
        "How the brake or spin slows: evenly; slowly at first and quickly at the end \
         (a heavy platter); or quickly at first.",
    ),
];

const MODE: usize = 0;
const TIME: usize = 1;
const SPEED: usize = 2;
const SPIN: usize = 3;
const CURVE: usize = 4;

/// Below this speed it fades out, to end in silence, not a click.
const FADE_SPEED: f64 = 0.125;

pub struct Tape {
    sr: f64,
    /// Interleaved stereo, a power of two of frames long.
    buf: Vec<f32>,
    mask: usize,
    write: usize,
    /// How far behind the newest frame it's reading, and how far through the brake
    /// or spin (0..1) it is.
    lag: f64,
    progress: f64,
    speed: Smoothed,
    k_speed: f64,
    /// Speed mode: fading back to the live sound once at full speed.
    rejoin: Smoothed,
    k_rejoin: f64,
}

impl Tape {
    /// A tape keeping `secs` of the sound.
    pub fn new(sr: f64, secs: f64) -> Tape {
        let frames = ((secs * sr) as usize).next_power_of_two();
        Tape {
            sr,
            buf: vec![0.0; frames * 2],
            mask: frames - 1,
            write: 0,
            lag: 0.0,
            progress: 0.0,
            speed: Smoothed::new(1.0),
            k_speed: dsp::ease_per_sample(0.05, sr),
            rejoin: Smoothed::new(0.0),
            k_rejoin: dsp::ease_per_sample(0.02, sr),
        }
    }

    #[inline]
    fn push(&mut self, x: [f32; 2]) {
        let w = 2 * (self.write & self.mask);
        self.buf[w] = x[0];
        self.buf[w + 1] = x[1];
        self.write = self.write.wrapping_add(1);
    }

    /// The frame `lag` frames (fractional) before the newest.
    #[inline]
    fn read(&self, lag: f64) -> [f32; 2] {
        let whole = lag.floor();
        let frac = (lag - whole) as f32;
        let i0 = self.write.wrapping_sub(1 + whole as usize) & self.mask;
        let i1 = i0.wrapping_sub(1) & self.mask;
        [0, 1].map(|ch| {
            let (a, b) = (self.buf[2 * i0 + ch], self.buf[2 * i1 + ch]);
            a + (b - a) * frac
        })
    }
}

/// How fast (1 to 0) a brake is going `t` (0..1) of the way through, by `curve`.
fn slowing(t: f64, curve: usize) -> f64 {
    let t = t.clamp(0.0, 1.0);
    match curve {
        1 => 1.0 - t * t,
        2 => (1.0 - t) * (1.0 - t),
        _ => 1.0 - t,
    }
}

impl Block for Tape {
    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        let mode = p[MODE] as usize;
        let frames = cx.secs(p[TIME]) * self.sr;
        let step = 1.0 / frames.max(1.0);
        let max_lag = (self.mask - 3) as f64;
        let curve = p[CURVE] as usize;
        self.speed.target = p[SPEED];
        for f in 0..buf.len() / 2 {
            let x = [buf[2 * f], buf[2 * f + 1]];
            let speed = match mode {
                0 => slowing(self.progress, curve),
                1 => -p[SPIN] * slowing(self.progress, curve),
                _ => self.speed.next(self.k_speed),
            };
            self.progress = (self.progress + step).min(1.0);
            // A spin plays from the tape as it was at the press: nothing new goes on.
            if mode != 1 {
                self.push(x);
            }
            let y = if speed.abs() < 1e-6 || self.lag > max_lag {
                [0.0; 2]
            } else {
                let g = (speed.abs() / FADE_SPEED).min(1.0) as f32;
                self.read(self.lag).map(|s| s * g)
            };
            if mode == 1 {
                self.lag = (self.lag - speed).min(max_lag + 1.0);
            } else {
                self.lag = (self.lag + 1.0 - speed).min(max_lag + 1.0);
            }
            let y = if mode == 2 {
                // Back at full speed: fade over to the live sound, and catch up.
                self.rejoin.target = (speed > 0.999 && self.lag > 0.5) as u8 as f64;
                let r = self.rejoin.next(self.k_rejoin) as f32;
                if self.rejoin.target == 1.0 && r > 0.999 {
                    self.lag = 0.0;
                    self.rejoin = Smoothed::new(0.0);
                }
                [y[0] + (x[0] - y[0]) * r, y[1] + (x[1] - y[1]) * r]
            } else {
                y
            };
            buf[2 * f] = y[0];
            buf[2 * f + 1] = y[1];
        }
    }

    fn start(&mut self, p: &[f64], _cx: &Cx) {
        self.lag = 0.0;
        self.progress = 0.0;
        self.speed = Smoothed::new(p[SPEED]);
        self.rejoin = Smoothed::new(0.0);
    }

    /// Keeps recording while the effect is off, for a back spin to play.
    fn idle(&mut self, buf: &[f32]) {
        for f in 0..buf.len() / 2 {
            self.push([buf[2 * f], buf[2 * f + 1]]);
        }
    }

    fn listens(&self) -> bool {
        true
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Tape>() {
            std::mem::swap(&mut self.buf, &mut old.buf);
            self.write = old.write;
            self.lag = old.lag;
            self.progress = old.progress;
            self.speed = old.speed;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
