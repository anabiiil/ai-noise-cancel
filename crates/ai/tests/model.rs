//! Tests with the real embedded DeepFilterNet3 model.

use std::time::{Duration, Instant};

use anc_ai::{AiWorker, InlineEnhancer, Model, HOP, MODEL_LATENCY};
use anc_dsp::{lin_to_db, rms, Calibration, EnhancerSource, EnhancerState, Mode, Processor};

const SR: usize = 48_000;

/// Deterministic white noise in [-1, 1).
fn white(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        })
        .collect()
}

/// Pink noise (Paul Kellet's filter over white noise), roughly [-1, 1].
fn pink(n: usize, seed: u64) -> Vec<f32> {
    let mut b = [0.0f32; 7];
    white(n, seed)
        .into_iter()
        .map(|w| {
            b[0] = 0.99886 * b[0] + w * 0.0555179;
            b[1] = 0.99332 * b[1] + w * 0.0750759;
            b[2] = 0.96900 * b[2] + w * 0.153_852;
            b[3] = 0.86650 * b[3] + w * 0.3104856;
            b[4] = 0.55000 * b[4] + w * 0.5329522;
            b[5] = -0.7616 * b[5] - w * 0.0168980;
            let y = b.iter().sum::<f32>() + w * 0.5362;
            b[6] = w * 0.115926;
            y * 0.11
        })
        .collect()
}

fn scaled(x: Vec<f32>, db: f32) -> Vec<f32> {
    let g = 10f32.powf(db / 20.0) / rms(&x);
    x.into_iter().map(|v| v * g).collect()
}

fn run_model(m: &mut Model, input: &[f32]) -> Vec<f32> {
    let mut out = vec![0.0; input.len() / HOP * HOP];
    let (ins, _) = input.as_chunks::<HOP>();
    let (outs, _) = out.as_chunks_mut::<HOP>();
    for (i, o) in ins.iter().zip(outs.iter_mut()) {
        m.process_hop(i, o).unwrap();
    }
    out
}

/// Lag in `0..max_lag` where `y` best matches `x`, over `x[from..to]`.
fn best_lag(x: &[f32], y: &[f32], from: usize, to: usize, max_lag: usize) -> usize {
    (0..max_lag)
        .max_by(|&a, &b| {
            let c = |d: usize| -> f64 {
                (from..to)
                    .map(|i| f64::from(x[i]) * f64::from(y[i + d]))
                    .sum()
            };
            c(a).total_cmp(&c(b))
        })
        .unwrap()
}

#[test]
fn model_delay_measures_as_the_declared_latency() {
    // At a 6 dB limit half of the noisy input is mixed back, so the
    // correlation peak is sharp at the true delay.
    let mut m = Model::load(6.0).unwrap();
    let x = scaled(white(3 * SR, 1), -25.0);
    let y = run_model(&mut m, &x);
    let lag = best_lag(&x, &y, SR, 2 * SR, 4_000);
    assert_eq!(lag, MODEL_LATENCY);
}

#[test]
fn quiet_hops_keep_the_model_timeline() {
    // Noise, then 300 ms far below -70 dBFS, then noise again: DfTract
    // alone would skip the quiet hops and shift its output.
    let mut m = Model::load(6.0).unwrap();
    let mut x = scaled(white(3 * SR, 2), -25.0);
    for v in &mut x[SR..SR + SR * 3 / 10] {
        *v *= 1e-4;
    }
    let y = run_model(&mut m, &x);
    assert_eq!(
        best_lag(&x, &y, 2 * SR, 2 * SR + SR / 2, 4_000),
        MODEL_LATENCY
    );
    assert!(y.iter().all(|v| v.is_finite()));
}

#[test]
fn white_and_pink_noise_lose_at_least_15_db() {
    for (name, x) in [
        ("white", scaled(white(4 * SR, 3), -30.0)),
        ("pink", scaled(pink(4 * SR, 4), -30.0)),
    ] {
        let mut m = Model::load(100.0).unwrap();
        let y = run_model(&mut m, &x);
        // After a 1 s warm-up.
        let d_in = lin_to_db(rms(&x[2 * SR..4 * SR - MODEL_LATENCY]));
        let d_out = lin_to_db(rms(&y[2 * SR + MODEL_LATENCY..]));
        eprintln!("{name}: {d_in:.1} dB -> {d_out:.1} dB");
        assert!(d_in - d_out >= 15.0, "{name}: only {:.1} dB", d_in - d_out);
    }
}

#[test]
fn processor_latency_with_ai_matches_the_measured_delay() {
    for block in [128, 480] {
        let mut p = Processor::new(block);
        p.set_calibration(
            Some(Calibration {
                level_db: -60.0,
                distance_cm: 15.0,
                noise_floor_db: -100.0,
            }),
            30.0,
        );
        p.set_enhancer(Some(Box::new(InlineEnhancer::new(100.0).unwrap())));
        // Strength 0: a 6 dB limit, so the noise passes at half level.
        p.set_noise_strength(0.0);
        p.set_block_hint(block);
        p.set_ai(true);
        p.set_mode(Mode::Normal);
        let x = scaled(white(3 * SR, 5), -20.0);
        let mut y = x.clone();
        for chunk in y.chunks_mut(block) {
            p.process(chunk);
        }
        assert!(p.ai_active(), "block {block}");
        assert_eq!(p.ai_misses(), 0);
        let lat = p.latency_samples();
        assert!(lat > MODEL_LATENCY);
        let lag = best_lag(&x, &y, SR, 2 * SR, 6_000);
        assert_eq!(lag, lat, "block {block}");
    }
}

#[test]
fn worker_output_matches_the_model_and_drop_joins_the_thread() {
    let x = scaled(pink(2 * SR, 6), -30.0);
    let want = run_model(&mut Model::load(100.0).unwrap(), &x);

    let worker = AiWorker::spawn().unwrap();
    assert_eq!(worker.state(), EnhancerState::Idle);
    let mut q = worker.connect();
    q.set_atten_lim_db(100.0);
    q.request();
    let t0 = Instant::now();
    while worker.state() != EnhancerState::Ready {
        assert!(t0.elapsed() < Duration::from_secs(20), "model never loaded");
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut got = vec![0.0; want.len()];
    let mut done = 0;
    for hop in x.as_chunks::<HOP>().0 {
        assert_eq!(q.push(hop), HOP);
        let t0 = Instant::now();
        while q.available() < HOP {
            assert!(t0.elapsed() < Duration::from_secs(5), "worker stalled");
            std::thread::sleep(Duration::from_micros(200));
        }
        done += q.pop(&mut got[done..done + HOP]);
    }
    assert_eq!(got, want, "worker output differs from the model's");
    let stats = worker.stats();
    assert_eq!(stats.hops, (x.len() / HOP) as u64);
    eprintln!(
        "worker: {} hops, avg {:.3} ms, max {:.3} ms",
        stats.hops, stats.avg_ms, stats.max_ms
    );

    // A second queue replaces the first and keeps the loaded model.
    let mut q2 = worker.connect();
    assert_eq!(q2.state(), EnhancerState::Ready);
    q2.push(&x[..HOP]);
    let t0 = Instant::now();
    while q2.available() < HOP {
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "second queue not served"
        );
        std::thread::sleep(Duration::from_micros(200));
    }

    let t0 = Instant::now();
    drop(worker);
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "shutdown took too long"
    );
    // Queues outlive the worker harmlessly.
    q.push(&x[..HOP]);
    assert_eq!(q.available(), 0);
}

/// Manual speech check: `ANC_SPEECH_WAV=/path/to/speech.wav` (mono or
/// stereo, 48 kHz). Mixes the speech with pink noise at 0 dB SNR and
/// prints how much of the noise and of the speech survive. Never commit a
/// recording of a real person.
#[test]
#[ignore]
fn speech_in_noise_report() {
    let Ok(path) = std::env::var("ANC_SPEECH_WAV") else {
        eprintln!("ANC_SPEECH_WAV not set; skipped");
        return;
    };
    let mut r = hound::WavReader::open(&path).unwrap();
    let spec = r.spec();
    assert_eq!(spec.sample_rate, 48_000, "resample to 48 kHz first");
    let ch = spec.channels as usize;
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().map(Result::unwrap).collect(),
        hound::SampleFormat::Int => {
            let k = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>().map(|s| s.unwrap() as f32 * k).collect()
        }
    };
    let speech: Vec<f32> = raw.chunks_exact(ch).map(|f| f[0]).collect();
    let speech = scaled(speech, -25.0);
    let noise = scaled(pink(speech.len(), 9), -25.0);
    let mix: Vec<f32> = speech.iter().zip(&noise).map(|(a, b)| a + b).collect();
    let mut m = Model::load(100.0).unwrap();
    let y = run_model(&mut m, &mix);
    let n = y.len() - MODEL_LATENCY;
    // Project the output onto the delayed clean speech.
    let s = &speech[..n];
    let o = &y[MODEL_LATENCY..];
    let dot: f64 = s
        .iter()
        .zip(o)
        .map(|(a, b)| f64::from(*a) * f64::from(*b))
        .sum();
    let ss: f64 = s.iter().map(|a| f64::from(*a).powi(2)).sum();
    let k = (dot / ss) as f32;
    let resid: Vec<f32> = s.iter().zip(o).map(|(a, b)| b - k * a).collect();
    eprintln!(
        "speech gain {:.1} dB, SNR in 0.0 dB, SNR out {:.1} dB",
        lin_to_db(k.abs()),
        lin_to_db(k.abs() * rms(s)) - lin_to_db(rms(&resid))
    );
}
