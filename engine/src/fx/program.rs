//! An effect, built and ready to run: a [`Patch`]'s blocks with their buffers, its
//! mix stage and its knob maps. Built on the app's thread ([`Program::new`]
//! allocates); run on the audio thread, which it never allocates on.
//!
//! Each block of audio is worked through in chunks of [`CHUNK`] frames. For each:
//!
//! 1. The LEVEL/DEPTH knob (eased) sets the parameters its maps move; the rest are
//!    as set.
//! 2. The input, faded by the on switch if the effect trails (so what's in it rings
//!    on after it's off), goes through the blocks in order: that's the wet sound.
//! 3. Out = dry × input + wet × wet gain, then × output gain. While the effect is
//!    off, dry and output go back to 100 %, and the wet goes too unless it trails.
//!    Auto level, if on, keeps the whole within its headroom of the dry sound.
//!    Whether it trails can be overridden ([`Program::set_trail`]): an FX unit's
//!    effect never does (ON cuts it), its release always does.
//!
//! Off, and with nothing left ringing, it doesn't run at all: the sound passes
//! untouched.

use super::blocks::{Block, BlockKind, Cx, Limits};
use super::param::{KnobMap, MIX_PARAMS, ParamDef, mix};
use super::patch::{BeatRange, Patch, Place};
use super::{BeatClock, SILENT, SWITCH_SECS};
use crate::dsp::{self, Smoothed};

/// Frames worked through with the same parameters.
pub const CHUNK: usize = 32;

/// Auto level: the input, the dry part of the output and the wet are measured over
/// about this long (seconds), and the wet turned down when the whole would be louder
/// than the headroom allows. Never the dry: the track itself keeps its level. Down
/// quickly, back up slowly.
const MATCH_SECS: f64 = 0.4;
const DUCK_SECS: f64 = 0.05;
const RECOVER_SECS: f64 = 0.5;
/// Dry input quieter than this (mean square, about -60 dBFS) doesn't hold the effect
/// down: in a break, or after the music stops, a tail rings out as it is.
const DRY_FLOOR: f64 = 1e-6;

/// A block in the chain: its processor, its parameters as set (`base`) and as the
/// knob leaves them this chunk (`live`).
struct Slot {
    kind: BlockKind,
    block: Box<dyn Block>,
    base: Vec<f64>,
    live: Vec<f64>,
    bypass: bool,
}

/// A knob map, pointed at its parameter.
struct Map {
    place: Place,
    def: &'static ParamDef,
    map: KnobMap,
}

pub struct Program {
    /// The app's number for it, shown in the unit's state.
    id: u32,
    sr: f64,
    beats: BeatRange,
    slots: Vec<Slot>,
    mix_base: [f64; MIX_PARAMS.len()],
    mix: [f64; MIX_PARAMS.len()],
    maps: Vec<Map>,
    /// On (1) or off (0), eased; and the knob, eased.
    on: Smoothed,
    knob: Smoothed,
    k_switch: f64,
    k_knob: f64,
    /// Running: on, or something still ringing.
    running: bool,
    /// Whether it rings on once switched off, if not as its patch's `trail` says.
    trail: Option<bool>,
    /// Start the blocks afresh at the next block (a roll catches again).
    retrigger: bool,
    /// Frames in a row the wet has been silent with the effect off.
    quiet: usize,
    /// Last chunk's (dry, wet, output) gains, for ramping to this chunk's.
    gains: [f64; 3],
    /// Auto level: mean squares of the input, of the dry part of the output (kept)
    /// and of the wet, the mean of kept × wet (how much they go together), and the
    /// wet's gain.
    dry_ms: f64,
    kept_ms: f64,
    wet_ms: f64,
    cross_ms: f64,
    level: f64,
    k_match: f64,
    k_duck: f64,
    k_recover: f64,
    wet: [f32; CHUNK * 2],
}

impl Program {
    /// Build `patch` at sample rate `sr`, numbered `id`, its knob at `knob` (0..1).
    pub fn new(
        patch: &Patch,
        sr: f64,
        limits: &Limits,
        id: u32,
        knob: f64,
    ) -> Result<Program, String> {
        patch.check()?;
        let slots = patch
            .blocks
            .iter()
            .map(|b| {
                let base = b.values();
                Slot {
                    kind: b.kind,
                    block: b.kind.build(sr, limits),
                    live: base.clone(),
                    base,
                    bypass: b.bypass,
                }
            })
            .collect();
        let maps = patch
            .knob
            .iter()
            .filter_map(|m| {
                let place = patch.place(&m.target)?;
                Some(Map {
                    place,
                    def: patch.def(place),
                    map: m.clone(),
                })
            })
            .collect();
        let mut mix_base = [0.0; MIX_PARAMS.len()];
        mix_base.copy_from_slice(&patch.mix_values());
        let knob = knob.clamp(0.0, 1.0);
        let mut p = Program {
            id,
            sr,
            beats: patch.beats.tidy(),
            slots,
            mix_base,
            mix: mix_base,
            maps,
            on: Smoothed::new(0.0),
            knob: Smoothed::new(knob),
            k_switch: dsp::ease_per_sample(SWITCH_SECS, sr),
            k_knob: dsp::ease_per_sample(crate::processor::KNOB_SECS, sr),
            running: false,
            trail: None,
            retrigger: false,
            quiet: 0,
            gains: [1.0, 0.0, 1.0],
            dry_ms: 0.0,
            kept_ms: 0.0,
            wet_ms: 0.0,
            cross_ms: 0.0,
            level: 1.0,
            k_match: dsp::ease_per_sample(MATCH_SECS, sr),
            k_duck: dsp::ease_per_sample(DUCK_SECS, sr),
            k_recover: dsp::ease_per_sample(RECOVER_SECS, sr),
            wet: [0.0; CHUNK * 2],
        };
        p.eval();
        Ok(p)
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// The unit's length range for this effect.
    pub fn beats(&self) -> BeatRange {
        self.beats
    }

    /// Override the patch's `trail`: `Some(false)` and switching off cuts it dead
    /// (an FX unit's ON button), `Some(true)` and it always rings out (a release).
    pub fn set_trail(&mut self, trail: Option<bool>) {
        self.trail = trail;
    }

    /// Whether what's in it rings on once it's switched off.
    fn trails(&self) -> bool {
        self.trail.unwrap_or(self.mix[mix::TRAIL] >= 0.5)
    }

    /// Switch on or off (eased).
    pub fn set_on(&mut self, on: bool) {
        self.on.target = on as u8 as f64;
    }

    /// Start again from the top at the next block, as if from silence: a roll catches
    /// afresh, a brake starts slowing again, a "From start" sweep starts over.
    pub fn retrigger(&mut self) {
        self.retrigger = true;
    }

    pub fn is_on(&self) -> bool {
        self.on.target > 0.0
    }

    /// Turn the knob to `x` (0..1), eased.
    pub fn set_knob(&mut self, x: f64) {
        self.knob.target = x.clamp(0.0, 1.0);
    }

    /// Set a parameter (as the lab's knobs do): block `block`'s parameter `param`,
    /// or the mix stage's when `block` is [`MIX_BLOCK`]. A knob map onto it still
    /// moves it while the map's there.
    pub fn set_param(&mut self, block: u8, param: u8, v: f64) {
        let (b, p) = (block as usize, param as usize);
        if block == MIX_BLOCK {
            if let Some(d) = MIX_PARAMS.get(p) {
                self.mix_base[p] = d.clamp(v);
            }
        } else if let Some(s) = self.slots.get_mut(b)
            && let Some(d) = s.kind.params().get(p)
        {
            s.base[p] = d.clamp(v);
        }
    }

    /// Bypass block `block` (or put it back).
    pub fn set_bypass(&mut self, block: u8, bypass: bool) {
        if let Some(s) = self.slots.get_mut(block as usize) {
            s.bypass = bypass;
        }
    }

    /// Whether it's doing anything: on, or something still ringing.
    pub fn busy(&self) -> bool {
        self.running || self.on.target > 0.0
    }

    /// Whether it's the same chain of blocks as `other` (so one can take over the
    /// other's sound).
    pub fn same_shape(&self, other: &Program) -> bool {
        self.slots.len() == other.slots.len()
            && self
                .slots
                .iter()
                .zip(&other.slots)
                .all(|(a, b)| a.kind == b.kind)
    }

    /// Take over `old`'s sound and state (it's this effect, edited): what's ringing
    /// rings on, through the new settings. Only for the same shape
    /// ([`Program::same_shape`]).
    pub fn absorb(&mut self, old: &mut Program) {
        for (new, old) in self.slots.iter_mut().zip(&mut old.slots) {
            new.block.absorb(old.block.as_mut());
        }
        self.on = old.on;
        self.knob = old.knob;
        self.running = old.running;
        self.quiet = old.quiet;
        self.gains = old.gains;
        self.dry_ms = old.dry_ms;
        self.kept_ms = old.kept_ms;
        self.wet_ms = old.wet_ms;
        self.cross_ms = old.cross_ms;
        self.level = old.level;
        old.running = false;
        old.on = Smoothed::new(0.0);
    }

    /// Stop dead: whatever is ringing goes (the unit moved to another channel). If
    /// it's on, it fades in again from silence.
    pub fn cut(&mut self) {
        self.on.current = 0.0;
        self.stop();
    }

    /// Skip the switch and knob fades, so a test's numbers are exact.
    #[cfg(test)]
    pub(crate) fn skip_fades(&mut self) {
        self.on.current = self.on.target;
        self.knob.current = self.knob.target;
        self.eval();
        self.gains = [self.mix[mix::DRY], self.mix[mix::WET], self.mix[mix::OUT]];
    }

    /// The parameters for the knob where it is now.
    fn eval(&mut self) {
        let x = self.knob.current;
        self.mix = self.mix_base;
        for s in &mut self.slots {
            s.live.copy_from_slice(&s.base);
        }
        // Maps only holding their ends first, then the ones acting where the knob is.
        for acting in [false, true] {
            for m in self.maps.iter().filter(|m| m.map.covers(x) == acting) {
                let v = m.def.clamp(m.map.at(x));
                match m.place {
                    Place::Mix(i) => self.mix[i] = v,
                    Place::Block(b, p) => self.slots[b].live[p] = v,
                }
            }
        }
    }

    /// The parameters for the knob at `x`, without running (for tests and the lab's
    /// readouts): the mix stage's, then each block's.
    pub fn values_at(&mut self, x: f64) -> (Vec<f64>, Vec<Vec<f64>>) {
        let was = self.knob.current;
        self.knob.current = x;
        self.eval();
        let out = (
            self.mix.to_vec(),
            self.slots.iter().map(|s| s.live.clone()).collect(),
        );
        self.knob.current = was;
        self.eval();
        out
    }

    /// Over: nothing in it rings any more.
    fn stop(&mut self) {
        self.running = false;
        self.quiet = 0;
        for s in &mut self.slots {
            s.block.reset();
        }
        // Off and silent, the output was the input: start the next one level.
        self.dry_ms = 0.0;
        self.kept_ms = 0.0;
        self.wet_ms = 0.0;
        self.cross_ms = 0.0;
        self.level = 1.0;
        self.gains = [1.0, 0.0, 1.0];
    }

    /// Run on one block of interleaved stereo, in place, at the unit's `length` in
    /// beats.
    pub fn process(&mut self, buf: &mut [f32], clock: &BeatClock, length: f64) {
        let n = buf.len() / 2;
        if self.retrigger && self.on.target > 0.0 {
            self.retrigger = false;
            self.running = false;
        }
        if !self.running {
            if self.on.target == 0.0 {
                // Off and silent: just keep the knob where it's going (and let a
                // block that keeps a recording hear what goes by).
                self.on.current = 0.0;
                self.knob.current = self.knob.target;
                for s in &mut self.slots {
                    if s.block.listens() {
                        s.block.idle(buf);
                    }
                }
                return;
            }
            self.running = true;
            self.quiet = 0;
            self.eval();
            let cx = Cx {
                clock,
                n,
                offset: 0,
                length,
                sr: self.sr,
            };
            for s in &mut self.slots {
                s.block.start(&s.live, &cx);
            }
        }
        let mut peak = 0f32;
        let mut ons = [0f64; CHUNK];
        for start in (0..n).step_by(CHUNK) {
            let m = CHUNK.min(n - start);
            for _ in 0..m {
                self.knob.next(self.k_knob);
            }
            self.eval();
            let trail = self.trails();
            let auto = self.mix[mix::AUTO_LEVEL] >= 0.5;
            let headroom = 10f64.powf(self.mix[mix::HEADROOM] / 10.0);
            let cx = Cx {
                clock,
                n,
                offset: start,
                length,
                sr: self.sr,
            };
            let chunk = &mut buf[2 * start..2 * (start + m)];
            let wet = &mut self.wet[..2 * m];
            for f in 0..m {
                ons[f] = self.on.next(self.k_switch);
                let send = if trail { ons[f] as f32 } else { 1.0 };
                wet[2 * f] = chunk[2 * f] * send;
                wet[2 * f + 1] = chunk[2 * f + 1] * send;
            }
            for s in &mut self.slots {
                if !s.bypass {
                    s.block.process(wet, &s.live, &cx);
                }
            }
            let to = [self.mix[mix::DRY], self.mix[mix::WET], self.mix[mix::OUT]];
            let from = self.gains;
            self.gains = to;
            for f in 0..m {
                let t = (f + 1) as f64 / m as f64;
                let g = |i: usize| from[i] + (to[i] - from[i]) * t;
                let on = ons[f];
                let dry = 1.0 + (g(0) - 1.0) * on;
                let wet_g = g(1) * if trail { 1.0 } else { on };
                let out = 1.0 + (g(2) - 1.0) * on;
                let mut kept = [0.0; 2];
                let mut w = [0.0; 2];
                let (mut dry_sq, mut kept_sq, mut wet_sq, mut cross) = (0.0, 0.0, 0.0, 0.0);
                for ch in 0..2 {
                    let x = chunk[2 * f + ch] as f64;
                    w[ch] = wet[2 * f + ch] as f64 * wet_g;
                    peak = peak.max(w[ch].abs() as f32);
                    kept[ch] = x * dry;
                    dry_sq += x * x;
                    kept_sq += kept[ch] * kept[ch];
                    wet_sq += w[ch] * w[ch];
                    cross += kept[ch] * w[ch];
                }
                if auto {
                    // Repeats land on later beats and pile up: keep the whole from
                    // getting much louder than the dry input (while there is one), by
                    // turning the wet down, never the track. With the wet at gain l the
                    // whole's power is kept + 2·l·cross + l²·wet (repeats on the beat
                    // add to the track's own hits): the most l can be is where that
                    // meets the headroom.
                    self.dry_ms += (dry_sq - self.dry_ms) * self.k_match;
                    self.kept_ms += (kept_sq - self.kept_ms) * self.k_match;
                    self.wet_ms += (wet_sq - self.wet_ms) * self.k_match;
                    self.cross_ms += (cross - self.cross_ms) * self.k_match;
                    let most = self.dry_ms * headroom;
                    let (k, c, w) = (self.kept_ms, self.cross_ms, self.wet_ms);
                    let target = if self.dry_ms > DRY_FLOOR && w > 1e-12 && k + 2.0 * c + w > most {
                        let room = (c * c + w * (most - k)).max(0.0);
                        ((room.sqrt() - c) / w).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    let k = if target < self.level {
                        self.k_duck
                    } else {
                        self.k_recover
                    };
                    self.level += (target - self.level) * k;
                } else {
                    self.level = 1.0;
                }
                chunk[2 * f] = ((kept[0] + w[0] * self.level) * out) as f32;
                chunk[2 * f + 1] = ((kept[1] + w[1] * self.level) * out) as f32;
            }
        }
        // Off, and either it doesn't trail, or its sound has been silent for as long
        // as any block can hold on to it: over.
        if self.on.target == 0.0 && self.on.current == 0.0 {
            let trail = self.trails();
            let memory = self
                .slots
                .iter()
                .map(|s| s.block.memory())
                .max()
                .unwrap_or(0);
            if !trail {
                self.stop();
            } else if peak < SILENT {
                self.quiet += n;
                if self.quiet > memory + n {
                    self.stop();
                }
            } else {
                self.quiet = 0;
            }
        } else {
            self.quiet = 0;
        }
    }
}

/// [`Program::set_param`]'s block number for the mix stage.
pub const MIX_BLOCK: u8 = u8::MAX;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fx::blocks::BlockKind;
    use crate::fx::param::Shape;
    use crate::fx::patch::BlockSpec;

    const SR: f64 = 48_000.0;

    fn run(p: &mut Program, frames: usize, input: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames);
        let mut beat = 0.0;
        let bpf = 120.0 / 60.0 / SR;
        for start in (0..frames).step_by(256) {
            let n = 256.min(frames - start);
            let mut buf: Vec<f32> = (0..n).flat_map(|f| [input(start + f); 2]).collect();
            beat += n as f64 * bpf;
            p.process(&mut buf, &BeatClock::steady(120.0, beat, SR), 1.0);
            out.extend(buf.chunks(2).map(|c| c[0]));
        }
        out
    }

    fn map(target: &str, from: f64, to: f64) -> KnobMap {
        KnobMap {
            target: target.into(),
            from,
            to,
            shape: Shape::Linear,
            log: false,
            over: None,
        }
    }

    /// An empty chain with the output turned up: the knob is a plain volume, and it
    /// goes past the dry level.
    #[test]
    fn the_knob_can_boost_past_the_dry_level() {
        let mut patch = Patch::new("Boost");
        patch.knob.push(map("mix.out", 1.0, 2.0));
        patch.mix.insert("wet".into(), 0.0);
        let mut p = Program::new(&patch, SR, &Limits::default(), 1, 1.0).unwrap();
        p.set_on(true);
        let out = run(&mut p, 4800, |_| 0.25);
        assert!((out[4000] - 0.5).abs() < 1e-3, "{}", out[4000]);
        // Off again: back to the dry level, and stopped.
        p.set_on(false);
        let out = run(&mut p, 4800, |_| 0.25);
        assert_eq!(out[4000], 0.25);
        assert!(!p.busy());
    }

    /// A balance (dry down as wet comes up) at half turn is half of each.
    #[test]
    fn the_knob_can_be_a_balance() {
        let mut patch = Patch::new("Balance");
        patch.blocks.push(BlockSpec::new("gate", BlockKind::Gate));
        patch.knob.push(map("mix.dry", 1.0, 0.0));
        patch.knob.push(map("mix.wet", 0.0, 1.0));
        let mut p = Program::new(&patch, SR, &Limits::default(), 1, 0.5).unwrap();
        let (mix, _) = p.values_at(0.5);
        assert_eq!((mix[mix::DRY], mix[mix::WET]), (0.5, 0.5));
    }

    /// Auto level holds a loud wet down to the headroom by turning the wet down: the
    /// track itself plays on at its own level.
    #[test]
    fn auto_level_turns_down_the_wet_not_the_track() {
        let mut patch = Patch::new("Loud");
        // The wet: the input taken out, a loud tone of its own put in.
        let mut eq = BlockSpec::new("eq", BlockKind::Eq);
        for band in ["low", "mid", "high"] {
            eq.params.insert(band.into(), 0.0);
        }
        let mut osc = BlockSpec::new("osc", BlockKind::Oscillator);
        osc.params.insert("level".into(), 1.0);
        patch.blocks.extend([eq, osc]);
        patch.mix.insert("wet".into(), 2.0);
        patch.mix.insert("auto_level".into(), 1.0);
        let mut p = Program::new(&patch, SR, &Limits::default(), 1, 1.0).unwrap();
        p.set_on(true);
        let track = |f: usize| (f as f32 * 0.07).sin() * 0.5;
        let n = (SR * 3.0) as usize;
        let out = run(&mut p, n, track);
        // Over the last second: how much of the track is in the output (projected
        // onto it), and how loud the whole is next to the track.
        let last = n - SR as usize..n;
        let tt: f32 = last.clone().map(|f| track(f) * track(f)).sum();
        let ot: f32 = last.clone().map(|f| out[f] * track(f)).sum();
        let oo: f32 = last.clone().map(|f| out[f] * out[f]).sum();
        assert!((ot / tt - 1.0).abs() < 0.03, "the track at {}", ot / tt);
        let louder = 10.0 * (oo / tt).log10();
        assert!(louder < 3.3 && louder > 2.0, "{louder} dB over the track");
    }

    /// An edit to the same chain takes over what's ringing.
    #[test]
    fn an_edit_keeps_the_tail() {
        let mut patch = Patch::new("Echo");
        patch.blocks.push(BlockSpec::new("delay", BlockKind::Delay));
        let mut p = Program::new(&patch, SR, &Limits::default(), 1, 1.0).unwrap();
        p.set_on(true);
        run(&mut p, 12_000, |f| (f as f32 * 0.05).sin());
        patch.blocks[0].params.insert("feedback".into(), 0.9);
        let mut q = Program::new(&patch, SR, &Limits::default(), 2, 1.0).unwrap();
        assert!(q.same_shape(&p));
        q.absorb(&mut p);
        q.set_on(false);
        let tail = run(&mut q, 24_000, |_| 0.0);
        assert!(tail.iter().any(|s| s.abs() > 0.1), "the repeats went on");
        assert!(!p.busy());
    }
}
