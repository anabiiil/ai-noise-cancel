//! The DeepFilterNet model, one hop at a time.

use anyhow::{bail, Context, Result};
use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::{ArrayView2, ArrayViewMut2};

/// Samples per model hop at 48 kHz.
pub const HOP: usize = 480;
/// Delay from a raw sample to its enhanced copy: the 960-point STFT's
/// overlap (480) plus two hops of model lookahead. Checked against the
/// loaded model and measured by cross-correlation in the tests.
pub const MODEL_LATENCY: usize = 1440;

/// DfTract outputs zeros, without advancing its buffers, for a hop whose
/// mean square is below 1e-7 (-70 dBFS RMS). A quiet mic would then shift
/// the model's timeline, so such hops get a tiny dither first.
const SILENT_MEAN_SQUARE: f32 = 1e-7;
/// Peak of the uniform dither: RMS 4e-4 (-68 dBFS), mean square 1.6e-7.
const DITHER_PEAK: f32 = 4e-4 * 1.732_050_8;

pub struct Model {
    df: DfTract,
    atten_db: f32,
    buf: Vec<f32>,
    dither: u32,
}

impl Model {
    /// Loads the embedded DFN3 model (about 70 ms in release; allocates).
    pub fn load(atten_db: f32) -> Result<Self> {
        let rp = RuntimeParams::default_with_ch(1).with_atten_lim(atten_db);
        let df = DfTract::new(DfParams::default(), &rp).context("cannot load DeepFilterNet")?;
        if df.sr != 48_000 || df.hop_size != HOP {
            bail!(
                "unexpected DeepFilterNet model: {} Hz, hop {}",
                df.sr,
                df.hop_size
            );
        }
        let latency = df.fft_size - df.hop_size + df.lookahead * df.hop_size;
        if latency != MODEL_LATENCY {
            bail!("unexpected DeepFilterNet latency {latency}");
        }
        Ok(Self {
            df,
            atten_db,
            buf: vec![0.0; HOP],
            dither: 0x2545_f491,
        })
    }

    /// Attenuation limit in dB; 100 or more is unlimited.
    pub fn set_atten_lim_db(&mut self, db: f32) {
        if db.is_finite() && db != self.atten_db {
            self.atten_db = db;
            self.df.set_atten_lim(db);
        }
    }

    pub fn atten_lim_db(&self) -> f32 {
        self.atten_db
    }

    /// Enhances one hop: `input` and `out` are [`HOP`] samples long.
    pub fn process_hop(&mut self, input: &[f32], out: &mut [f32]) -> Result<()> {
        if input.len() != HOP || out.len() != HOP {
            bail!("a hop is {HOP} samples");
        }
        self.buf.copy_from_slice(input);
        let ms = self.buf.iter().map(|x| x * x).sum::<f32>() / HOP as f32;
        if ms < SILENT_MEAN_SQUARE {
            for x in &mut self.buf {
                // xorshift32, mapped to [-1, 1).
                self.dither ^= self.dither << 13;
                self.dither ^= self.dither >> 17;
                self.dither ^= self.dither << 5;
                let u = (self.dither >> 8) as f32 / (1u32 << 23) as f32 - 1.0;
                *x += u * DITHER_PEAK;
            }
        }
        let noisy = ArrayView2::from_shape((1, HOP), &self.buf[..])?;
        let enh = ArrayViewMut2::from_shape((1, HOP), out)?;
        self.df.process(noisy, enh)?;
        Ok(())
    }
}
