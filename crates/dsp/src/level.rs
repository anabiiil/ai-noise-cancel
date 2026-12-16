/// Linear amplitude to decibels. Values at or below 1e-6 floor at -120 dB.
pub fn lin_to_db(x: f32) -> f32 {
    if x <= 1e-6 {
        -120.0
    } else {
        20.0 * x.log10()
    }
}

/// Decibels to linear amplitude.
pub fn db_to_lin(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Root-mean-square of a block. Returns 0.0 for an empty block.
pub fn rms(block: &[f32]) -> f32 {
    if block.is_empty() {
        return 0.0;
    }
    let sum: f32 = block.iter().map(|s| s * s).sum();
    (sum / block.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_round_trip() {
        for db in [-60.0_f32, -20.0, 0.0] {
            assert!((lin_to_db(db_to_lin(db)) - db).abs() < 1e-4);
        }
    }

    #[test]
    fn silence_floors_at_minus_120() {
        assert_eq!(lin_to_db(0.0), -120.0);
    }

    #[test]
    fn rms_of_full_scale_sine_is_minus_3db() {
        let s: Vec<f32> = (0..48_000)
            .map(|n| (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / 48_000.0).sin())
            .collect();
        assert!((lin_to_db(rms(&s)) + 3.01).abs() < 0.05);
    }
}
