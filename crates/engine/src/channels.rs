//! Interleaved <-> mono helpers. Allocation-free; safe for audio callbacks.

/// Folds interleaved `channels`-channel audio into mono.
///
/// `pick = Some(c)` copies channel `c`; `None` (or a `c` beyond the channel
/// count) averages all channels. Writes `min(out.len(), frames)` samples.
pub fn downmix(interleaved: &[f32], channels: usize, pick: Option<usize>, out: &mut [f32]) {
    if channels == 0 {
        return;
    }
    let frames = interleaved.chunks_exact(channels);
    match pick.filter(|&c| c < channels) {
        Some(c) => {
            for (o, frame) in out.iter_mut().zip(frames) {
                *o = frame[c];
            }
        }
        None => {
            let inv = 1.0 / channels as f32;
            for (o, frame) in out.iter_mut().zip(frames) {
                *o = frame.iter().sum::<f32>() * inv;
            }
        }
    }
}

/// Copies each mono sample to every channel of an interleaved buffer.
/// Writes `min(mono.len(), out.len() / channels)` frames.
pub fn upmix(mono: &[f32], channels: usize, out: &mut [f32]) {
    if channels == 0 {
        return;
    }
    for (frame, &s) in out.chunks_exact_mut(channels).zip(mono) {
        frame.fill(s);
    }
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
}
