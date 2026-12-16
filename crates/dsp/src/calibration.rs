//! Calibration data and the distance math built on it.

use serde::{Deserialize, Serialize};

use crate::{lin_to_db, Detector};

/// Minimum number of speech sub-block levels (0.5 s) for a valid calibration.
const MIN_SPEECH_LEVELS: usize = 500;
/// Margin above the noise floor for a level to count as speech.
const SPEECH_MARGIN_DB: f32 = 10.0;
/// Margin above the noise floor below which distance cannot be estimated.
const DISTANCE_MARGIN_DB: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Calibration {
    pub level_db: f32,
    pub distance_cm: f32,
    pub noise_floor_db: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationError {
    NotEnoughSpeech,
}

impl std::fmt::Display for CalibrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotEnoughSpeech => write!(f, "not enough speech to calibrate"),
        }
    }
}

impl std::error::Error for CalibrationError {}

/// Level at which the gate opens for a speaker at `max_distance_cm`:
/// `L_cal - 20*log10(d_max / d_cal)`.
pub fn open_threshold_db(cal: &Calibration, max_distance_cm: f32) -> f32 {
    cal.level_db - 20.0 * (max_distance_cm / cal.distance_cm).log10()
}

/// Inverse of [`open_threshold_db`]. `None` if the level is too close to the
/// noise floor (< floor + 6 dB) for a distance to be meaningful.
pub fn estimate_distance_cm(cal: &Calibration, level_db: f32) -> Option<f32> {
    if level_db < cal.noise_floor_db + DISTANCE_MARGIN_DB {
        return None;
    }
    Some(cal.distance_cm * 10.0_f32.powf((cal.level_db - level_db) / 20.0))
}

fn detector_levels(samples: &[f32]) -> Vec<f32> {
    let mut detector = Detector::new();
    let mut levels = Vec::with_capacity(samples.len() / 48 + 1);
    detector.push(samples, &mut |l| levels.push(l));
    levels
}

fn median(levels: &mut [f32]) -> f32 {
    if levels.is_empty() {
        return lin_to_db(0.0);
    }
    levels.sort_by(|a, b| a.total_cmp(b));
    levels[levels.len() / 2]
}

/// Median detector level of `samples` (ambient noise recording).
pub fn measure_noise_floor_db(samples: &[f32]) -> f32 {
    median(&mut detector_levels(samples))
}

/// Median detector level of the sub-blocks at least 10 dB above the noise
/// floor. Fails if fewer than 500 (0.5 s) such sub-blocks exist.
pub fn measure_speech_level_db(
    samples: &[f32],
    noise_floor_db: f32,
) -> Result<f32, CalibrationError> {
    let mut speech: Vec<f32> = detector_levels(samples)
        .into_iter()
        .filter(|&l| l >= noise_floor_db + SPEECH_MARGIN_DB)
        .collect();
    if speech.len() < MIN_SPEECH_LEVELS {
        return Err(CalibrationError::NotEnoughSpeech);
    }
    Ok(median(&mut speech))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db_to_lin, Detector};

    fn cal() -> Calibration {
        Calibration {
            level_db: -20.0,
            distance_cm: 15.0,
            noise_floor_db: -60.0,
        }
    }

    /// Deterministic white noise with the given RMS level in dBFS.
    fn noise(db: f32, n: usize, seed: u32) -> Vec<f32> {
        let mut state = seed;
        let amp = db_to_lin(db) * 3.0_f32.sqrt(); // uniform [-a, a] has rms a/sqrt(3)
        (0..n)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let u = (state >> 8) as f32 / (1u32 << 24) as f32; // [0, 1)
                (2.0 * u - 1.0) * amp
            })
            .collect()
    }

    fn tone(db: f32, n: usize) -> Vec<f32> {
        let amp = db_to_lin(db) * 2.0_f32.sqrt();
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin())
            .collect()
    }

    #[test]
    fn threshold_for_double_distance_is_6db_lower() {
        let t = open_threshold_db(&cal(), 30.0);
        assert!((t - (-20.0 - 6.0206)).abs() < 0.01, "{t}");
    }

    #[test]
    fn estimate_distance_inverts_threshold() {
        let c = cal();
        let d = estimate_distance_cm(&c, open_threshold_db(&c, 30.0)).unwrap();
        assert!((d - 30.0).abs() < 0.1, "{d}");
    }

    #[test]
    fn estimate_distance_none_near_noise_floor() {
        let c = Calibration {
            level_db: -20.0,
            distance_cm: 15.0,
            noise_floor_db: -60.0,
        };
        assert_eq!(estimate_distance_cm(&c, -56.0), None);
    }

    #[test]
    fn measure_speech_level_finds_burst_level() {
        let mut s = noise(-60.0, 96_000, 1);
        let t = tone(-20.0, 96_000);
        s.extend_from_slice(&t);
        let floor = measure_noise_floor_db(&s[..96_000]);
        let got = measure_speech_level_db(&s, floor).unwrap();

        let mut d = Detector::new();
        let mut lv = Vec::new();
        d.push(&t, &mut |l| lv.push(l));
        lv.sort_by(|a, b| a.total_cmp(b));
        let reference = lv[lv.len() / 2];
        assert!((got - reference).abs() < 1.0, "got {got} ref {reference}");
    }

    #[test]
    fn measure_speech_level_rejects_noise_only() {
        let s = noise(-60.0, 144_000, 2);
        let floor = measure_noise_floor_db(&s);
        assert_eq!(
            measure_speech_level_db(&s, floor),
            Err(CalibrationError::NotEnoughSpeech)
        );
    }
}
