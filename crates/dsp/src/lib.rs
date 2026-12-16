pub mod level;

pub use level::{db_to_lin, lin_to_db, rms};

pub const SAMPLE_RATE: u32 = 48_000;

/// Per-block state shared between stages.
///
/// The gate writes `gate_open` and `level_db`. The denoiser reads the
/// previous block's `gate_open` to decide when to learn noise.
pub struct BlockContext {
    pub gate_open: bool,
    pub level_db: f32,
}

/// A processing stage operating in place on mono 48 kHz blocks.
pub trait Stage: Send {
    fn process(&mut self, block: &mut [f32], ctx: &mut BlockContext);
    fn latency_samples(&self) -> usize;
    fn reset(&mut self);
}
