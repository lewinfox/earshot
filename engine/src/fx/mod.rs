//! Beat effects: effect units, each running one effect in time with the deck it's on
//! (or with the master tempo on the master mix).
//!
//! An effect is data ([`Patch`]): a chain of blocks (delay, gate…) with their
//! parameters, a mix stage, and what the LEVEL/DEPTH knob moves. The app builds it
//! into a [`Program`] (which allocates its buffers) and hands it to a unit
//! ([`crate::Command::FxProgram`]); the unit runs it. Echo and Trans are factory
//! patches ([`factory`]) like any other, so the user's own effects run on exactly the
//! same footing.
//!
//! - [`param`]: parameters (unit, range, help) and the knob's maps.
//! - [`patch`]: the effect as data, saved as JSON.
//! - [`blocks`]: the sound processors effects are built from.
//! - [`program`]: an effect built and running: chain, mix stage, knob, tails.
//! - [`unit`]: a unit: its program, the one before ringing out, its release.
//!
//! A unit sits after its channel's fader and crossfader, so an echo's repeats go on
//! after the fader comes down (an "echo out"); on the master mix it runs after the
//! channels are summed, before the main level and limiter.
//!
//! Each block, the renderer hands a unit a [`BeatClock`]: where the target is in its
//! beat grid and how fast it's going. Blocks time themselves from it.

pub mod blocks;
pub mod factory;
pub mod param;
pub mod patch;
pub mod program;
pub mod unit;

pub use blocks::{BlockKind, Limits};
pub use param::{KnobMap, MIX_PARAMS, ParamDef, Shape, Unit};
pub use patch::{BeatRange, BlockSpec, Patch, Place};
pub use program::{MIX_BLOCK, Program};
pub use unit::FxUnit;

use crate::command::{DeckId, Set};

/// How many effect units there are. One for now; everything is written for any
/// number (the UI shows a row each, the keymap's targets are fx1, fx2, …).
pub const FX_UNITS: usize = 1;

/// The shortest and longest beat length a unit takes. The ◀ / ▶ buttons halve and
/// double the length within this range, as on Pioneer's gear: 1/16, 1/8 … 8, 16.
pub const MIN_BEATS: f64 = 1.0 / 16.0;
pub const MAX_BEATS: f64 = 16.0;

/// The longest delay a unit's effect holds, seconds: 16 beats down to 80 BPM. Longer
/// ones are cut to this.
pub const MAX_ECHO_SECS: f64 = 12.0;

/// Below this an effect's tail counts as gone.
pub(crate) const SILENT: f32 = 1e-5;

/// Seconds for an effect to come in or go out when switched on or off.
pub(crate) const SWITCH_SECS: f64 = 0.005;

/// Tempo used when there's nothing to follow (no grid, nothing playing).
pub const FALLBACK_BPM: f64 = 120.0;

/// The tempos a unit can be tapped to (BPM).
pub const TAP_BPM: std::ops::RangeInclusive<f64> = 40.0..=300.0;

/// What a unit plays as it's released ([`FxCmd::Release`]): the effect goes off and
/// this rings out in its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum FxRelease {
    /// The moment of the release is caught in an echo (for the unit's beat length)
    /// and repeats on, fading, while the track plays on dry.
    #[default]
    Echo,
}

impl FxRelease {
    pub const ALL: [FxRelease; 1] = [FxRelease::Echo];

    pub const fn name(self) -> &'static str {
        match self {
            FxRelease::Echo => "Echo",
        }
    }

    /// The factory effect it rings out with.
    pub const fn preset(self) -> &'static str {
        match self {
            FxRelease::Echo => factory::ECHO,
        }
    }
}

/// What a unit is applied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FxTarget {
    /// One deck's channel, after its fader and crossfader.
    Deck(DeckId),
    /// The master mix.
    Master,
}

impl FxTarget {
    /// The one after this, with `decks` live decks.
    pub fn next(self, decks: usize) -> FxTarget {
        match self {
            FxTarget::Deck(id) if id.index() + 1 < decks => {
                DeckId::new(id.index() + 1).map_or(FxTarget::Master, FxTarget::Deck)
            }
            FxTarget::Deck(_) => FxTarget::Master,
            FxTarget::Master => DeckId::new(0).map_or(FxTarget::Master, FxTarget::Deck),
        }
    }
}

/// A unit's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FxUnitState {
    /// The effect it runs: the number its program was built with
    /// ([`factory::program_id`] of the effect's key).
    pub program: u32,
    pub enabled: bool,
    /// The unit's length in beats: the echo time, the Trans cycle (each effect's
    /// timing is a share of it).
    pub beats: f64,
    /// 0..1: the LEVEL/DEPTH knob. What it does is up to the effect.
    pub level: f64,
    pub target: FxTarget,
    /// What rings out when it's released.
    pub release: FxRelease,
    /// The tempo tapped in (Pioneer's BPM tap mode): the unit runs on it instead of
    /// following its target. `None`: it follows the target (BPM auto mode).
    pub tap_bpm: Option<f64>,
    /// FX CUE: the effect is heard in the headphones. With the unit off, only the
    /// headphones hear it, on its target before the fader: an effect tried out before
    /// it goes on the mix. On, they hear what the mix has (after the fader).
    pub cue: bool,
}

impl FxUnitState {
    /// Unit 1 on deck A, unit 2 on deck B, both off, running the default effect.
    pub fn default_for(unit: usize) -> FxUnitState {
        FxUnitState {
            program: factory::program_id(&factory::key(factory::DEFAULT)),
            enabled: false,
            beats: 1.0,
            level: 0.5,
            target: DeckId::new(unit).map_or(FxTarget::Master, FxTarget::Deck),
            release: FxRelease::Echo,
            tap_bpm: None,
            cue: false,
        }
    }
}

impl Default for FxUnitState {
    fn default() -> FxUnitState {
        FxUnitState::default_for(0)
    }
}

/// Things an effect unit does. (Which effect it runs comes separately, built:
/// [`crate::Command::FxProgram`].)
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FxCmd {
    Enabled(Set),
    /// FX CUE: the effect in the headphones ([`FxUnitState::cue`]).
    Cue(Set),
    /// Clamped to the effect's length range (within [`MIN_BEATS`]..[`MAX_BEATS`]).
    Beats(f64),
    /// Clamped to 0..1.
    Level(f64),
    Target(FxTarget),
    /// Halve (-1) or double (1) the length, within the effect's range.
    BeatsStep(i32),
    /// The next target: deck 1, deck 2, … the master mix, then deck 1 again. The engine
    /// resolves it against the decks it has.
    NextTarget,
    /// Turn the effect off and play the release effect in its place (Pioneer's
    /// Release FX).
    Release,
    /// Which release effect [`FxCmd::Release`] plays.
    ReleaseKind(FxRelease),
    /// A tap at this tempo (BPM, clamped to [`TAP_BPM`]): the unit runs on it, with a
    /// beat starting now, until [`FxCmd::TempoAuto`].
    TapBpm(f64),
    /// Follow the target's tempo again.
    TempoAuto,
    /// Set one of the running effect's parameters (the lab's knobs): block `block`'s
    /// parameter `param` (indexes), or the mix stage's when `block` is
    /// [`MIX_BLOCK`]. Lasts until the next program.
    Param {
        block: u8,
        param: u8,
        value: f64,
    },
    /// Skip one of the running effect's blocks, or put it back.
    Bypass {
        block: u8,
        bypass: bool,
    },
}

/// `beats` halved (`dir` -1) or doubled (1), `dir` times over, kept within
/// [`MIN_BEATS`]..[`MAX_BEATS`].
pub fn step_beats(beats: f64, dir: i32) -> f64 {
    (beats * 2f64.powi(dir)).clamp(MIN_BEATS, MAX_BEATS)
}

/// Where a unit's target is in its beat grid, for one block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeatClock {
    /// The beat (fractional, from the grid) at the end of the block.
    pub beat_end: f64,
    /// Beats per output frame (0 when stopped).
    pub beats_per_frame: f64,
    /// Seconds of output per beat, at the current tempo and speed. Held at the last
    /// moving tempo while the target is stopped, so an echo's tail keeps its timing.
    pub secs_per_beat: f64,
}

impl BeatClock {
    /// A steady `bpm`, at `beat_end`.
    pub fn steady(bpm: f64, beat_end: f64, sr: f64) -> BeatClock {
        BeatClock {
            beat_end,
            beats_per_frame: bpm / 60.0 / sr,
            secs_per_beat: 60.0 / bpm,
        }
    }

    /// The beat at frame `f` of an `n`-frame block.
    #[inline]
    pub(crate) fn beat(&self, f: usize, n: usize) -> f64 {
        self.beat_end - (n - f) as f64 * self.beats_per_frame
    }
}
