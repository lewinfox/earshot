//! The blocks effects are built from. Each kind lists its parameters
//! ([`BlockKind::params`]) and builds its sound processor ([`BlockKind::build`]);
//! the processor runs on short chunks of interleaved stereo, in place, with its
//! parameters' values for that chunk (after the LEVEL/DEPTH knob has moved them).
//!
//! A block allocates everything when it's built (on the app's thread) and nothing
//! while it runs.
//!
//! To add a block: a module with its `PARAMS` and a [`Block`], a [`BlockKind`]
//! variant, and its line in each of `BlockKind`'s matches. It's in the lab, saved in
//! effects and usable in presets from then on.

mod delay;
mod gate;

use serde::{Deserialize, Serialize};

use super::BeatClock;
use super::param::ParamDef;

/// Where a chunk is: the unit's clock, and which of the block's frames it is.
pub struct Cx<'a> {
    pub clock: &'a BeatClock,
    /// Frames in the whole block the clock is for, and where in it this chunk starts.
    pub n: usize,
    pub offset: usize,
    /// The unit's length in beats (the ◀ ▶ buttons).
    pub length: f64,
    pub sr: f64,
}

impl Cx<'_> {
    /// The beat (from the grid) at frame `f` of the chunk.
    #[inline]
    pub fn beat(&self, f: usize) -> f64 {
        self.clock.beat(self.offset + f, self.n)
    }

    /// Seconds in `b` of a [`super::param::Unit::Beats`] parameter: that many of the
    /// unit's length.
    #[inline]
    pub fn secs(&self, b: f64) -> f64 {
        b * self.length * self.clock.secs_per_beat
    }

    /// How many of the unit's lengths go by per frame (0 while stopped).
    #[inline]
    pub fn lengths_per_frame(&self) -> f64 {
        self.clock.beats_per_frame / self.length.max(1e-9)
    }
}

/// A block's sound processor.
pub trait Block: Send {
    /// Run on `buf` (interleaved stereo, at most [`super::program::CHUNK`] frames), in
    /// place, with its parameters `p` in its kind's order.
    fn process(&mut self, buf: &mut [f32], p: &[f64], cx: &Cx);

    /// Starting from silence: go straight to what `p` asks (an echo's time), without
    /// gliding there.
    fn start(&mut self, _p: &[f64], _cx: &Cx) {}

    /// How many frames of sound it may still put out once its input is silent (an
    /// echo: its delay). What's ringing is over once the output has been silent this
    /// long.
    fn memory(&self) -> usize {
        0
    }

    /// Over and silent: clear what's left (filters' state), ready to start again.
    fn reset(&mut self) {}

    /// Take over `old`'s sound (its delay line, its filters), when the effect is
    /// rebuilt with the same block here: the edit doesn't cut what's ringing.
    /// `old` is the same kind.
    fn absorb(&mut self, old: &mut dyn Block);

    /// For [`Block::absorb`].
    fn as_any(&mut self) -> &mut dyn std::any::Any;
}

/// What the effect's longest buffers must hold.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// The longest delay, seconds.
    pub max_delay_secs: f64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_delay_secs: super::MAX_ECHO_SECS,
        }
    }
}

/// Each kind of block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Delay,
    Gate,
}

impl BlockKind {
    pub const ALL: [BlockKind; 2] = [BlockKind::Delay, BlockKind::Gate];

    /// As saved ("delay").
    pub fn id(self) -> &'static str {
        match self {
            BlockKind::Delay => "delay",
            BlockKind::Gate => "gate",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            BlockKind::Delay => "Delay",
            BlockKind::Gate => "Gate",
        }
    }

    /// What it does, for the lab's guidance.
    pub fn help(self) -> &'static str {
        match self {
            BlockKind::Delay => delay::HELP,
            BlockKind::Gate => gate::HELP,
        }
    }

    pub fn params(self) -> &'static [ParamDef] {
        match self {
            BlockKind::Delay => &delay::PARAMS,
            BlockKind::Gate => &gate::PARAMS,
        }
    }

    /// Its parameter `id`'s index.
    pub fn param(self, id: &str) -> Option<usize> {
        self.params().iter().position(|p| p.id == id)
    }

    pub fn build(self, sr: f64, limits: &Limits) -> Box<dyn Block> {
        match self {
            BlockKind::Delay => Box::new(delay::Delay::new(sr, limits.max_delay_secs)),
            BlockKind::Gate => Box::new(gate::Gate::new(sr)),
        }
    }
}

/// A one-pole low-pass, per channel, whose cutoff can move.
#[derive(Clone, Copy, Default)]
pub(crate) struct OnePole {
    a: f64,
    hz: f64,
    z: [f64; 2],
}

impl OnePole {
    pub(crate) fn new(hz: f64, sr: f64) -> OnePole {
        let mut f = OnePole::default();
        f.tune(hz, sr);
        f
    }

    /// Move the cutoff (only worked out again when it changes).
    pub(crate) fn tune(&mut self, hz: f64, sr: f64) {
        if hz != self.hz {
            self.hz = hz;
            self.a = 1.0 - (-2.0 * std::f64::consts::PI * hz.min(sr * 0.49) / sr).exp();
        }
    }

    #[inline]
    pub(crate) fn run(&mut self, ch: usize, x: f64) -> f64 {
        self.z[ch] += self.a * (x - self.z[ch]);
        self.z[ch]
    }

    pub(crate) fn reset(&mut self) {
        self.z = [0.0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind's parameters have ids of their own, defaults within range, and help.
    #[test]
    fn parameters_are_well_formed() {
        for k in BlockKind::ALL {
            let ps = k.params();
            for (i, p) in ps.iter().enumerate() {
                assert!(!p.help.is_empty(), "{k:?}.{}", p.id);
                assert!(p.min <= p.default && p.default <= p.max, "{k:?}.{}", p.id);
                assert!(ps[..i].iter().all(|o| o.id != p.id), "{k:?}.{}", p.id);
                assert!(!p.log || p.min > 0.0, "{k:?}.{}: log from 0", p.id);
            }
            assert!(!k.help().is_empty());
            let json = serde_json::to_string(&k).unwrap();
            assert_eq!(json, format!("\"{}\"", k.id()));
        }
    }
}
