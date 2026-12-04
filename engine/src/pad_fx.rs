//! Pad effects: one momentary effect slot per deck, for a controller's PAD FX pads.
//! An effect is on while its pad is held and off when it's let go
//! ([`crate::DeckCmd::PadFx`]).
//!
//! The slot sits straight after the deck's channel (gain, EQ, filter), before its
//! fader, and has nothing to do with the effect units ([`crate::fx`]), which come
//! after the fader. It runs in time with its own deck.
//!
//! Each pad effect is an effect program ([`crate::fx::Program`]) built from the same
//! blocks as the units' effects:
//!
//! - Echo and Trans are the effect units' own factory effects.
//! - Roll catches the sound from the press, for its length, and repeats it.
//! - The filter sweeps close a low-pass (or open a high-pass) and bring it back, once
//!   every length, starting from wide open at the press.
//! - Reverb: its length is how long the tail takes to die away.
//! - Vinyl brake slows the sound to a stop over its length, like a turntable switched
//!   off; back spin plays it backwards, fast, slowing to a stop. Both work on a
//!   recording of the channel, not on the deck: the track plays on underneath, and is
//!   where it would have been when the pad is let go.
//!
//! Echo and Reverb ring out after the pad is let go; the others stop with it.
//!
//! Everything is allocated in [`PadFxSlot::new`]; nothing allocates on the audio
//! thread.

use crate::fx::{
    BeatClock, BlockKind, BlockSpec, Limits, MAX_BEATS, MIN_BEATS, Patch, Program, factory,
};

/// The longest pad echo, roll or tape, seconds. Longer ones are cut to this.
const MAX_SECS: f64 = 5.0;
/// How loud a pad echo's repeats are (the effect units' level).
const ECHO_LEVEL: f64 = 0.7;

/// A filter sweep's far end: the low-pass comes down to here, the high-pass up to
/// here (Hz).
const SWEEP_LOW_HZ: f64 = 150.0;
const SWEEP_HIGH_HZ: f64 = 6000.0;
/// The sweep's resonance (a Q of 1).
const SWEEP_RESONANCE: f64 = 0.307;
/// The shortest and longest reverb tail, ms (to -60 dB).
const REVERB_MS: std::ops::RangeInclusive<f64> = 200.0..=8000.0;
/// How fast a back spin starts, times normal speed (backwards).
const SPIN_SPEED: f64 = 4.0;

/// Which effect a pad plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PadFxKind {
    /// Repeats in time with the beat. Rings out after the pad is let go.
    Echo,
    /// Cuts the sound in and out in time with the beat.
    Trans,
    /// Catches the sound from the press and repeats it.
    Roll,
    /// A low-pass filter that closes and opens again, once every length.
    LowPass,
    /// A high-pass filter, likewise.
    HighPass,
    /// Rings out after the pad is let go.
    Reverb,
    /// Slows to a stop, like a turntable switched off.
    Brake,
    /// Spins backwards, slowing to a stop.
    Spin,
}

impl PadFxKind {
    pub const ALL: [PadFxKind; 8] = [
        PadFxKind::Echo,
        PadFxKind::Trans,
        PadFxKind::Roll,
        PadFxKind::LowPass,
        PadFxKind::HighPass,
        PadFxKind::Reverb,
        PadFxKind::Brake,
        PadFxKind::Spin,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            PadFxKind::Echo => "Echo",
            PadFxKind::Trans => "Trans",
            PadFxKind::Roll => "Roll",
            PadFxKind::LowPass => "LPF",
            PadFxKind::HighPass => "HPF",
            PadFxKind::Reverb => "Reverb",
            PadFxKind::Brake => "V.Brake",
            PadFxKind::Spin => "Back Spin",
        }
    }
}

/// A pad's effect: which, and its length in beats (the echo time, the Trans and
/// sweep cycle, the roll, how long a brake or spin takes to stop, how long the
/// reverb's tail is). Kept within [`MIN_BEATS`]..[`MAX_BEATS`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PadFx {
    pub kind: PadFxKind,
    pub beats: f64,
}

impl PadFx {
    pub const fn new(kind: PadFxKind, beats: f64) -> PadFx {
        PadFx { kind, beats }
    }
}

// ---- the effects ----------------------------------------------------------------------

/// A one-block effect: `block` all wet, stopping dead when it's off unless it
/// `trails` (then it's added to the sound and rings out).
fn one_block(kind: BlockKind, params: &[(&str, f64)], trails: bool) -> Patch {
    let mut patch = Patch::new(kind.name());
    let mut b = BlockSpec::new("b", kind);
    for (k, v) in params {
        b.params.insert(k.to_string(), *v);
    }
    patch.blocks.push(b);
    patch.mix.insert("dry".into(), trails as u8 as f64);
    patch.mix.insert("trail".into(), trails as u8 as f64);
    patch
}

/// The effect `kind` plays, and its knob.
fn patch(kind: PadFxKind) -> (Patch, f64) {
    let factory = |id| factory::get(id).expect("factory effects load");
    // The sweep's depth: from wide open to its far end, in octaves.
    let low = -(20_000f64 / SWEEP_LOW_HZ).log2();
    let high = (SWEEP_HIGH_HZ / 20.0).log2();
    let sweep = |mode: f64, cutoff: f64, depth: f64| {
        one_block(
            BlockKind::Filter,
            &[
                ("mode", mode),
                ("cutoff", cutoff),
                ("resonance", SWEEP_RESONANCE),
                ("depth", depth),
                ("rate", 1.0),
                // From wide open at the press.
                ("sync", 2.0),
            ],
            false,
        )
    };
    match kind {
        PadFxKind::Echo => (factory(factory::ECHO), ECHO_LEVEL),
        PadFxKind::Trans => (factory(factory::TRANS), 1.0),
        PadFxKind::Roll => (one_block(BlockKind::Roll, &[], false), 1.0),
        PadFxKind::LowPass => (sweep(0.0, 20_000.0, low), 1.0),
        PadFxKind::HighPass => (sweep(1.0, 20.0, high), 1.0),
        PadFxKind::Reverb => (one_block(BlockKind::Reverb, &[], true), 1.0),
        PadFxKind::Brake => (one_block(BlockKind::Tape, &[("mode", 0.0)], false), 1.0),
        PadFxKind::Spin => (
            one_block(
                BlockKind::Tape,
                &[("mode", 1.0), ("spin", SPIN_SPEED)],
                false,
            ),
            1.0,
        ),
    }
}

// ---- the slot -----------------------------------------------------------------------

/// A deck's pad effect slot: the effect held now, if any, and each effect's program
/// (an echo's tail rings on under the next pad's effect).
pub struct PadFxSlot {
    held: Option<PadFx>,
    /// The held effect hasn't started yet: it does at the next block, which knows
    /// the tempo.
    starting: bool,
    /// Each kind's program and its length in beats, in [`PadFxKind::ALL`]'s order.
    fx: Vec<(Box<Program>, f64)>,
}

impl PadFxSlot {
    pub fn new(sr: f64) -> PadFxSlot {
        let limits = Limits {
            max_delay_secs: MAX_SECS,
        };
        PadFxSlot {
            held: None,
            starting: false,
            fx: PadFxKind::ALL
                .iter()
                .map(|&k| {
                    let (patch, knob) = patch(k);
                    let p = Program::new(&patch, sr, &limits, 0, knob).expect("pad effects build");
                    (Box::new(p), 1.0)
                })
                .collect(),
        }
    }

    fn at(kind: PadFxKind) -> usize {
        PadFxKind::ALL.iter().position(|k| *k == kind).unwrap_or(0)
    }

    /// Kind `kind`'s program.
    #[cfg(test)]
    fn program(&self, kind: PadFxKind) -> &Program {
        &self.fx[Self::at(kind)].0
    }

    /// The effect held now.
    pub fn held(&self) -> Option<PadFx> {
        self.held
    }

    /// A pad pressed (its effect), or the held one let go (`None`). A press while
    /// another effect is held takes its place.
    pub fn set(&mut self, fx: Option<PadFx>) {
        // Whatever was on goes off; echo and reverb ring out.
        for (p, _) in &mut self.fx {
            p.set_on(false);
        }
        self.held = fx.filter(|fx| fx.beats.is_finite()).map(|fx| PadFx {
            beats: fx.beats.clamp(MIN_BEATS, MAX_BEATS),
            ..fx
        });
        self.starting = self.held.is_some();
        if let Some(fx) = self.held {
            let (p, beats) = &mut self.fx[Self::at(fx.kind)];
            *beats = fx.beats;
            p.set_on(true);
            p.retrigger();
        }
    }

    /// Whether it's doing anything: an effect held, or a tail still ringing.
    pub fn busy(&self) -> bool {
        self.held.is_some() || self.fx.iter().any(|(p, _)| p.busy())
    }

    /// Run on one block of the deck's channel (interleaved stereo), in place. Call
    /// it every block, busy or not: it keeps the last few seconds for a back spin.
    pub fn process(&mut self, buf: &mut [f32], clock: &BeatClock) {
        if let (true, Some(fx)) = (self.starting, self.held) {
            self.starting = false;
            if fx.kind == PadFxKind::Reverb {
                // Its length is how long its tail lasts.
                let ms = fx.beats * clock.secs_per_beat * 1000.0;
                let p = &mut self.fx[Self::at(PadFxKind::Reverb)].0;
                p.set_param(0, 0, ms.clamp(*REVERB_MS.start(), *REVERB_MS.end()));
            }
        }
        for (p, beats) in &mut self.fx {
            p.process(buf, clock, *beats);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f64 = 48_000.0;
    /// A beat at 120 BPM, in frames.
    const BEAT: usize = 24_000;

    /// Run `frames` of `input(frame)` (counted from `from`) through `slot` at a
    /// steady 120 BPM, in 256-frame blocks; the left channel out.
    fn run_from(
        slot: &mut PadFxSlot,
        from: usize,
        frames: usize,
        input: impl Fn(usize) -> f32,
    ) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames);
        let bpf = 120.0 / 60.0 / SR;
        for start in (0..frames).step_by(256) {
            let n = 256.min(frames - start);
            let mut buf: Vec<f32> = (0..n).flat_map(|f| [input(from + start + f); 2]).collect();
            let beat_end = (from + start + n) as f64 * bpf;
            slot.process(&mut buf, &BeatClock::steady(120.0, beat_end, SR));
            out.extend(buf.chunks(2).map(|c| c[0]));
        }
        out
    }

    fn run(slot: &mut PadFxSlot, frames: usize, input: impl Fn(usize) -> f32) -> Vec<f32> {
        run_from(slot, 0, frames, input)
    }

    fn peak(v: &[f32]) -> f32 {
        v.iter().fold(0f32, |m, s| m.max(s.abs()))
    }

    fn tone(f: usize) -> f32 {
        (f as f32 * 0.05).sin() * 0.5
    }

    /// Frequency (Hz) of a steady tone from its upward zero crossings.
    fn frequency(x: &[f32]) -> f64 {
        let ups: Vec<usize> = (1..x.len())
            .filter(|&i| x[i - 1] < 0.0 && x[i] >= 0.0)
            .collect();
        (ups.len() - 1) as f64 * SR / (ups[ups.len() - 1] - ups[0]) as f64
    }

    fn press(kind: PadFxKind, beats: f64) -> PadFxSlot {
        let mut slot = PadFxSlot::new(SR);
        slot.set(Some(PadFx::new(kind, beats)));
        slot
    }

    #[test]
    fn nothing_held_is_untouched() {
        let mut slot = PadFxSlot::new(SR);
        let out = run(&mut slot, 10_000, tone);
        for (f, s) in out.iter().enumerate() {
            assert_eq!(*s, tone(f), "frame {f}");
        }
        assert!(!slot.busy());
    }

    /// Every effect but echo and reverb is gone a moment after its pad is let go:
    /// the channel is as it was, and the slot is idle.
    #[test]
    fn let_go_is_back_to_the_channel() {
        for kind in PadFxKind::ALL {
            if matches!(kind, PadFxKind::Echo | PadFxKind::Reverb) {
                continue;
            }
            let mut slot = press(kind, 0.5);
            run(&mut slot, BEAT, tone);
            assert!(slot.busy(), "{kind:?} held");
            slot.set(None);
            assert_eq!(slot.held(), None);
            run_from(&mut slot, BEAT, 4800, tone);
            let out = run_from(&mut slot, BEAT + 4800, 4800, tone);
            for (f, s) in out.iter().enumerate() {
                assert_eq!(*s, tone(BEAT + 4800 + f), "{kind:?} frame {f}");
            }
            assert!(!slot.busy(), "{kind:?} idle");
        }
    }

    /// Echo and reverb ring out after the pad is let go, then stop running.
    #[test]
    fn echo_and_reverb_ring_out_after_the_pad_is_let_go() {
        for kind in [PadFxKind::Echo, PadFxKind::Reverb] {
            let mut slot = press(kind, 1.0);
            run(&mut slot, BEAT, tone);
            slot.set(None);
            // Silence in from the release: all that's heard is the tail.
            let tail = run_from(&mut slot, BEAT, BEAT / 2, |_| 0.0);
            assert!(
                peak(&tail[2400..]) > 0.02,
                "{kind:?} rang on: {}",
                peak(&tail[2400..])
            );
            assert!(slot.busy(), "{kind:?} still ringing");
            run(&mut slot, (SR * 20.0) as usize, |_| 0.0);
            assert!(!slot.busy(), "{kind:?}'s tail ended");
        }
    }

    #[test]
    fn echo_repeats_on_the_beat() {
        // A click at the start, half-beat echo: the first repeat a quarter second on.
        let mut slot = press(PadFxKind::Echo, 0.5);
        slot.fx[0].0.skip_fades();
        let out = run(&mut slot, BEAT, |f| (f == 0) as u8 as f32);
        assert!(peak(&out[11_900..12_100]) > 0.3, "a repeat");
        assert!(peak(&out[1000..11_800]) < 1e-3, "nothing before it");
    }

    #[test]
    fn trans_cuts_in_time() {
        // Half-beat cycles: open for the first 125 ms of each, cut for the rest.
        let mut slot = press(PadFxKind::Trans, 0.5);
        let out = run(&mut slot, BEAT, |_| 1.0);
        let ms = |t: f64| out[(t / 1000.0 * SR) as usize];
        for cycle in 0..2 {
            let t0 = cycle as f64 * 250.0;
            assert!(ms(t0 + 60.0) > 0.99, "open in cycle {cycle}");
            assert!(ms(t0 + 190.0) < 0.01, "cut in cycle {cycle}");
        }
    }

    /// A roll repeats the first half beat after the press, whatever comes after.
    #[test]
    fn roll_repeats_what_it_caught() {
        let len = BEAT / 2;
        // A ramp through the first half beat, then silence.
        let ramp = move |f: usize| if f < len { f as f32 / len as f32 } else { 0.0 };
        let mut slot = press(PadFxKind::Roll, 0.5);
        let out = run(&mut slot, 3 * len, ramp);
        for at in [len / 4, len / 2, 3 * len / 4] {
            assert_eq!(out[at], ramp(at), "the first time through, as it is");
            assert!(
                (out[len + at] - ramp(at)).abs() < 1e-3,
                "the second, at {at}"
            );
            assert!(
                (out[2 * len + at] - ramp(at)).abs() < 1e-3,
                "the third, at {at}"
            );
        }
    }

    /// A low-pass sweep takes the highs out half-way through its cycle and has them
    /// back at its end; a high-pass sweep does the same to the lows.
    #[test]
    fn filter_sweeps_close_and_open_again() {
        let sine = |hz: f64| {
            move |f: usize| (f as f64 * hz * std::f64::consts::TAU / SR).sin() as f32 * 0.5
        };
        let level = |out: &[f32], at: usize| peak(&out[at - 1000..at + 1000]);
        for (kind, cut_hz, kept_hz) in [
            (PadFxKind::LowPass, 8000.0, 60.0),
            (PadFxKind::HighPass, 60.0, 8000.0),
        ] {
            // A one-beat cycle: furthest out half a beat in.
            let mut slot = press(kind, 1.0);
            let out = run(&mut slot, BEAT, sine(cut_hz));
            assert!(
                level(&out, BEAT / 2) < 0.02,
                "{kind:?} cuts {cut_hz} Hz: {}",
                level(&out, BEAT / 2)
            );
            assert!(level(&out, BEAT - 1000) > 0.4, "{kind:?} lets it back");
            let mut slot = press(kind, 1.0);
            let out = run(&mut slot, BEAT, sine(kept_hz));
            assert!(level(&out, BEAT / 2) > 0.4, "{kind:?} keeps {kept_hz} Hz");
        }
    }

    #[test]
    fn reverb_tail_lasts_about_its_length() {
        // Short and long tails after the same burst: the long one is still there a
        // second on, the short one isn't.
        let after = |beats: f64| {
            let mut slot = press(PadFxKind::Reverb, beats);
            run(&mut slot, BEAT, tone);
            slot.set(None);
            let tail = run_from(&mut slot, BEAT, 2 * BEAT + 4800, |_| 0.0);
            peak(&tail[2 * BEAT..])
        };
        // 1/2 beat is a quarter second; 8 beats is four.
        let (short, long) = (after(0.5), after(8.0));
        assert!(short < 1e-4, "short tail gone: {short}");
        assert!(long > 0.01, "long tail still there: {long}");
    }

    /// A brake drops the pitch on its way to silence, over its length.
    #[test]
    fn brake_slows_to_a_stop() {
        let hz = 1000.0;
        let sine = move |f: usize| (f as f64 * hz * std::f64::consts::TAU / SR).sin() as f32 * 0.5;
        let mut slot = press(PadFxKind::Brake, 1.0);
        let out = run(&mut slot, 2 * BEAT, sine);
        // At the start it's the tone; half-way it's at about half speed.
        let early = frequency(&out[..2400]);
        assert!((early - hz * 0.95).abs() < hz * 0.05, "{early}");
        let mid = frequency(&out[BEAT / 2 - 1200..BEAT / 2 + 1200]);
        assert!((mid - hz * 0.5).abs() < hz * 0.06, "{mid}");
        // Past its length: stopped, silent, for as long as it's held.
        assert!(peak(&out[BEAT + 100..]) < 1e-4);
    }

    /// A back spin plays what came before the press, backwards and fast.
    #[test]
    fn back_spin_plays_backwards() {
        // A rising ramp before the press: spun back, it falls, four times as fast.
        let ramp = |f: usize| f as f32 / (4 * BEAT) as f32;
        let mut slot = PadFxSlot::new(SR);
        run(&mut slot, 2 * BEAT, ramp);
        slot.set(Some(PadFx::new(PadFxKind::Spin, 2.0)));
        let out = run_from(&mut slot, 2 * BEAT, 3 * BEAT, ramp);
        // From 50 ms in to 60 ms, it goes back a little under 4 × 10 ms.
        let (a, b) = (out[2400], out[2880]);
        assert!(b < a, "falling: {a} then {b}");
        let back = (a - b) * (4 * BEAT) as f32 / 480.0;
        assert!((3.5..4.0).contains(&back), "at {back} times speed");
        // Past its length: stopped, silent.
        assert!(peak(&out[2 * BEAT + 100..]) < 1e-4);
    }

    /// A second pad takes over from the first; lengths out of range are brought in.
    #[test]
    fn a_press_replaces_the_held_effect() {
        let mut slot = press(PadFxKind::Trans, 0.5);
        run(&mut slot, BEAT, tone);
        slot.set(Some(PadFx::new(PadFxKind::Brake, 1000.0)));
        assert_eq!(slot.held(), Some(PadFx::new(PadFxKind::Brake, MAX_BEATS)));
        run_from(&mut slot, BEAT, BEAT, tone);
        assert!(!slot.program(PadFxKind::Trans).is_on(), "trans is off");
        assert!(slot.program(PadFxKind::Brake).is_on());
        slot.set(Some(PadFx::new(PadFxKind::Echo, f64::NAN)));
        assert_eq!(slot.held(), None, "no such length: nothing held");
    }
}
