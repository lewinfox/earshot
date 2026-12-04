//! One effect unit: the effect it runs ([`Program`]), the one it ran before while
//! that rings out, and its release effect. Its settings ([`FxUnitState`]) are the
//! same whatever the effect: on, length, level, target, tempo.

use super::blocks::Limits;
use super::program::Program;
use super::{BeatClock, FxCmd, FxRelease, FxUnitState, TAP_BPM, factory, step_beats};
use crate::command::Set;

/// The number a unit's release program goes by (never shown).
const RELEASE_ID: u32 = u32::MAX;

pub struct FxUnit {
    state: FxUnitState,
    sr: f64,
    program: Box<Program>,
    /// The effect before this one, ringing out (an echo's tail goes on under Trans).
    fading: Option<Box<Program>>,
    /// What [`FxCmd::Release`] rings out with.
    release: Box<Program>,
    /// Frames left of a release taking in the input.
    releasing: usize,
    /// A program done with, for the engine to free off the audio thread.
    garbage: Option<Box<Program>>,
}

/// Factory effect `id` built for a unit.
fn factory_program(id: &str, sr: f64, program: u32, knob: f64) -> Box<Program> {
    let patch = factory::get(id).expect("factory effects load");
    Box::new(Program::new(&patch, sr, &Limits::default(), program, knob).expect("and build"))
}

impl FxUnit {
    /// A unit with `state`, running the default effect until it's given its own
    /// ([`FxUnit::load`]). (Allocates: not on the audio thread.)
    pub fn new(sr: f64, state: FxUnitState) -> FxUnit {
        let default = factory::DEFAULT;
        let id = factory::program_id(&factory::key(default));
        let mut u = FxUnit {
            state,
            sr,
            program: factory_program(default, sr, id, state.level),
            fading: None,
            release: factory_program(state.release.preset(), sr, RELEASE_ID, state.level),
            releasing: 0,
            garbage: None,
        };
        // The ON button cuts the effect dead; only a release rings out.
        u.program.set_trail(Some(false));
        u.release.set_trail(Some(true));
        u.state.program = id;
        u.set(FxUnitState {
            program: id,
            ..state
        });
        u
    }

    pub fn state(&self) -> FxUnitState {
        self.state
    }

    /// The running effect.
    pub fn program(&self) -> &Program {
        &self.program
    }

    /// Take on all of `s` (a restore). Its program comes separately.
    pub fn set(&mut self, s: FxUnitState) {
        self.state.program = s.program;
        self.apply(FxCmd::Beats(s.beats));
        self.apply(FxCmd::Level(s.level));
        self.apply(FxCmd::Target(s.target));
        self.apply(FxCmd::ReleaseKind(s.release));
        self.apply(match s.tap_bpm {
            Some(b) => FxCmd::TapBpm(b),
            None => FxCmd::TempoAuto,
        });
        self.apply(FxCmd::Cue(Set::from_bool(s.cue)));
        self.apply(FxCmd::Enabled(Set::from_bool(s.enabled)));
    }

    /// Whether the effect is running for anyone: the mix (on) or the headphones
    /// (FX CUE).
    fn running(s: &FxUnitState) -> bool {
        s.enabled || s.cue
    }

    /// Run `program` from now on. The same chain of blocks (an edit of the same
    /// effect) takes over what's ringing; another effect starts fresh while the old
    /// one rings out. A different effect starts at its own default length. Returns a
    /// program to free (off the audio thread).
    pub fn load(&mut self, mut program: Box<Program>) -> Option<Box<Program>> {
        let other = program.id() != self.state.program;
        self.state.program = program.id();
        let range = program.beats();
        self.state.beats = if other {
            range.default
        } else {
            range.clamp(self.state.beats)
        };
        program.set_trail(Some(false));
        program.set_knob(self.state.level);
        program.set_on(Self::running(&self.state));
        if program.same_shape(&self.program) {
            program.absorb(&mut self.program);
            program.set_on(Self::running(&self.state));
            return Some(std::mem::replace(&mut self.program, program));
        }
        let mut old = std::mem::replace(&mut self.program, program);
        old.set_on(false);
        if !old.busy() {
            return Some(old);
        }
        self.fading.replace(old)
    }

    /// A program done with since last asked, to free off the audio thread.
    pub fn take_garbage(&mut self) -> Option<Box<Program>> {
        self.garbage.take()
    }

    pub fn apply(&mut self, cmd: FxCmd) {
        let range = self.program.beats();
        let s = &mut self.state;
        match cmd {
            FxCmd::Enabled(set) => {
                let was = Self::running(s);
                s.enabled = set.apply(s.enabled);
                // Each time it comes on it starts afresh (a roll catches again).
                if Self::running(s) && !was {
                    self.program.retrigger();
                }
            }
            FxCmd::Cue(set) => {
                let was = Self::running(s);
                s.cue = set.apply(s.cue);
                if Self::running(s) && !was {
                    self.program.retrigger();
                }
            }
            FxCmd::Beats(b) if b.is_finite() => s.beats = range.clamp(b),
            FxCmd::Level(l) if l.is_finite() => s.level = l.clamp(0.0, 1.0),
            FxCmd::Beats(_) | FxCmd::Level(_) => {}
            FxCmd::BeatsStep(dir) => s.beats = range.clamp(step_beats(s.beats, dir)),
            // Resolved by the renderer, which knows the decks.
            FxCmd::NextTarget => {}
            FxCmd::ReleaseKind(r) => {
                if r != s.release {
                    s.release = r;
                    // Release kinds are built in: there's only the one so far.
                    debug_assert_eq!(r, FxRelease::Echo);
                }
            }
            FxCmd::TapBpm(b) if b.is_finite() => {
                s.tap_bpm = Some(b.clamp(*TAP_BPM.start(), *TAP_BPM.end()))
            }
            FxCmd::TapBpm(_) => {}
            FxCmd::TempoAuto => s.tap_bpm = None,
            FxCmd::Release => {
                // Nothing to release unless it's on.
                if s.enabled {
                    s.enabled = false;
                    // Set in `process`, once the beat length is known there.
                    self.releasing = usize::MAX;
                }
            }
            FxCmd::Target(t) => {
                // A tail doesn't follow the unit to another channel.
                if t != s.target {
                    self.program.cut();
                    self.release.cut();
                    self.releasing = 0;
                    if let Some(f) = self.fading.take() {
                        self.garbage = Some(f);
                    }
                }
                s.target = t;
            }
            FxCmd::Param {
                block,
                param,
                value,
            } => self.program.set_param(block, param, value),
            FxCmd::Bypass { block, bypass } => self.program.set_bypass(block, bypass),
        }
        let s = self.state;
        self.program.set_knob(s.level);
        self.release.set_knob(s.level);
        if let Some(f) = &mut self.fading {
            f.set_knob(s.level);
        }
        self.program.set_on(Self::running(&s));
        // Turned back on: the release is over.
        if s.enabled {
            self.releasing = 0;
            self.release.set_on(false);
        }
    }

    /// Whether it's doing anything (on, or a tail still ringing).
    pub fn busy(&self) -> bool {
        Self::running(&self.state)
            || self.releasing > 0
            || self.program.busy()
            || self.release.busy()
            || self.fading.as_ref().is_some_and(|f| f.busy())
    }

    /// Run on one block of interleaved stereo, in place.
    pub fn process(&mut self, buf: &mut [f32], clock: &BeatClock) {
        let beats = self.state.beats;
        if self.releasing > 0 {
            // A release takes in one length of the input, then stops taking any.
            let n = buf.len() / 2;
            if self.releasing == usize::MAX {
                self.releasing = (beats * clock.secs_per_beat * self.sr).max(1.0) as usize;
            }
            self.release.set_on(true);
            self.releasing = self.releasing.saturating_sub(n);
            if self.releasing == 0 {
                self.release.set_on(false);
            }
        }
        self.program.process(buf, clock, beats);
        if let Some(f) = &mut self.fading {
            f.process(buf, clock, beats);
            if !f.busy() && self.garbage.is_none() {
                self.garbage = self.fading.take();
            }
        }
        self.release.process(buf, clock, beats);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::DeckId;
    use crate::fx::{FxTarget, MAX_BEATS, MIN_BEATS, SWITCH_SECS};

    const SR: f64 = 48_000.0;

    fn program(id: &str) -> Box<Program> {
        factory_program(id, SR, factory::program_id(&factory::key(id)), 0.5)
    }

    /// A unit running factory effect `id`, on, at `beats` and `level`, already faded
    /// in (so the numbers below are exact).
    fn unit(id: &str, beats: f64, level: f64) -> FxUnit {
        let mut u = FxUnit::new(SR, FxUnitState::default());
        u.load(program(id));
        u.apply(FxCmd::Beats(beats));
        u.apply(FxCmd::Level(level));
        u.apply(FxCmd::Enabled(Set::On));
        u.program.skip_fades();
        u
    }

    /// Run `frames` of `input(frame)` through `u` at a steady 120 BPM from beat 0, in
    /// 256-frame blocks; the left channel out.
    fn run(u: &mut FxUnit, frames: usize, input: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames);
        let mut beat = 0.0;
        let bpf = 120.0 / 60.0 / SR;
        for start in (0..frames).step_by(256) {
            let n = 256.min(frames - start);
            let mut buf: Vec<f32> = (0..n).flat_map(|f| [input(start + f); 2]).collect();
            beat += n as f64 * bpf;
            u.process(&mut buf, &BeatClock::steady(120.0, beat, SR));
            out.extend(buf.chunks(2).map(|c| c[0]));
        }
        out
    }

    #[test]
    fn echo_repeats_on_the_beat_and_fades() {
        // One click at the start; 1 beat at 120 BPM is half a second.
        let mut u = unit("echo", 1.0, 1.0);
        let out = run(&mut u, (SR * 2.2) as usize, |f| (f == 0) as u8 as f32);
        let beat = (SR * 0.5) as usize;
        let around = |at: usize| {
            out[at - 200..at + 200]
                .iter()
                .fold(0f32, |m, s| m.max(s.abs()))
        };
        // The dry click, then repeats a beat apart, each quieter than the last.
        assert_eq!(out[0], 1.0);
        let (r1, r2, r3) = (around(beat), around(2 * beat), around(3 * beat));
        assert!(r1 > 0.5, "first repeat {r1}");
        assert!(r2 < r1 && r3 < r2, "{r1} {r2} {r3}");
        // Nothing between them.
        assert!(around(beat / 2) < 1e-3);
    }

    /// The ON button cuts the effect: no tail rings on (the level knob is for fading
    /// it out, a release for ringing it out).
    #[test]
    fn switching_off_cuts_the_tail() {
        for id in factory::ids() {
            let mut u = unit(id, 1.0, 1.0);
            let tone = |f: usize| (f as f32 * 0.05).sin() * 0.5;
            run(&mut u, (SR * 0.5) as usize, tone);
            u.apply(FxCmd::Enabled(Set::Off));
            // Faded out within the switch time, then nothing.
            let fade = (SR * SWITCH_SECS * 20.0) as usize;
            let tail = run(&mut u, fade + 4800, |_| 0.0);
            let peak = tail[fade..].iter().fold(0f32, |m, s| m.max(s.abs()));
            assert!(peak < 1e-4, "{id} stopped: {peak}");
            assert!(!u.busy(), "{id}");
        }
    }

    /// On music the repeats land on later beats and pile up; the echo turns the whole
    /// down so it's never more than 3 dB louder than the track without it.
    #[test]
    fn echo_makes_the_track_only_a_little_louder() {
        let mut u = unit("echo", 1.0, 1.0);
        // A kick-like thump every beat (120 BPM), for 8 s.
        let beat = (SR * 0.5) as usize;
        let thump = |f: usize| {
            let t = (f % beat) as f32 / SR as f32;
            (t * 60.0 * std::f32::consts::TAU).sin() * (-t * 12.0).exp() * 0.8
        };
        let n = (SR * 8.0) as usize;
        let out = run(&mut u, n, thump);
        let rms = |s: &mut dyn Iterator<Item = f32>| {
            let v: Vec<f32> = s.collect();
            (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt()
        };
        // The last 4 s, once the repeats have built up.
        let dry = rms(&mut (n / 2..n).map(thump));
        let wet = rms(&mut out[n / 2..].iter().copied());
        assert!(wet <= dry * 1.06 * 2f32.sqrt(), "{wet} vs dry {dry}");
        assert!(wet > dry * 1.2, "the echo adds to it: {wet} vs dry {dry}");
        // And the echo is still in it: it isn't just the dry.
        let diff = rms(&mut (n / 2..n).map(|f| out[f] - thump(f)));
        assert!(diff > dry * 0.1, "{diff}");
    }

    #[test]
    fn echo_at_zero_level_is_dry() {
        let mut u = unit("echo", 0.5, 0.0);
        let tone = |f: usize| (f as f32 * 0.01).sin();
        let out = run(&mut u, (SR * 1.0) as usize, tone);
        for (f, s) in out.iter().enumerate() {
            assert!((s - tone(f)).abs() < 1e-6, "frame {f}");
        }
    }

    #[test]
    fn trans_cuts_the_second_half_of_each_cycle() {
        // Half-beat cycles at 120 BPM: open 0..125 ms, cut 125..250 ms, and so on.
        let mut u = unit("trans", 0.5, 1.0);
        let out = run(&mut u, (SR * 1.0) as usize, |_| 1.0);
        let ms = |t: f64| out[(t / 1000.0 * SR) as usize];
        for cycle in 0..4 {
            let t0 = cycle as f64 * 250.0;
            assert!(ms(t0 + 60.0) > 0.99, "open in cycle {cycle}");
            assert!(ms(t0 + 190.0) < 0.01, "cut in cycle {cycle}");
        }
    }

    #[test]
    fn halving_and_doubling_retime_the_effects() {
        // Echo at 1 beat (0.5 s at 120 BPM), halved: once the time has glided over,
        // a click's first repeat comes a quarter second later.
        let mut u = unit("echo", 1.0, 1.0);
        u.apply(FxCmd::BeatsStep(-1));
        assert_eq!(u.state().beats, 0.5);
        run(&mut u, (SR * 1.0) as usize, |_| 0.0);
        let out = run(&mut u, (SR * 0.6) as usize, |f| (f == 0) as u8 as f32);
        let peak_at = |from: f64, to: f64| {
            out[(from * SR) as usize..(to * SR) as usize]
                .iter()
                .fold(0f32, |m, s| m.max(s.abs()))
        };
        assert!(peak_at(0.24, 0.26) > 0.5, "a repeat at 1/2 beat");
        assert!(peak_at(0.05, 0.23) < 1e-3, "nothing before it");

        // Trans at 1 beat, doubled to 2: open for a whole beat, cut for the next.
        let mut u = unit("trans", 1.0, 1.0);
        u.apply(FxCmd::BeatsStep(1));
        let out = run(&mut u, (SR * 1.0) as usize, |_| 1.0);
        let at = |t: f64| out[(t * SR) as usize];
        assert!(
            at(0.3) > 0.99 && at(0.45) > 0.99,
            "open through the first beat"
        );
        assert!(at(0.6) < 0.01 && at(0.9) < 0.01, "cut through the second");
    }

    /// The level sets how far the volume comes down and how sharply: a shallow swell
    /// at the bottom of the knob, a chop at the top.
    #[test]
    fn trans_level_sets_the_depth_and_the_sharpness() {
        // One-beat cycles at 120 BPM: up for 0..0.25 s, down for 0.25..0.5 s.
        let wave = |level: f64| {
            let mut u = unit("trans", 1.0, level);
            run(&mut u, (SR * 0.5) as usize, |_| 1.0)
        };
        let at = |out: &[f32], secs: f64| out[(secs * SR) as usize] as f64;
        // How far down, in the middle of the down half: more than half way by a
        // quarter level, nearly all the way by half, all the way at full.
        for (level, floor) in [(0.25, 0.4219), (0.5, 0.125), (1.0, 0.0)] {
            let out = wave(level);
            assert!((at(&out, 0.125) - 1.0).abs() < 0.01, "{level}: up");
            let low = at(&out, 0.375);
            assert!((low - floor).abs() < 0.01, "{level}: down to {low}");
        }
        // How sharply: an eighth of the way into the down half, a low level is still
        // on its way down, and full level is already there.
        let part = |level: f64| {
            let out = wave(level);
            (1.0 - at(&out, 0.25 + 0.03125)) / (1.0 - at(&out, 0.375))
        };
        assert!(part(0.1) < 0.9, "a swell at low level: {}", part(0.1));
        assert!(part(0.5) > part(0.1), "sharper by half way");
        assert!(part(1.0) > 0.98, "a chop at full: {}", part(1.0));
    }

    #[test]
    fn switched_off_is_untouched() {
        for id in factory::ids() {
            let mut u = FxUnit::new(SR, FxUnitState::default());
            u.load(program(id));
            let tone = |f: usize| (f as f32 * 0.01).sin();
            let out = run(&mut u, 10_000, tone);
            for (f, s) in out.iter().enumerate() {
                assert_eq!(*s, tone(f), "{id} frame {f}");
            }
            assert!(!u.busy(), "{id}");
        }
    }

    /// A release turns the effect off and catches a beat of the track in the echo,
    /// which rings on while the track plays on dry.
    #[test]
    fn release_echoes_out() {
        for id in factory::ids() {
            let mut u = unit(id, 1.0, 1.0);
            let tone = |f: usize| (f as f32 * 0.05).sin() * 0.5;
            run(&mut u, (SR * 0.5) as usize, tone);
            u.apply(FxCmd::Release);
            assert!(!u.state().enabled, "{id} is off");
            assert!(u.busy());
            // The beat after the release takes in the tone; then silence in, and the
            // echo goes on.
            run(&mut u, (SR * 0.5) as usize, tone);
            let tail = run(&mut u, (SR * 0.5) as usize, |_| 0.0);
            let peak = tail.iter().fold(0f32, |m, s| m.max(s.abs()));
            assert!(peak > 0.05, "{id}'s release rang on: {peak}");
            run(&mut u, (SR * 60.0) as usize, |_| 0.0);
            assert!(!u.busy(), "{id}'s tail ended");
        }
        // Off already: nothing to release.
        let mut u = FxUnit::new(SR, FxUnitState::default());
        u.apply(FxCmd::Release);
        assert!(!u.busy());
    }

    /// Switching from Echo to Trans fades the echo out (its tail goes too), then
    /// the echo's program is handed back to be freed.
    #[test]
    fn a_new_effect_fades_the_old_one_out() {
        let mut u = unit("echo", 1.0, 1.0);
        let tone = |f: usize| (f as f32 * 0.05).sin() * 0.5;
        run(&mut u, (SR * 0.5) as usize, tone);
        assert!(
            u.load(program("trans")).is_none(),
            "the echo is still fading"
        );
        assert_eq!(u.state().beats, 0.5, "Trans starts at its own length");
        u.apply(FxCmd::Enabled(Set::Off));
        let fade = (SR * SWITCH_SECS * 20.0) as usize;
        let tail = run(&mut u, fade + 4800, |_| 0.0);
        assert!(
            tail[fade..].iter().all(|s| s.abs() < 1e-4),
            "the echo stopped"
        );
        let mut freed = false;
        for _ in 0..4 {
            run(&mut u, 256, |_| 0.0);
            freed |= u.take_garbage().is_some();
        }
        assert!(freed && !u.busy());
    }

    /// A parameter set on the running effect changes the sound at once.
    #[test]
    fn parameters_can_be_set_while_it_runs() {
        let mut u = unit("echo", 1.0, 1.0);
        // The delay's time (its parameter 0) to half the length: the first repeat of
        // a click comes at a quarter second, once the glide is over.
        u.apply(FxCmd::Param {
            block: 0,
            param: 0,
            value: 0.5,
        });
        run(&mut u, (SR * 1.0) as usize, |_| 0.0);
        let out = run(&mut u, (SR * 0.6) as usize, |f| (f == 0) as u8 as f32);
        let peak = out[(0.24 * SR) as usize..(0.26 * SR) as usize]
            .iter()
            .fold(0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.5, "{peak}");
    }

    #[test]
    fn settings_are_clamped() {
        let mut u = FxUnit::new(SR, FxUnitState::default());
        u.apply(FxCmd::Beats(100.0));
        u.apply(FxCmd::Level(-1.0));
        assert_eq!(u.state().beats, MAX_BEATS);
        assert_eq!(u.state().level, 0.0);
        u.apply(FxCmd::Beats(f64::NAN));
        assert_eq!(u.state().beats, MAX_BEATS);
        u.apply(FxCmd::Enabled(Set::Toggle));
        assert!(u.state().enabled);
    }

    #[test]
    fn steps_and_targets() {
        assert_eq!(step_beats(1.0, 1), 2.0);
        assert_eq!(step_beats(1.0, -1), 0.5);
        assert_eq!(step_beats(0.5, -1), 0.25);
        assert_eq!(step_beats(16.0, 1), 16.0);
        assert_eq!(step_beats(1.0 / 16.0, -1), 1.0 / 16.0);
        // Halving down from 1 beat and doubling back lands on 1 exactly.
        let mut b = 1.0;
        for _ in 0..4 {
            b = step_beats(b, -1);
        }
        assert_eq!(b, MIN_BEATS);
        for _ in 0..4 {
            b = step_beats(b, 1);
        }
        assert_eq!(b, 1.0);
        let a = FxTarget::Deck(DeckId::new(0).unwrap());
        let b = FxTarget::Deck(DeckId::new(1).unwrap());
        assert_eq!(a.next(2), b);
        assert_eq!(b.next(2), FxTarget::Master);
        assert_eq!(FxTarget::Master.next(2), a);
    }
}
