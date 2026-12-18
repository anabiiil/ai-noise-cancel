mod ai_path;
pub mod calibration;
pub mod denoise;
pub mod detector;
pub mod enhancer;
pub mod gate;
pub mod level;
pub mod processor;

pub use calibration::{
    estimate_distance_cm, measure_noise_floor_db, measure_speech_level_db, open_threshold_db,
    Calibration, CalibrationError,
};
pub use denoise::NoiseSuppressor;
pub use detector::Detector;
pub use enhancer::{Enhancer, EnhancerSource, EnhancerState};
pub use gate::{DistanceGate, GateParams};
pub use level::{db_to_lin, lin_to_db, rms};
pub use processor::{atten_lim_db, MeterSnapshot, Mode, Processor};

pub const SAMPLE_RATE: u32 = 48_000;

/// Per-block state shared between stages.
///
/// The gate writes `gate_open` and `level_db`. The caller sets
/// `speech_present` from the raw input before the stages run; the denoiser
/// learns noise only while it is false.
#[derive(Debug, Default, Clone, Copy)]
pub struct BlockContext {
    pub gate_open: bool,
    pub level_db: f32,
    pub speech_present: bool,
}

/// A processing stage operating in place on mono 48 kHz blocks.
pub trait Stage: Send {
    fn process(&mut self, block: &mut [f32], ctx: &mut BlockContext);
    fn latency_samples(&self) -> usize;
    fn reset(&mut self);
}
