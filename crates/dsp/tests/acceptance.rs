//! Near/far acceptance tests on a synthetic voice: 200 ms bursts of
//! band-limited noise (300 Hz-3 kHz) separated by 300 ms gaps, over a
//! -60 dBFS room-noise bed.

use anc_dsp::{
    db_to_lin, lin_to_db, measure_noise_floor_db, measure_speech_level_db, rms, Calibration, Mode,
    Processor,
};
use realfft::RealFftPlanner;

const SR: usize = 48_000;
const BURST: usize = SR / 5; // 200 ms
const GAP: usize = SR * 3 / 10; // 300 ms
const PERIOD: usize = BURST + GAP;
const LATENCY: usize = 480;
const NEAR_DB: f32 = -20.0;
const ROOM_DB: f32 = -60.0;
const CAL_CM: f32 = 15.0;
const MAX_CM: f32 = 30.0;
/// Callback sizes every test runs at; outputs must agree.
const BLOCKS: [usize; 2] = [48, 512];

fn ms(m: usize) -> usize {
    m * 48
}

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

/// White noise band-limited to 300 Hz-3 kHz, normalized to `db` RMS.
fn band_noise(n: usize, db: f32, seed: u64) -> Vec<f32> {
    let mut x = white(n, 0.0, seed);
    let mut planner = RealFftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(n);
    let inv = planner.plan_fft_inverse(n);
    let mut spec = fwd.make_output_vec();
    fwd.process(&mut x, &mut spec).unwrap();
    let hz = SR as f32 / n as f32;
    for (k, c) in spec.iter_mut().enumerate() {
        let f = k as f32 * hz;
        if !(300.0..=3000.0).contains(&f) {
            *c = Default::default();
        }
    }
    inv.process(&mut spec, &mut x).unwrap();
    let g = db_to_lin(db) / rms(&x);
    x.iter_mut().for_each(|s| *s *= g);
    x
}

/// Onsets of the bursts in a signal of `n` samples; each period starts
/// with its gap.
fn onsets(n: usize) -> impl Iterator<Item = usize> {
    (0..n / PERIOD).map(|p| p * PERIOD + GAP)
}

/// Bursty voice at `db` during bursts, on a room-noise bed.
fn voice(n: usize, db: f32, seed: u64) -> Vec<f32> {
    let speech = band_noise(n, db, seed);
    let mut x = white(n, ROOM_DB, seed ^ 0xa5a5_a5a5);
    for t in onsets(n) {
        for i in t..t + BURST {
            x[i] += speech[i];
        }
    }
    x
}

fn calibration() -> Calibration {
    let floor = measure_noise_floor_db(&white(SR, ROOM_DB, 11));
    let level = measure_speech_level_db(&voice(3 * SR, NEAR_DB, 12), floor).unwrap();
    assert!((level - NEAR_DB).abs() < 1.5, "calibrated level {level}");
    Calibration {
        level_db: level,
        distance_cm: CAL_CM,
        noise_floor_db: floor,
    }
}

fn processor() -> Processor {
    let mut p = Processor::new(512);
    p.set_calibration(Some(calibration()), MAX_CM);
    p.set_mode(Mode::Normal);
    assert_eq!(p.mode(), Mode::Normal);
    p
}

/// Processes `input` in `block`-sample callbacks with a fresh processor;
/// also returns the gate state after every callback.
fn run(input: &[f32], block: usize) -> (Vec<f32>, Vec<bool>) {
    let mut p = processor();
    let mut out = input.to_vec();
    let mut open = Vec::new();
    for chunk in out.chunks_mut(block) {
        p.process(chunk);
        open.push(p.meter().gate_open);
    }
    (out, open)
}

/// Runs `input` at every size in [`BLOCKS`], asserts the outputs agree and
/// returns the outputs with the gate states of the 48-sample (1 ms) run.
fn run_all_sizes(input: &[f32]) -> (Vec<Vec<f32>>, Vec<bool>) {
    let runs: Vec<_> = BLOCKS.iter().map(|&b| run(input, b)).collect();
    let max_diff = runs[0]
        .0
        .iter()
        .zip(&runs[1].0)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_diff <= 1e-4,
        "block sizes {BLOCKS:?} differ by {max_diff}"
    );
    let open = runs[0].1.clone();
    (runs.into_iter().map(|r| r.0).collect(), open)
}

#[test]
fn near_voice_is_never_gated_mid_word() {
    let n = 10 * SR;
    let input = voice(n, NEAR_DB, 21);
    let (outs, _) = run_all_sizes(&input);

    let win = ms(5);
    let mut worst = f32::INFINITY;
    for (out, t) in outs.iter().flat_map(|o| onsets(n).map(move |t| (o, t))) {
        // Every 5 ms window (1 ms steps) from onset + 5 ms to burst end.
        let mut a = t + win;
        while a + win <= t + BURST && a + win + LATENCY <= n {
            let d_in = lin_to_db(rms(&input[a..a + win]));
            let d_out = lin_to_db(rms(&out[a + LATENCY..a + LATENCY + win]));
            let diff = d_out - d_in;
            worst = worst.min(diff);
            assert!(
                diff >= -1.0,
                "burst at {} ms, window at +{} ms: {diff:.2} dB",
                t / 48,
                (a - t) / 48
            );
            a += ms(1);
        }
    }
    eprintln!("near voice: worst window {worst:.2} dB");
}

#[test]
fn far_voice_is_muted() {
    let far_db = NEAR_DB - 20.0 * (100.0 / CAL_CM).log10();
    let input = voice(10 * SR, far_db, 31);
    // Gate state from the 48-sample run: one reading per millisecond.
    let (_, open) = run_all_sizes(&input);
    let open_ms = open.iter().filter(|&&o| o).count();
    assert!(open_ms <= 100, "gate open {open_ms} ms in 10 s");
}

#[test]
fn quiet_room_noise_stays_muted() {
    let input = white(3 * SR, ROOM_DB, 41);
    let (outs, _) = run_all_sizes(&input);
    for out in outs {
        let tail = rms(&out[SR..]);
        assert!(tail < 1e-5, "output rms {tail}");
    }
}
