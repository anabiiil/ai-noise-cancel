//! Spectral-gain noise suppressor.
//!
//! STFT with N = 480 and hop = 240 (sqrt-Hann analysis and synthesis,
//! overlap-add). A per-bin noise power estimate is learned while
//! `BlockContext::speech_present` is false; each bin is attenuated by
//! `max(1 - a * noise / |X|^2, floor)`. The gain is smoothed over time,
//! except that it rises at once in speech frames so onsets are not dulled.
//! Output is the input delayed by 480 samples.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

use crate::{db_to_lin, BlockContext, Stage};

const N: usize = 480;
const HOP: usize = 240;
const BINS: usize = N / 2 + 1;
const LATENCY: usize = 480;
/// Output queue capacity; it never holds more than `LATENCY` samples.
const QUEUE: usize = 1024;

const NOISE_KEEP: f32 = 0.95;
const NOISE_LEARN: f32 = 0.05;
const GAIN_KEEP: f32 = 0.6;
const GAIN_NEW: f32 = 0.4;
/// Noise power and gain values below this are flushed to zero so long silent
/// stretches do not leave denormals in the per-bin state.
const DENORMAL_FLUSH: f32 = 1e-20;

pub struct NoiseSuppressor {
    alpha: f32,
    floor: f32,
    r2c: Arc<dyn RealToComplex<f32>>,
    c2r: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,
    /// Last `N` input samples; `in_pos` is the oldest (next to overwrite).
    in_ring: Vec<f32>,
    in_pos: usize,
    hop_count: usize,
    time_buf: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch_fwd: Vec<Complex<f32>>,
    scratch_inv: Vec<Complex<f32>>,
    noise: Vec<f32>,
    gain: Vec<f32>,
    /// Overlap-add accumulator for the current frame.
    ola: Vec<f32>,
    /// Finalized output samples, read at a constant `LATENCY` delay.
    queue: Vec<f32>,
    q_head: usize,
    q_len: usize,
}

impl NoiseSuppressor {
    /// `strength` is clamped to 0..=1.
    pub fn new(strength: f32) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let r2c = planner.plan_fft_forward(N);
        let c2r = planner.plan_fft_inverse(N);
        let window = (0..N)
            .map(|n| {
                let hann = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * n as f32 / N as f32).cos();
                hann.sqrt()
            })
            .collect();
        let mut s = Self {
            alpha: 0.0,
            floor: 1.0,
            scratch_fwd: r2c.make_scratch_vec(),
            scratch_inv: c2r.make_scratch_vec(),
            r2c,
            c2r,
            window,
            in_ring: vec![0.0; N],
            in_pos: 0,
            hop_count: 0,
            time_buf: vec![0.0; N],
            spectrum: vec![Complex::new(0.0, 0.0); BINS],
            noise: vec![0.0; BINS],
            gain: vec![1.0; BINS],
            ola: vec![0.0; N],
            queue: vec![0.0; QUEUE],
            q_head: 0,
            q_len: 0,
        };
        s.set_strength(strength);
        s.reset();
        s
    }

    pub fn set_strength(&mut self, s: f32) {
        let s = if s.is_finite() {
            s.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.alpha = 2.0 * s;
        self.floor = db_to_lin(-25.0 * s);
    }

    /// Clears the stream state (input ring, overlap-add, output queue and
    /// gains) but keeps the learned noise profile, so a new run starts
    /// suppressing at once.
    pub fn restart(&mut self) {
        self.in_ring.fill(0.0);
        self.in_pos = 0;
        self.hop_count = 0;
        self.gain.fill(1.0);
        self.ola.fill(0.0);
        self.queue.fill(0.0);
        self.q_head = 0;
        // The first frame finalizes `HOP` samples that precede the stream
        // start; `HOP` samples of preloaded silence plus those give the
        // constant `LATENCY` delay and guarantee the queue never runs dry.
        self.q_len = HOP;
    }

    /// Sum of the learned noise power over all bins.
    #[cfg(test)]
    pub(crate) fn noise_profile_energy(&self) -> f32 {
        self.noise.iter().sum()
    }

    fn push_queue(&mut self, v: f32) {
        let idx = (self.q_head + self.q_len) % QUEUE;
        self.queue[idx] = v;
        self.q_len += 1;
    }

    fn pop_queue(&mut self) -> f32 {
        if self.q_len == 0 {
            return 0.0;
        }
        let v = self.queue[self.q_head];
        self.q_head = (self.q_head + 1) % QUEUE;
        self.q_len -= 1;
        v
    }

    /// Processes the frame ending at the newest input sample.
    fn run_frame(&mut self, speech: bool) {
        for i in 0..N {
            self.time_buf[i] = self.in_ring[(self.in_pos + i) % N] * self.window[i];
        }
        let fwd = self.r2c.process_with_scratch(
            &mut self.time_buf,
            &mut self.spectrum,
            &mut self.scratch_fwd,
        );
        debug_assert!(fwd.is_ok());

        for k in 0..BINS {
            let x = self.spectrum[k];
            let power = x.re * x.re + x.im * x.im;
            if !speech {
                self.noise[k] = flush(NOISE_KEEP * self.noise[k] + NOISE_LEARN * power);
            }
            let g = (1.0 - self.alpha * self.noise[k] / (power + 1e-12)).max(self.floor);
            self.gain[k] = if speech && g > self.gain[k] {
                g
            } else {
                flush(GAIN_KEEP * self.gain[k] + GAIN_NEW * g)
            };
            self.spectrum[k] = x * self.gain[k];
        }
        // The DC and Nyquist bins of a real signal have no imaginary part.
        self.spectrum[0].im = 0.0;
        self.spectrum[BINS - 1].im = 0.0;

        let inv = self.c2r.process_with_scratch(
            &mut self.spectrum,
            &mut self.time_buf,
            &mut self.scratch_inv,
        );
        debug_assert!(inv.is_ok());

        let scale = 1.0 / N as f32;
        for i in 0..N {
            self.ola[i] += self.time_buf[i] * self.window[i] * scale;
        }
        for i in 0..HOP {
            let v = self.ola[i];
            self.push_queue(v);
        }
        self.ola.copy_within(HOP.., 0);
        self.ola[N - HOP..].fill(0.0);
    }
}

fn flush(x: f32) -> f32 {
    if x.abs() < DENORMAL_FLUSH {
        0.0
    } else {
        x
    }
}

impl Stage for NoiseSuppressor {
    fn process(&mut self, block: &mut [f32], ctx: &mut BlockContext) {
        let speech = ctx.speech_present;
        for s in block.iter_mut() {
            self.in_ring[self.in_pos] = *s;
            self.in_pos = (self.in_pos + 1) % N;
            self.hop_count += 1;
            if self.hop_count == HOP {
                self.hop_count = 0;
                self.run_frame(speech);
            }
            *s = self.pop_queue();
        }
    }

    fn latency_samples(&self) -> usize {
        LATENCY
    }

    fn reset(&mut self) {
        self.noise.fill(0.0);
        self.restart();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lin_to_db, rms};
    use realfft::RealFftPlanner;

    /// Deterministic white noise in [-1, 1) scaled to `rms_lin`.
    struct Noise(u64);
    impl Noise {
        fn next(&mut self, rms_lin: f32) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            let u = (self.0 >> 40) as f32 / (1u64 << 24) as f32; // [0, 1)
            (u * 2.0 - 1.0) * rms_lin * 3.0_f32.sqrt()
        }
    }

    fn run(ns: &mut NoiseSuppressor, input: &[f32], speech: bool, block: usize) -> Vec<f32> {
        let mut out = input.to_vec();
        let mut ctx = BlockContext {
            speech_present: speech,
            level_db: -120.0,
            ..BlockContext::default()
        };
        for chunk in out.chunks_mut(block) {
            ns.process(chunk, &mut ctx);
        }
        out
    }

    fn noise(n: usize, db: f32, seed: u64) -> Vec<f32> {
        let mut g = Noise(seed);
        let lin = crate::db_to_lin(db);
        (0..n).map(|_| g.next(lin)).collect()
    }

    #[test]
    fn denoise_strength_zero_is_delayed_identity() {
        let input = noise(48_000, -10.0, 0x1234_5678_9abc_def1);
        let mut ns = NoiseSuppressor::new(0.0);
        assert_eq!(ns.latency_samples(), 480);
        let mut out = input.clone();
        let mut ctx = BlockContext::default();
        let sizes = [1usize, 7, 128, 240, 333, 480, 64];
        let (mut pos, mut i) = (0, 0);
        while pos < out.len() {
            let end = (pos + sizes[i % sizes.len()]).min(out.len());
            ns.process(&mut out[pos..end], &mut ctx);
            pos = end;
            i += 1;
        }
        let max_err = (0..input.len() - 480)
            .map(|n| (out[n + 480] - input[n]).abs())
            .fold(0.0_f32, f32::max);
        assert!(max_err < 1e-4, "max err {max_err}");
    }

    #[test]
    fn denoise_reduces_stationary_noise() {
        let input = noise(96_000, -40.0, 42);
        let mut ns = NoiseSuppressor::new(0.4);
        let out = run(&mut ns, &input, false, 480);
        let tail = 96_000 - 24_000;
        let drop = lin_to_db(rms(&input[tail..])) - lin_to_db(rms(&out[tail..]));
        assert!(drop >= 6.0, "reduction {drop} dB");
    }

    fn band_energy(x: &[f32], lo_hz: f32, hi_hz: f32) -> f32 {
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(x.len());
        let mut inp = x.to_vec();
        let mut spec = fft.make_output_vec();
        fft.process(&mut inp, &mut spec).unwrap();
        let hz = 48_000.0 / x.len() as f32;
        spec.iter()
            .enumerate()
            .filter(|(k, _)| {
                let f = *k as f32 * hz;
                f >= lo_hz && f <= hi_hz
            })
            .map(|(_, c)| c.norm_sqr())
            .sum()
    }

    #[test]
    fn denoise_preserves_tone_when_speech_present() {
        let mut ns = NoiseSuppressor::new(0.4);
        let learn = noise(96_000, -40.0, 42);
        run(&mut ns, &learn, false, 480);

        let n = 48_000;
        let amp = crate::db_to_lin(-20.0) * std::f32::consts::SQRT_2;
        let bed = noise(n, -40.0, 7);
        let input: Vec<f32> = (0..n)
            .map(|i| {
                amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin() + bed[i]
            })
            .collect();
        let out = run(&mut ns, &input, true, 480);

        let (a, len) = (12_000, 24_000);
        let e_in = band_energy(&input[a..a + len], 900.0, 1100.0);
        let e_out = band_energy(&out[a + 480..a + 480 + len], 900.0, 1100.0);
        let diff = 10.0 * (e_out / e_in).log10();
        assert!(diff.abs() <= 1.5, "tone band changed by {diff} dB");
    }

    #[test]
    fn denoise_state_has_no_denormals_after_long_silence() {
        let mut ns = NoiseSuppressor::new(0.4);
        run(&mut ns, &noise(48_000, -40.0, 42), false, 480);
        run(&mut ns, &vec![0.0; 20 * 48_000], false, 480);
        let normal_or_zero = |x: &f32| *x == 0.0 || x.is_normal();
        assert!(ns.noise.iter().all(normal_or_zero));
        assert!(ns.gain.iter().all(normal_or_zero));
    }

    fn tone(n: usize, db: f32) -> Vec<f32> {
        let amp = crate::db_to_lin(db) * std::f32::consts::SQRT_2;
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin())
            .collect()
    }

    #[test]
    fn denoise_speech_frames_do_not_learn_noise() {
        let mut ns = NoiseSuppressor::new(0.4);
        run(&mut ns, &noise(96_000, -40.0, 42), false, 480);
        let learned = ns.noise.clone();
        run(&mut ns, &tone(24_000, -10.0), true, 480);
        assert_eq!(ns.noise, learned);
    }

    #[test]
    fn denoise_gain_rises_at_once_in_speech_frames() {
        // 1 kHz sits exactly on bin 10 (100 Hz per bin).
        const K: usize = 10;
        let mut ns = NoiseSuppressor::new(0.4);
        // 96 000 samples is a whole number of hops, so the next HOP samples
        // complete exactly one frame.
        run(&mut ns, &noise(96_000, -40.0, 42), false, 480);
        let before = ns.gain[K];
        run(&mut ns, &tone(HOP, -10.0), true, HOP);
        let smoothed = GAIN_KEEP * before + GAIN_NEW * 1.0;
        assert!(
            ns.gain[K] > 0.95 && ns.gain[K] > smoothed,
            "gain {} (was {before}, smoothed would be <= {smoothed})",
            ns.gain[K]
        );
    }
}
