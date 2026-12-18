use std::path::Path;

use anc_cli::{calibrate_wav, process_wav, OfflineOpts};
use anc_dsp::{db_to_lin, lin_to_db, rms, Calibration};

const IN_RATE: u32 = 44_100;

/// Deterministic white noise with the given RMS (dBFS).
fn white(n: usize, db: f32, seed: u64) -> Vec<f32> {
    let mut s = seed;
    let scale = db_to_lin(db) * 3.0_f32.sqrt();
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 40) as f32 / (1u64 << 23) as f32 - 1.0) * scale
        })
        .collect()
}

/// 200 ms bursts of `db` (RMS) every 500 ms over `secs`, on silence.
fn bursts(rate: u32, secs: usize, db: f32, seed: u64) -> Vec<f32> {
    let r = rate as usize;
    let mut x = vec![0.0; secs * r];
    let speech = white(x.len(), db, seed);
    let (burst, period) = (r / 5, r / 2);
    for p in 0..x.len() / period {
        let t = p * period + (period - burst);
        x[t..t + burst].copy_from_slice(&speech[t..t + burst]);
    }
    x
}

fn write_wav(path: &Path, rate: u32, channels: u16, frames: &[f32]) {
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for &s in frames {
        for _ in 0..channels {
            w.write_sample(s).unwrap();
        }
    }
    w.finalize().unwrap();
}

fn read_mono(path: &Path) -> (hound::WavSpec, Vec<f32>) {
    let mut r = hound::WavReader::open(path).unwrap();
    let spec = r.spec();
    let data = r.samples::<f32>().map(Result::unwrap).collect();
    (spec, data)
}

fn burst_rms(x: &[f32], rate: u32) -> f32 {
    // RMS over the burst samples only (non-silent input region).
    let r = rate as usize;
    let (burst, period) = (r / 5, r / 2);
    let mut acc = 0.0;
    let mut n = 0;
    for p in 0..x.len() / period {
        let t = p * period + (period - burst);
        // skip the first 50 ms of each burst (detector/gate settling)
        let seg = &x[t + r / 20..t + burst];
        acc += seg.iter().map(|s| s * s).sum::<f32>();
        n += seg.len();
    }
    (acc / n as f32).sqrt()
}

#[test]
fn process_wav_mutes_far_and_keeps_near() {
    let dir = tempfile::tempdir().unwrap();
    let (inp, out) = (dir.path().join("in.wav"), dir.path().join("out.wav"));

    let mut input = bursts(IN_RATE, 5, -20.0, 1);
    input.extend(bursts(IN_RATE, 5, -36.5, 2));
    write_wav(&inp, IN_RATE, 2, &input);

    let opts = OfflineOpts {
        cal: Calibration {
            level_db: -20.0,
            distance_cm: 15.0,
            noise_floor_db: -90.0,
        },
        max_distance_cm: 30.0,
        noise_strength: 0.4,
        range_db: None,
        ai: false,
    };
    process_wav(&inp, &out, &opts).unwrap();

    let (spec, y) = read_mono(&out);
    assert_eq!(spec.channels, 1);
    assert_eq!(spec.sample_rate, 48_000);
    assert_eq!(spec.sample_format, hound::SampleFormat::Float);
    assert!(y.len() >= 10 * 48_000, "tail was cut: {}", y.len());

    let half = 5 * 48_000;
    let near_in = burst_rms(&input[..5 * IN_RATE as usize], IN_RATE);
    let near_out = burst_rms(&y[..half], 48_000);
    let far_out = burst_rms(&y[half..10 * 48_000], 48_000);
    let diff = (lin_to_db(near_out) - lin_to_db(near_in)).abs();
    assert!(diff <= 1.0, "near differs by {diff} dB");
    let drop = lin_to_db(near_in) - lin_to_db(far_out.max(1e-9));
    assert!(drop >= 40.0, "far only {drop} dB below near ({})", rms(&y));
}

#[test]
fn calibrate_wav_returns_levels_and_rejects_silence_as_speech() {
    let dir = tempfile::tempdir().unwrap();
    let (sil, sp, bad) = (
        dir.path().join("sil.wav"),
        dir.path().join("sp.wav"),
        dir.path().join("bad.wav"),
    );
    write_wav(&sil, 48_000, 1, &white(2 * 48_000, -60.0, 3));
    let mut speech = white(48_000, -60.0, 4);
    for (i, s) in white(3 * 48_000, -20.0, 5).into_iter().enumerate() {
        if (i / 4_800) % 2 == 0 {
            speech.push(s);
        } else {
            speech.push(s * 1e-3);
        }
    }
    write_wav(&sp, 48_000, 1, &speech);

    let cal = calibrate_wav(&sil, &sp, 15.0).unwrap();
    assert_eq!(cal.distance_cm, 15.0);
    // The detector only hears 100 Hz-4 kHz, so white noise reads a few dB
    // below its full-band level; the 40 dB speech/silence gap is preserved.
    assert!(
        (cal.level_db - cal.noise_floor_db - 40.0).abs() < 2.0,
        "{cal:?}"
    );
    assert!((-32.0..-18.0).contains(&cal.level_db), "{cal:?}");

    // Speech file that is just noise: refused with a clear message.
    write_wav(&bad, 48_000, 1, &white(3 * 48_000, -60.0, 6));
    let err = calibrate_wav(&sil, &bad, 15.0).unwrap_err();
    assert!(format!("{err:#}").contains("not enough speech"), "{err:#}");
}

#[test]
fn ai_process_removes_steady_noise_and_keeps_the_tail() {
    // 3 s of white noise at -40 dBFS with loud bursts on top; with the gate
    // open (low calibration) the AI path alone has to remove the noise.
    let mut input = white(3 * 48_000, -40.0, 7);
    let opts = |ai| OfflineOpts {
        cal: Calibration {
            level_db: -80.0,
            distance_cm: 15.0,
            noise_floor_db: -100.0,
        },
        max_distance_cm: 30.0,
        noise_strength: 1.0,
        range_db: None,
        ai,
    };
    for v in &mut input[48_000..48_000 + 4_800] {
        *v *= 30.0;
    }
    let classic = anc_cli::process_samples(&input, &opts(false)).unwrap();
    let ai = anc_cli::process_samples(&input, &opts(true)).unwrap();
    // The output carries the whole input plus the (longer) AI latency.
    assert!(ai.len() > classic.len());
    let tail = |y: &[f32]| lin_to_db(rms(&y[2 * 48_000..3 * 48_000]));
    let (c, a) = (tail(&classic), tail(&ai));
    assert!(a < c - 15.0, "AI {a:.1} dB vs classic {c:.1} dB");
}
