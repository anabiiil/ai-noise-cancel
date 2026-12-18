//! Offline WAV processing and calibration, mirroring the live pipeline.

use std::path::Path;

use anc_ai::InlineEnhancer;
use anc_dsp::{
    atten_lim_db, measure_noise_floor_db, measure_speech_level_db, Calibration, Mode, Processor,
    SAMPLE_RATE,
};
use anyhow::{bail, Context, Result};
use rubato::audioadapter_buffers::owned::InterleavedOwned;
use rubato::{Fft, FixedSync, Resampler};

/// Callback size used for processing; the output does not depend on it.
const BLOCK: usize = 512;
/// Zeros fed after the input so the pipeline's tail is not cut: its settled
/// latency (`Processor::normal_latency_samples`) plus this margin.
const FLUSH_MARGIN: usize = 480;
const RESAMPLE_CHUNK: usize = 1024;

pub struct OfflineOpts {
    pub cal: Calibration,
    pub max_distance_cm: f32,
    pub noise_strength: f32,
    /// Closed-gate attenuation in dB; `None` is a full mute.
    pub range_db: Option<f32>,
    /// Use the AI enhancer (DeepFilterNet) instead of the spectral
    /// denoiser.
    pub ai: bool,
}

/// Reads any WAV (int or float, any rate and channel count) as mono 48 kHz.
fn read_mono_48k(path: &Path) -> Result<Vec<f32>> {
    let mut reader =
        hound::WavReader::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    if channels == 0 {
        bail!("{} has no channels", path.display());
    }
    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<_, _>>()
            .with_context(|| format!("cannot read {}", path.display()))?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()
                .with_context(|| format!("cannot read {}", path.display()))?
        }
    };
    let mono: Vec<f32> = interleaved
        .chunks_exact(channels)
        .map(|f| f.iter().sum::<f32>() / channels as f32)
        .collect();
    if spec.sample_rate == SAMPLE_RATE {
        return Ok(mono);
    }
    resample_to_48k(mono, spec.sample_rate)
}

fn resample_to_48k(mono: Vec<f32>, rate: u32) -> Result<Vec<f32>> {
    if mono.is_empty() {
        return Ok(mono);
    }
    let frames = mono.len();
    let input = InterleavedOwned::new_from(mono, 1, frames)?;
    let mut resampler = Fft::<f32>::new(
        rate as usize,
        SAMPLE_RATE as usize,
        RESAMPLE_CHUNK,
        1,
        FixedSync::Both,
    )
    .with_context(|| format!("cannot resample from {rate} Hz"))?;
    Ok(resampler.process_all(&input, frames, None)?.take_data())
}

/// Runs the Normal-mode pipeline over `input`; output is `input` plus the
/// pipeline latency long (and, like the live pipeline, delayed by it).
pub fn process_samples(input: &[f32], opts: &OfflineOpts) -> Result<Vec<f32>> {
    let mut p = Processor::new(BLOCK);
    p.set_calibration(Some(opts.cal), opts.max_distance_cm);
    p.set_gate_range(opts.range_db);
    if opts.ai {
        // The model runs inside `push` here, so it never falls behind.
        let enhancer = InlineEnhancer::new(atten_lim_db(opts.noise_strength))?;
        p.set_enhancer(Some(Box::new(enhancer)));
        p.set_block_hint(BLOCK);
        p.set_ai(true);
    }
    p.set_noise_strength(opts.noise_strength);
    p.set_mode(Mode::Normal);
    if p.mode() != Mode::Normal {
        bail!("Normal mode refused the calibration");
    }
    let flush = p.normal_latency_samples() + FLUSH_MARGIN;
    let mut out = Vec::with_capacity(input.len() + flush);
    out.extend_from_slice(input);
    out.resize(input.len() + flush, 0.0);
    for block in out.chunks_mut(BLOCK) {
        p.process(block);
    }
    if opts.ai && !(p.ai_active() && p.ai_misses() == 0) {
        bail!("the AI enhancer stopped part-way; the output would be partly classic");
    }
    Ok(out)
}

pub fn process_wav(input: &Path, output: &Path, opts: &OfflineOpts) -> Result<()> {
    let samples = read_mono_48k(input)?;
    let processed = process_samples(&samples, opts)?;
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(output, spec)
        .with_context(|| format!("cannot create {}", output.display()))?;
    for s in processed {
        writer.write_sample(s)?;
    }
    writer.finalize()?;
    Ok(())
}

pub fn calibrate_wav(silence: &Path, speech: &Path, distance_cm: f32) -> Result<Calibration> {
    let noise_floor_db = measure_noise_floor_db(&read_mono_48k(silence)?);
    let level_db = measure_speech_level_db(&read_mono_48k(speech)?, noise_floor_db)
        .map_err(anyhow::Error::new)
        .context("calibration refused: the speech recording has too little speech above the noise floor (need at least 0.5 s)")?;
    Ok(Calibration {
        level_db,
        distance_cm,
        noise_floor_db,
    })
}
