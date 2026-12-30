//! Channel strip DSP: biquad filters, a 3-band isolator EQ and a DJ filter (low-pass
//! one way, high-pass the other). Everything here is allocation-free and runs on the
//! audio thread.

use std::f64::consts::PI;

/// Low/mid and mid/high crossovers of the isolator EQ (Mixxx's defaults, rounded).
pub const EQ_LOW_HZ: f64 = 250.0;
pub const EQ_HIGH_HZ: f64 = 2500.0;
const BUTTERWORTH_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// Biquad coefficients (RBJ cookbook), normalised so a0 = 1.
#[derive(Clone, Copy, Debug)]
pub struct Coeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coeffs {
    fn rbj(fc: f64, q: f64, sr: f64, high: bool) -> Coeffs {
        let w = 2.0 * PI * (fc / sr).clamp(1e-5, 0.49);
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        let (b0, b1) = if high {
            ((1.0 + cos) / 2.0, -(1.0 + cos))
        } else {
            ((1.0 - cos) / 2.0, 1.0 - cos)
        };
        Coeffs {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b0 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
        }
    }

    pub fn lowpass(fc: f64, q: f64, sr: f64) -> Coeffs {
        Coeffs::rbj(fc, q, sr, false)
    }

    pub fn highpass(fc: f64, q: f64, sr: f64) -> Coeffs {
        Coeffs::rbj(fc, q, sr, true)
    }
}

/// One stereo biquad (transposed direct form II).
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    c: Coeffs,
    /// (z1, z2) per channel.
    z: [[f64; 2]; 2],
}

impl Biquad {
    pub fn new(c: Coeffs) -> Biquad {
        Biquad {
            c,
            z: [[0.0; 2]; 2],
        }
    }

    pub fn set(&mut self, c: Coeffs) {
        self.c = c;
    }

    pub fn reset(&mut self) {
        self.z = [[0.0; 2]; 2];
    }

    #[inline]
    pub fn run(&mut self, ch: usize, x: f64) -> f64 {
        let c = &self.c;
        let z = &mut self.z[ch];
        let y = c.b0 * x + z[0];
        // Fading out after a sound, the state would sink into subnormal numbers,
        // which are many times slower to work with: zero once it's inaudible.
        z[0] = settle(c.b1 * x - c.a1 * y + z[1]);
        z[1] = settle(c.b2 * x - c.a2 * y);
        y
    }
}

/// Below this a filter's state is silence (some 600 dB down).
const TINY: f64 = 1e-30;

#[inline]
fn settle(v: f64) -> f64 {
    if v.abs() < TINY { 0.0 } else { v }
}

/// Have this thread treat subnormal numbers as zero (flush-to-zero and
/// denormals-are-zero), so a decaying echo or filter can't slow the audio thread down
/// enough to miss its deadline (a real-time thread that runs too long is killed, and
/// earshot with it). Called at the top of every audio callback; cheap.
#[inline]
pub fn flush_denormals() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: reads and writes this thread's SSE control register only. FTZ (bit 15)
    // and DAZ (bit 6) change rounding of numbers below ~1e-38, nothing audible.
    unsafe {
        let mut csr: u32 = 0;
        std::arch::asm!("stmxcsr [{}]", in(reg) &mut csr, options(nostack));
        csr |= 0x8040;
        std::arch::asm!("ldmxcsr [{}]", in(reg) &csr, options(nostack));
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: sets FZ (bit 24) in this thread's floating-point control register.
    unsafe {
        let mut fpcr: u64;
        std::arch::asm!("mrs {}, fpcr", out(reg) fpcr, options(nomem, nostack));
        fpcr |= 1 << 24;
        std::arch::asm!("msr fpcr, {}", in(reg) fpcr, options(nomem, nostack));
    }
}

/// Linkwitz-Riley 4th order: two Butterworth biquads in a row. Its low and high
/// halves at one frequency add up to an all-pass, so splitting doesn't colour the sound.
#[derive(Clone, Copy, Debug)]
struct Lr4([Biquad; 2]);

impl Lr4 {
    fn new(c: Coeffs) -> Lr4 {
        Lr4([Biquad::new(c); 2])
    }

    #[inline]
    fn run(&mut self, ch: usize, x: f64) -> f64 {
        let y = self.0[0].run(ch, x);
        self.0[1].run(ch, y)
    }
}

/// A 3-band isolator, like a DJ mixer's EQ: each band's gain runs from 0 (killed) up,
/// and all three at 1 leave the level unchanged (the phase moves, as on hardware).
#[derive(Clone, Copy, Debug)]
pub struct Eq3 {
    low: Lr4,
    rest: Lr4,
    mid: Lr4,
    high: Lr4,
    /// The low band goes through the same all-pass as mid + high, to stay in phase.
    low_ap_lo: Lr4,
    low_ap_hi: Lr4,
}

impl Eq3 {
    pub fn new(sr: f64) -> Eq3 {
        let lp1 = Coeffs::lowpass(EQ_LOW_HZ, BUTTERWORTH_Q, sr);
        let hp1 = Coeffs::highpass(EQ_LOW_HZ, BUTTERWORTH_Q, sr);
        let lp2 = Coeffs::lowpass(EQ_HIGH_HZ, BUTTERWORTH_Q, sr);
        let hp2 = Coeffs::highpass(EQ_HIGH_HZ, BUTTERWORTH_Q, sr);
        Eq3 {
            low: Lr4::new(lp1),
            rest: Lr4::new(hp1),
            mid: Lr4::new(lp2),
            high: Lr4::new(hp2),
            low_ap_lo: Lr4::new(lp2),
            low_ap_hi: Lr4::new(hp2),
        }
    }

    /// One sample of channel `ch` with band gains `[low, mid, high]`.
    #[inline]
    pub fn run(&mut self, ch: usize, x: f64, g: [f64; 3]) -> f64 {
        let low = self.low.run(ch, x);
        let low = self.low_ap_lo.run(ch, low) + self.low_ap_hi.run(ch, low);
        let rest = self.rest.run(ch, x);
        let mid = self.mid.run(ch, rest);
        let high = self.high.run(ch, rest);
        g[0] * low + g[1] * mid + g[2] * high
    }
}

/// Filter knob positions this close to the centre leave the sound alone.
const FILTER_DEADZONE: f64 = 0.02;
/// One 12 dB per octave stage with no resonance (Butterworth), as Mixxx's Filter
/// effect comes.
const FILTER_Q: f64 = BUTTERWORTH_Q;
/// Where the low-pass starts and ends, and the power of the turn it's swept by
/// (over 1 eases it in from the centre).
const FILTER_LOW_PASS_HZ: (f64, f64) = (20_000.0, 150.0);
const FILTER_LOW_PASS_EASE: f64 = 1.3;
/// Where the high-pass starts and ends.
const FILTER_HIGH_PASS_HZ: (f64, f64) = (20.0, 8_000.0);

/// A one-knob DJ filter: -1..0 sweeps a low-pass down, 0..1 sweeps a high-pass up.
#[derive(Clone, Copy, Debug)]
pub struct DjFilter {
    stage: Biquad,
    /// -1 low-pass, 0 off, 1 high-pass: the mode the filter state belongs to.
    mode: i8,
    sr: f64,
}

impl DjFilter {
    pub fn new(sr: f64) -> DjFilter {
        DjFilter {
            stage: Biquad::new(Coeffs::lowpass(20_000.0, FILTER_Q, sr)),
            mode: 0,
            sr,
        }
    }

    /// Cut-off for knob position `v` (-1..1): the low-pass comes down from 20 kHz
    /// to 150 Hz and the high-pass goes up from 20 Hz to 8 kHz, each exponentially
    /// (by octaves) over its half of the knob, the low-pass easing in a little.
    ///
    /// Pioneer publishes no figures for its filter, so these are set by ear between
    /// two curves that were tried: the square of the turn (hardly anything until
    /// half way) and Mixxx's taper (hardly anything left past 9 and 3 o'clock). At
    /// 10 and 2 o'clock (0.4) it's 4.5 kHz and 220 Hz, at 9 and 3 (0.6) 1.6 kHz and
    /// 730 Hz, at three quarters 690 Hz and 1.8 kHz.
    pub fn cutoff(v: f64) -> f64 {
        let turn = v.abs().min(1.0);
        if v < 0.0 {
            let (top, bottom) = FILTER_LOW_PASS_HZ;
            top * (bottom / top).powf(turn.powf(FILTER_LOW_PASS_EASE))
        } else {
            let (bottom, top) = FILTER_HIGH_PASS_HZ;
            bottom * (top / bottom).powf(turn)
        }
    }

    /// Set the knob position. Call once per block.
    pub fn set(&mut self, v: f64) {
        let mode = if v.abs() < FILTER_DEADZONE {
            0
        } else if v < 0.0 {
            -1
        } else {
            1
        };
        if mode != self.mode {
            self.stage.reset();
            self.mode = mode;
        }
        if mode == 0 {
            return;
        }
        let fc = DjFilter::cutoff(v);
        let c = if mode < 0 {
            Coeffs::lowpass(fc, FILTER_Q, self.sr)
        } else {
            Coeffs::highpass(fc, FILTER_Q, self.sr)
        };
        self.stage.set(c);
    }

    pub fn active(&self) -> bool {
        self.mode != 0
    }

    #[inline]
    pub fn run(&mut self, ch: usize, x: f64) -> f64 {
        self.stage.run(ch, x)
    }
}

/// A peak limiter for a stereo bus, in place of hard clipping: when a frame would go
/// over the ceiling the gain drops at once to just fit it, then recovers over
/// [`LIMITER_RELEASE_SECS`]. Peaks are rounded off rather than chopped.
pub struct Limiter {
    gain: f32,
    release: f32,
}

/// Just under full scale.
pub const LIMITER_CEILING: f32 = 0.98;
pub const LIMITER_RELEASE_SECS: f64 = 0.15;

impl Limiter {
    pub fn new(sample_rate: f64) -> Limiter {
        Limiter {
            gain: 1.0,
            release: ease_per_sample(LIMITER_RELEASE_SECS, sample_rate) as f32,
        }
    }

    /// Limit interleaved stereo `buf` in place. Returns the lowest gain used (1.0 =
    /// untouched).
    pub fn process(&mut self, buf: &mut [f32]) -> f32 {
        let mut lowest = 1f32;
        for f in buf.as_chunks_mut::<2>().0 {
            let peak = f[0].abs().max(f[1].abs());
            let fits = if peak > LIMITER_CEILING {
                LIMITER_CEILING / peak
            } else {
                1.0
            };
            self.gain = if fits < self.gain {
                fits
            } else {
                self.gain + (fits - self.gain) * self.release
            };
            f[0] *= self.gain;
            f[1] *= self.gain;
            lowest = lowest.min(self.gain);
        }
        lowest
    }
}

/// A value eased towards its target sample by sample, so knob moves don't click.
#[derive(Clone, Copy, Debug)]
pub struct Smoothed {
    pub current: f64,
    pub target: f64,
}

impl Smoothed {
    pub fn new(v: f64) -> Smoothed {
        Smoothed {
            current: v,
            target: v,
        }
    }

    /// `k`: the fraction of the remaining distance to move per sample. Lands exactly
    /// on the target once within a millionth of it, so a fader at 0 is silent.
    #[inline]
    pub fn next(&mut self, k: f64) -> f64 {
        let d = self.target - self.current;
        if d.abs() < 1e-6 {
            self.current = self.target;
        } else {
            self.current += d * k;
        }
        self.current
    }
}

/// Per-sample easing factor for a time constant of `secs`.
pub fn ease_per_sample(secs: f64, sr: f64) -> f64 {
    1.0 - (-1.0 / (secs * sr)).exp()
}

#[cfg(test)]
mod tests {
    /// After a sound, then silence, the filters' state must reach zero, not linger as
    /// subnormal numbers (each step on those can be ~100x slower, enough to make the
    /// audio thread miss its deadline and be killed for running too long).
    #[test]
    fn eq_state_settles_to_zero_not_subnormals() {
        let sr = 48_000.0;
        let mut eq = super::Eq3::new(sr);
        eq.run(0, 1.0, [1.0; 3]);
        let mut subnormal = 0;
        let t = std::time::Instant::now();
        for _ in 0..(sr as usize * 60) {
            let y = eq.run(0, 0.0, [1.0; 3]);
            subnormal += y.is_subnormal() as usize;
        }
        eprintln!(
            "60 s of silence: {:?}, {subnormal} subnormal outputs",
            t.elapsed()
        );
        assert_eq!(subnormal, 0);
    }

    #[test]
    fn the_audio_thread_treats_subnormals_as_zero() {
        std::thread::spawn(|| {
            super::flush_denormals();
            let tiny = std::hint::black_box(f32::MIN_POSITIVE);
            assert_eq!(tiny * std::hint::black_box(0.5_f32), 0.0);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn limiter_keeps_peaks_under_the_ceiling_and_recovers() {
        let sr = 48_000.0;
        let mut lim = super::Limiter::new(sr);
        // A 2x-over sine for a second, then quiet.
        let mut buf: Vec<f32> = (0..48_000)
            .flat_map(|i| {
                let v = 2.0 * (std::f64::consts::TAU * 100.0 * i as f64 / sr).sin() as f32;
                [v, v]
            })
            .collect();
        let lowest = lim.process(&mut buf);
        assert!(buf.iter().all(|s| s.abs() <= super::LIMITER_CEILING + 1e-6));
        assert!(lowest < 0.5);
        // Quiet afterwards: the gain comes back to 1 within a second.
        let mut quiet = vec![0.1f32; 96_000];
        lim.process(&mut quiet);
        assert!((quiet[quiet.len() - 1] - 0.1).abs() < 1e-3);
    }

    use super::*;

    const SR: f64 = 44_100.0;

    /// RMS of the last half of a sine at `hz` passed through `f`.
    fn rms_through(hz: f64, mut f: impl FnMut(f64) -> f64) -> f64 {
        let n = (SR * 0.5) as usize;
        let mut sum = 0.0;
        for i in 0..n {
            let x = (2.0 * PI * hz * i as f64 / SR).sin();
            let y = f(x);
            if i >= n / 2 {
                sum += y * y;
            }
        }
        (sum / (n / 2) as f64).sqrt()
    }

    fn db(gain: f64) -> f64 {
        20.0 * gain.log10()
    }

    const SINE_RMS: f64 = std::f64::consts::FRAC_1_SQRT_2;

    #[test]
    fn eq_at_unity_keeps_the_level() {
        for hz in [40.0, 250.0, 1000.0, 2500.0, 8000.0] {
            let mut eq = Eq3::new(SR);
            let r = rms_through(hz, |x| eq.run(0, x, [1.0; 3]));
            assert!(
                db(r / SINE_RMS).abs() < 0.1,
                "{hz} Hz: {:.2} dB",
                db(r / SINE_RMS)
            );
        }
    }

    #[test]
    fn eq_kills_each_band() {
        for (band, hz) in [(0, 50.0), (1, 800.0), (2, 10_000.0)] {
            let mut g = [1.0; 3];
            g[band] = 0.0;
            let mut eq = Eq3::new(SR);
            let r = rms_through(hz, |x| eq.run(0, x, g));
            assert!(
                db(r / SINE_RMS) < -24.0,
                "band {band} at {hz} Hz: {:.1} dB",
                db(r / SINE_RMS)
            );
        }
        // Killing the bass leaves the highs alone.
        let mut eq = Eq3::new(SR);
        let r = rms_through(8000.0, |x| eq.run(0, x, [0.0, 1.0, 1.0]));
        assert!(db(r / SINE_RMS).abs() < 0.5);
    }

    #[test]
    fn eq_boosts() {
        let mut eq = Eq3::new(SR);
        let r = rms_through(50.0, |x| eq.run(0, x, [2.0, 1.0, 1.0]));
        assert!(
            (db(r / SINE_RMS) - 6.0).abs() < 0.5,
            "{:.2} dB",
            db(r / SINE_RMS)
        );
    }

    #[test]
    fn the_filter_sweeps_evenly_from_the_centre() {
        // (the knob, the cut-off): low-pass to the left, high-pass to the right.
        for (v, hz) in [
            (-0.25, 8_930.0),
            (-0.4, 4_520.0),
            (-0.6, 1_610.0),
            (-0.75, 692.0),
            (-1.0, 150.0),
            (0.25, 89.0),
            (0.4, 220.0),
            (0.6, 728.0),
            (0.75, 1_789.0),
            (1.0, 8_000.0),
        ] {
            let got = DjFilter::cutoff(v);
            assert!((got / hz - 1.0).abs() < 0.01, "{v}: {got} for {hz}");
        }
        // Heard by 10 and 2 o'clock (0.4): the high-pass has thinned the bass and
        // the low-pass dulled the top...
        let through = |v: f64, hz: f64| {
            let mut f = DjFilter::new(SR);
            f.set(v);
            db(rms_through(hz, |x| f.run(0, x)) / SINE_RMS)
        };
        assert!(through(0.4, 60.0) < -15.0, "{}", through(0.4, 60.0));
        assert!(
            through(-0.4, 12_000.0) < -12.0,
            "{}",
            through(-0.4, 12_000.0)
        );
        // ...and there's plenty left at 9 and 3 (0.6): the mids come through.
        assert!(through(0.6, 2_000.0) > -1.0, "{}", through(0.6, 2_000.0));
        assert!(through(-0.6, 500.0) > -1.0, "{}", through(-0.6, 500.0));
    }

    #[test]
    fn filter_sweeps_both_ways() {
        let mut f = DjFilter::new(SR);
        f.set(0.0);
        assert!(!f.active());
        f.set(-0.7); // low-pass well down
        let lo = rms_through(100.0, |x| f.run(0, x));
        let mut f = DjFilter::new(SR);
        f.set(-0.7);
        let hi = rms_through(8000.0, |x| f.run(0, x));
        assert!(
            db(lo / SINE_RMS) > -3.0 && db(hi / SINE_RMS) < -30.0,
            "{lo} {hi}"
        );
        let mut f = DjFilter::new(SR);
        f.set(0.7); // high-pass well up
        let lo = rms_through(100.0, |x| f.run(0, x));
        let mut f = DjFilter::new(SR);
        f.set(0.7);
        let hi = rms_through(8000.0, |x| f.run(0, x));
        assert!(
            db(lo / SINE_RMS) < -30.0 && db(hi / SINE_RMS) > -3.0,
            "{lo} {hi}"
        );
    }
}
