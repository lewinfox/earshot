//! Blocks that colour the sound rather than move it in time: Crush (fewer bits, a
//! lower sample rate), Drive (saturation), a 3-band EQ, and a beat-synced auto-pan.

use super::lfo::{self, Lfo};
use super::{Block, Cx, OnePole};
use crate::dsp::Eq3;
use crate::fx::param::{ParamDef, Unit};

// ---- crush --------------------------------------------------------------------------

pub const CRUSH_HELP: &str = "Lo-fi: fewer bits (a gritty, noisy edge) and a lower \
    sample rate (a metallic, aliased fizz), as Pioneer's Crush.";

pub const CRUSH_PARAMS: [ParamDef; 3] = [
    ParamDef::new(
        "bits",
        "Bits",
        Unit::Plain,
        (1.0, 16.0),
        16.0,
        "How finely each sample is kept: 16 is clean, 8 gritty, 4 and below a harsh \
         buzz.",
    ),
    ParamDef::new(
        "rate",
        "Sample rate",
        Unit::Hz,
        (200.0, 48000.0),
        48000.0,
        "How often a new sample is taken: lower makes it fizz and lose its highs, \
         like an old sampler. 48 kHz: off.",
    )
    .log(),
    ParamDef::new(
        "drive",
        "Drive",
        Unit::Db,
        (0.0, 24.0),
        0.0,
        "Push it harder into the crusher (it's turned back down after).",
    ),
];

pub struct Crush {
    sr: f64,
    held: [f32; 2],
    phase: f64,
}

impl Crush {
    pub fn new(sr: f64) -> Crush {
        Crush {
            sr,
            held: [0.0; 2],
            phase: 1.0,
        }
    }
}

impl Block for Crush {
    fn process(&mut self, buf: &mut [f32], p: &[f64], _cx: &Cx) {
        let levels = 2f64.powf(p[0] - 1.0);
        let step = (p[1] / self.sr).min(1.0);
        let drive = 10f64.powf(p[2] / 20.0);
        for f in 0..buf.len() / 2 {
            self.phase += step;
            if self.phase >= 1.0 {
                self.phase -= 1.0;
                for ch in 0..2 {
                    let x = (buf[2 * f + ch] as f64 * drive).clamp(-1.0, 1.0);
                    self.held[ch] = ((x * levels).round() / levels / drive) as f32;
                }
            }
            buf[2 * f] = self.held[0];
            buf[2 * f + 1] = self.held[1];
        }
    }

    fn absorb(&mut self, _old: &mut dyn Block) {}

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---- drive --------------------------------------------------------------------------

pub const DRIVE_HELP: &str = "Saturation: pushes the sound into a curve that rounds \
    off its peaks, adding warmth, then grit, then distortion. Turned back down after, \
    so it's about as loud as it went in.";

pub const DRIVE_PARAMS: [ParamDef; 3] = [
    ParamDef::new(
        "drive",
        "Drive",
        Unit::Db,
        (0.0, 36.0),
        6.0,
        "How hard it's pushed: a few dB warms it, 20 and up distorts.",
    ),
    ParamDef::choice(
        "curve",
        "Curve",
        &["Soft", "Hard", "Fold"],
        0,
        "Soft: rounded, like tape or valves. Hard: clipped flat, harsher. Fold: the \
         peaks fold back over, a metallic, synth-like distortion.",
    ),
    ParamDef::new(
        "tone",
        "Tone",
        Unit::Hz,
        (500.0, 20000.0),
        20000.0,
        "Takes the fizz off the top after the distortion. 20 kHz: off.",
    )
    .log(),
];

pub struct Drive {
    sr: f64,
    tone: OnePole,
}

impl Drive {
    pub fn new(sr: f64) -> Drive {
        Drive {
            sr,
            tone: OnePole::new(20000.0, sr),
        }
    }
}

impl Block for Drive {
    fn process(&mut self, buf: &mut [f32], p: &[f64], _cx: &Cx) {
        let drive = 10f64.powf(p[0] / 20.0);
        let curve = p[1] as usize;
        let tone = p[2] < DRIVE_PARAMS[2].max;
        self.tone.tune(p[2], self.sr);
        // Turned back down by about as much as a full-scale sine is turned up.
        let back = 1.0 / drive.sqrt();
        for f in 0..buf.len() / 2 {
            for ch in 0..2 {
                let x = buf[2 * f + ch] as f64 * drive;
                let mut y = match curve {
                    0 => x.tanh(),
                    1 => x.clamp(-1.0, 1.0),
                    _ => (x * std::f64::consts::FRAC_PI_2).sin(),
                } * back.max(0.25);
                if tone {
                    y = self.tone.run(ch, y);
                }
                buf[2 * f + ch] = y as f32;
            }
        }
    }

    fn reset(&mut self) {
        self.tone.reset();
    }

    fn absorb(&mut self, _old: &mut dyn Block) {}

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---- EQ -----------------------------------------------------------------------------

pub const EQ_HELP: &str = "A 3-band isolator, like the mixer's: each band can be cut to \
    nothing or boosted. Shapes what goes into the next block (an echo only on the \
    highs, a reverb without lows), or what comes out.";

pub const EQ_PARAMS: [ParamDef; 3] = [
    ParamDef::new(
        "low",
        "Low",
        Unit::Gain,
        (0.0, 2.0),
        1.0,
        "Below 250 Hz: the kick and bass. 0 kills it.",
    ),
    ParamDef::new(
        "mid",
        "Mid",
        Unit::Gain,
        (0.0, 2.0),
        1.0,
        "250 Hz to 2.5 kHz: vocals, snares, most instruments.",
    ),
    ParamDef::new(
        "high",
        "High",
        Unit::Gain,
        (0.0, 2.0),
        1.0,
        "Above 2.5 kHz: hats, cymbals, air.",
    ),
];

pub struct Eq {
    eq: Eq3,
}

impl Eq {
    pub fn new(sr: f64) -> Eq {
        Eq { eq: Eq3::new(sr) }
    }
}

impl Block for Eq {
    fn process(&mut self, buf: &mut [f32], p: &[f64], _cx: &Cx) {
        let g = [p[0], p[1], p[2]];
        for f in 0..buf.len() / 2 {
            for ch in 0..2 {
                buf[2 * f + ch] = self.eq.run(ch, buf[2 * f + ch] as f64, g) as f32;
            }
        }
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Eq>() {
            self.eq = old.eq;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---- pan ----------------------------------------------------------------------------

pub const PAN_HELP: &str = "Moves the sound between left and right in time with the \
    beat (auto-pan), or sets where it sits.";

const fn pan() -> [ParamDef; 7] {
    let l = lfo::params(2.0);
    [
        ParamDef::new(
            "position",
            "Position",
            Unit::Plain,
            (-1.0, 1.0),
            0.0,
            "Where the sound sits: -1 left, 0 middle, 1 right.",
        ),
        ParamDef::new(
            "depth",
            "Depth",
            Unit::Percent,
            (0.0, 1.0),
            1.0,
            "How far the LFO swings it either side of Position.",
        ),
        l[0],
        l[1],
        l[2],
        l[3],
        l[4],
    ]
}

pub const PAN_PARAMS: [ParamDef; 7] = pan();

pub struct Pan {
    sr: f64,
    lfo: Lfo,
}

impl Pan {
    pub fn new(sr: f64) -> Pan {
        Pan {
            sr,
            lfo: Lfo::new(0x9a17),
        }
    }
}

impl Block for Pan {
    fn start(&mut self, _p: &[f64], cx: &Cx) {
        self.lfo.restart(cx);
    }

    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx) {
        let lfo_p = &p[2..7];
        for f in 0..buf.len() / 2 {
            self.lfo.tick(lfo_p, self.sr);
            let w = self.lfo.at(lfo_p, cx, f)[0];
            let pos = (p[0] + p[1] * (2.0 * w - 1.0)).clamp(-1.0, 1.0);
            // Constant power: -3 dB each side in the middle, as a mixer's pan.
            let a = (pos + 1.0) * std::f64::consts::FRAC_PI_4;
            let (l, r) = (
                a.cos() * std::f64::consts::SQRT_2,
                a.sin() * std::f64::consts::SQRT_2,
            );
            let mono = (buf[2 * f] as f64 + buf[2 * f + 1] as f64) * 0.5;
            buf[2 * f] = (mono * l) as f32;
            buf[2 * f + 1] = (mono * r) as f32;
        }
    }

    fn absorb(&mut self, old: &mut dyn Block) {
        if let Some(old) = old.as_any().downcast_mut::<Pan>() {
            self.lfo = old.lfo;
        }
    }

    fn as_any(&mut self) -> &mut dyn std::any::Any {
        self
    }
}
