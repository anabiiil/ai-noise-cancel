//! Speech-band level detector: 100 Hz high-pass, 4 kHz low-pass, then a 5 ms
//! sliding RMS emitted once per 1 ms sub-block.

use crate::lin_to_db;

const SUB_BLOCK: usize = 48; // 1 ms at 48 kHz
const WINDOW_SUB_BLOCKS: usize = 5; // 5 ms RMS window
const HPF_HZ: f64 = 100.0;
const LPF_HZ: f64 = 4_000.0;
const Q: f64 = std::f64::consts::FRAC_1_SQRT_2; // 0.7071
const FS: f64 = 48_000.0;

#[derive(Clone, Copy)]
enum Kind {
    HighPass,
    LowPass,
}

/// RBJ cookbook biquad, transposed direct form II.
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn new(kind: Kind, freq: f64) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * freq / FS;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * Q);
        let (b0, b1, b2) = match kind {
            Kind::HighPass => ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0),
            Kind::LowPass => ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0),
        };
        let a0 = 1.0 + alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Speech-band detector. Never allocates after construction.
pub struct Detector {
    hpf: Biquad,
    lpf: Biquad,
    /// Sum of squares of each of the last `WINDOW_SUB_BLOCKS` sub-blocks.
    window: [f64; WINDOW_SUB_BLOCKS],
    window_len: usize,
    window_pos: usize,
    acc: f64,
    acc_count: usize,
}

impl Default for Detector {
    fn default() -> Self {
        Self::new()
    }
}

impl Detector {
    pub fn new() -> Self {
        Self {
            hpf: Biquad::new(Kind::HighPass, HPF_HZ),
            lpf: Biquad::new(Kind::LowPass, LPF_HZ),
            window: [0.0; WINDOW_SUB_BLOCKS],
            window_len: 0,
            window_pos: 0,
            acc: 0.0,
            acc_count: 0,
        }
    }

    /// Feeds samples; calls `out_levels` with one level (dBFS) per completed
    /// 1 ms sub-block. A partial sub-block carries over to the next call.
    /// Until the 5 ms window fills, the sub-blocks seen so far are used.
    /// A non-finite sample counts as 0, and filters whose state goes
    /// non-finite restart, so one bad sample never latches the levels.
    pub fn push(&mut self, samples: &[f32], out_levels: &mut impl FnMut(f32)) {
        for &s in samples {
            let x = if s.is_finite() { f64::from(s) } else { 0.0 };
            let mut y = self.lpf.process(self.hpf.process(x));
            if !y.is_finite() {
                self.hpf.reset();
                self.lpf.reset();
                y = 0.0;
            }
            self.acc += y * y;
            self.acc_count += 1;
            if self.acc_count == SUB_BLOCK {
                self.window[self.window_pos] = self.acc;
                self.window_pos = (self.window_pos + 1) % WINDOW_SUB_BLOCKS;
                self.window_len = (self.window_len + 1).min(WINDOW_SUB_BLOCKS);
                self.acc = 0.0;
                self.acc_count = 0;

                let sum: f64 = self.window[..self.window_len].iter().sum();
                let mean = sum / (self.window_len * SUB_BLOCK) as f64;
                out_levels(lin_to_db(mean.sqrt() as f32));
            }
        }
    }

    pub fn reset(&mut self) {
        self.hpf.reset();
        self.lpf.reset();
        self.window = [0.0; WINDOW_SUB_BLOCKS];
        self.window_len = 0;
        self.window_pos = 0;
        self.acc = 0.0;
        self.acc_count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amp: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / 48_000.0).sin())
            .collect()
    }

    fn levels(samples: &[f32]) -> Vec<f32> {
        let mut d = Detector::new();
        let mut out = Vec::new();
        d.push(samples, &mut |l| out.push(l));
        out
    }

    fn median(mut v: Vec<f32>) -> f32 {
        v.sort_by(|a, b| a.total_cmp(b));
        v[v.len() / 2]
    }

    #[test]
    fn detector_rejects_low_rumble() {
        let rumble = median(levels(&sine(30.0, 0.5, 48_000)));
        let tone = median(levels(&sine(1000.0, 0.5, 48_000)));
        assert!(tone - rumble >= 20.0, "tone {tone} rumble {rumble}");
    }

    #[test]
    fn detector_emits_one_level_per_ms() {
        let samples = sine(1000.0, 0.5, 4_800);
        let mut d = Detector::new();
        let mut count = 0;
        let mut pos = 0;
        let mut chunk = 7;
        while pos < samples.len() {
            let end = (pos + chunk).min(samples.len());
            d.push(&samples[pos..end], &mut |_| count += 1);
            pos = end;
            chunk = if chunk == 7 { 300 } else { 7 };
        }
        assert_eq!(count, 100);
    }

    #[test]
    fn detector_recovers_from_non_finite_samples() {
        let mut samples = sine(1000.0, 0.5, 4_800);
        samples[100] = f32::NAN;
        samples[200] = f32::INFINITY;
        let out = levels(&samples);
        assert!(out.iter().all(|l| l.is_finite()), "non-finite level");
        // 10 ms after the last bad sample the level is that of the tone.
        let clean = median(levels(&sine(1000.0, 0.5, 4_800)));
        assert!((out[15] - clean).abs() < 1.0, "{} vs {clean}", out[15]);
    }
}
