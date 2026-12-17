//! Interleaved <-> mono helpers. Allocation-free; safe for audio callbacks.

/// Folds interleaved `channels`-channel audio into mono.
///
/// `pick = Some(c)` copies channel `c`; `None` (or a `c` beyond the channel
/// count) averages all channels. Writes `min(out.len(), frames)` samples and
/// zeroes the rest of `out`.
pub fn downmix(interleaved: &[f32], channels: usize, pick: Option<usize>, out: &mut [f32]) {
    if channels == 0 {
        out.fill(0.0);
        return;
    }
    let frames = interleaved.chunks_exact(channels);
    let mut written = 0;
    match pick.filter(|&c| c < channels) {
        Some(c) => {
            for (o, frame) in out.iter_mut().zip(frames) {
                *o = frame[c];
                written += 1;
            }
        }
        None => {
            let inv = 1.0 / channels as f32;
            for (o, frame) in out.iter_mut().zip(frames) {
                *o = frame.iter().sum::<f32>() * inv;
                written += 1;
            }
        }
    }
    out[written..].fill(0.0);
    // One NaN or infinity would poison the resampler and every DSP state
    // downstream; a device should never send one, but treat it as silence.
    for s in out[..written].iter_mut() {
        if !s.is_finite() {
            *s = 0.0;
        }
    }
}

/// Copies each mono sample to every channel of an interleaved buffer.
/// Writes `min(mono.len(), out.len() / channels)` frames and zeroes the rest
/// of `out`.
pub fn upmix(mono: &[f32], channels: usize, out: &mut [f32]) {
    if channels == 0 {
        out.fill(0.0);
        return;
    }
    let mut written = 0;
    for (frame, &s) in out.chunks_exact_mut(channels).zip(mono) {
        frame.fill(s);
        written += channels;
    }
    out[written..].fill(0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmix_averages_or_picks() {
        let input = [1.0, 0.0, 1.0, 0.0];
        let mut out = [0.0; 2];
        downmix(&input, 2, None, &mut out);
        assert_eq!(out, [0.5, 0.5]);
        downmix(&input, 2, Some(0), &mut out);
        assert_eq!(out, [1.0, 1.0]);
        downmix(&input, 2, Some(1), &mut out);
        assert_eq!(out, [0.0, 0.0]);
    }

    #[test]
    fn downmix_mono_and_out_of_range_pick() {
        let mut out = [0.0; 3];
        downmix(&[0.1, 0.2, 0.3], 1, None, &mut out);
        assert_eq!(out, [0.1, 0.2, 0.3]);
        // A pick beyond the channel count falls back to averaging.
        downmix(&[1.0, 0.0, 1.0, 0.0, 1.0, 0.0], 2, Some(7), &mut out);
        assert_eq!(out, [0.5, 0.5, 0.5]);
    }

    #[test]
    fn upmix_copies_to_all_channels() {
        let mut out = [0.0; 6];
        upmix(&[0.25, -0.5, 1.0], 2, &mut out);
        assert_eq!(out, [0.25, 0.25, -0.5, -0.5, 1.0, 1.0]);
    }

    #[test]
    fn tails_are_zeroed_not_stale() {
        let mut out = [9.0; 4];
        downmix(&[1.0, 1.0, 0.5, 0.5], 2, None, &mut out);
        assert_eq!(out, [1.0, 0.5, 0.0, 0.0]);
        let mut out = [9.0; 7];
        upmix(&[0.5, 0.25], 2, &mut out);
        assert_eq!(out, [0.5, 0.5, 0.25, 0.25, 0.0, 0.0, 0.0]);
        let mut out = [9.0; 2];
        downmix(&[1.0], 0, None, &mut out);
        assert_eq!(out, [0.0, 0.0]);
    }

    #[test]
    fn downmix_replaces_non_finite_samples_with_zero() {
        let mut out = [9.0; 3];
        downmix(&[f32::NAN, 0.5, f32::INFINITY], 1, None, &mut out);
        assert_eq!(out, [0.0, 0.5, 0.0]);
        let mut out = [9.0; 2];
        downmix(&[f32::NAN, 1.0, 0.5, 0.5], 2, None, &mut out);
        assert_eq!(out, [0.0, 0.5]);
        downmix(&[1.0, f32::NEG_INFINITY, 0.5, 0.5], 2, Some(1), &mut out);
        assert_eq!(out, [0.0, 0.5]);
    }
}
