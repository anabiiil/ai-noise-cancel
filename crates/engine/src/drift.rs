//! Clock-drift control between the input and output devices.

/// Lowest/highest relative ratio ever returned (+-0.5 %).
const MAX_DEVIATION: f64 = 0.005;
/// Proportional gain: ratio change per sample of fill error.
const KP: f64 = 3.3e-5;
/// Integral gain per `update` call (calls are assumed ~10 ms apart, so this
/// is ~1.33e-5 per second). Together with `KP` the loop is critically damped
/// at about 0.8 rad/s for a 48 kHz ring.
const KI: f64 = 1.33e-7;
/// Smoothing of the measured fill (per call); callbacks make the raw fill
/// jump by a whole block.
const FILL_SMOOTHING: f64 = 0.1;

/// PI controller that keeps the ring fill near `target_fill` by nudging the
/// output-side resampler.
///
/// **Convention.** [`update`](Self::update) returns the *relative* resample
/// ratio for rubato's async resampler (`set_resample_ratio_relative`) on the
/// output side, which converts 48 kHz to the device rate. The ratio is
/// `output frames / input frames`, relative to the nominal ratio:
///
/// - ring fuller than target -> ratio < 1: fewer output frames per input
///   frame, i.e. more input is consumed per output frame, so the ring drains
///   faster;
/// - ring emptier than target -> ratio > 1: the ring is consumed more slowly.
///
/// The result is clamped to `[0.995, 1.005]`. Call it once per output
/// callback (about every 10 ms). No allocation.
#[derive(Clone, Debug)]
pub struct DriftController {
    target: f64,
    smoothed: f64,
    integral: f64,
}

impl DriftController {
    pub fn new(target_fill: usize) -> Self {
        Self {
            target: target_fill as f64,
            smoothed: target_fill as f64,
            integral: 0.0,
        }
    }

    /// Feeds the current ring fill (in samples); returns the relative ratio.
    pub fn update(&mut self, fill: usize) -> f64 {
        self.smoothed += FILL_SMOOTHING * (fill as f64 - self.smoothed);
        let err = self.smoothed - self.target;
        let integral = self.integral + err;
        let raw = 1.0 - KP * err - KI * integral;
        // Anti-windup: stop integrating while the output is saturated and the
        // error would push it further into the clamp.
        let saturated =
            (raw < 1.0 - MAX_DEVIATION && err > 0.0) || (raw > 1.0 + MAX_DEVIATION && err < 0.0);
        if !saturated {
            self.integral = integral;
        }
        let ratio = 1.0 - KP * err - KI * self.integral;
        ratio.clamp(1.0 - MAX_DEVIATION, 1.0 + MAX_DEVIATION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Producer pushes 48 kHz input at exactly 480 samples per 10 ms step.
    /// The consumer's device clock runs `1 + clock_error` times its declared
    /// rate, so it needs `480 * (1 + clock_error)` output frames per step; the
    /// resampler turns each output frame into `1 / ratio` input samples.
    fn simulate(clock_error: f64, start_offset: f64) -> (f64, f64, f64) {
        let target = 1920usize;
        let mut ctl = DriftController::new(target);
        let mut fill = target as f64 + start_offset;
        let (mut worst_after_5s, mut lo, mut hi) = (0.0f64, f64::MAX, f64::MIN);
        for step in 0..6000 {
            let ratio = ctl.update(fill.max(0.0) as usize);
            lo = lo.min(ratio);
            hi = hi.max(ratio);
            let n_out = 480.0 * (1.0 + clock_error);
            fill += 480.0 - n_out / ratio;
            if step >= 500 {
                worst_after_5s = worst_after_5s.max((fill - target as f64).abs());
            }
        }
        (worst_after_5s, lo, hi)
    }

    #[test]
    fn drift_controller_converges() {
        let (worst, lo, hi) = simulate(0.001, 0.0);
        assert!(worst <= 480.0, "fill strayed {worst} samples from target");
        assert!(lo >= 0.995 && hi <= 1.005, "ratio left bounds: {lo}..{hi}");
    }

    #[test]
    fn drift_controller_handles_rate_mismatch() {
        let (worst, lo, hi) = simulate(-0.001, 0.0);
        assert!(worst <= 480.0, "fill strayed {worst} samples from target");
        assert!(lo >= 0.995 && hi <= 1.005, "ratio left bounds: {lo}..{hi}");
    }

    #[test]
    fn drift_controller_recovers_from_initial_offset() {
        let (worst, ..) = simulate(0.001, 1000.0);
        assert!(worst <= 480.0, "fill strayed {worst} samples from target");
        let (worst, ..) = simulate(-0.001, -1000.0);
        assert!(worst <= 480.0, "fill strayed {worst} samples from target");
    }

    #[test]
    fn fuller_than_target_means_ratio_below_one() {
        let mut ctl = DriftController::new(1920);
        let mut r = 1.0;
        for _ in 0..100 {
            r = ctl.update(3000);
        }
        assert!(r < 1.0, "ratio {r}");
        let mut ctl = DriftController::new(1920);
        for _ in 0..100 {
            r = ctl.update(500);
        }
        assert!(r > 1.0, "ratio {r}");
    }

    #[test]
    fn ratio_is_clamped_and_integral_does_not_wind_up() {
        let mut ctl = DriftController::new(1920);
        for _ in 0..100_000 {
            let r = ctl.update(1_000_000);
            assert!((0.995..=1.005).contains(&r));
        }
        // After a long saturation the controller must come back quickly.
        let mut r = 0.0;
        for _ in 0..600 {
            r = ctl.update(1920);
        }
        assert!(r > 0.995 && r < 1.0 + 1e-3, "slow recovery: {r}");
    }
}
