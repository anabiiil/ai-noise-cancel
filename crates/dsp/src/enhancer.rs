//! Interface to a speech enhancer that runs outside the audio callback.
//!
//! The model itself (DeepFilterNet, in `anc-ai`) allocates and can take a
//! few milliseconds per hop, so it runs on a worker thread. The audio
//! callback only sees an [`Enhancer`]: it pushes raw 48 kHz samples and
//! pulls enhanced ones, both without blocking or allocating. The stream is
//! 1:1 and in order: enhanced sample `k` is raw sample `k` delayed by
//! [`Enhancer::latency_samples`], once the worker has processed the hop
//! that contains it.

/// Where the model is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnhancerState {
    /// Not asked for yet.
    Idle,
    /// Being loaded on the worker.
    Loading,
    /// Loaded; pushed samples are processed.
    Ready,
    /// Could not load, or failed while running. Final for this enhancer.
    Failed,
}

/// Real-time side of an enhancer. Every method must be lock-free and
/// allocation-free: it is called from the audio callback.
pub trait Enhancer: Send {
    /// Samples per model hop; output appears a hop at a time.
    fn hop(&self) -> usize;
    /// Delay from a raw sample to its enhanced copy, in samples.
    fn latency_samples(&self) -> usize;
    /// Asks for the model; the first call starts loading it.
    fn request(&mut self);
    fn state(&self) -> EnhancerState;
    /// Attenuation limit in dB; 100 or more is unlimited.
    fn set_atten_lim_db(&mut self, db: f32);
    /// Queues raw samples; returns how many were taken (a prefix).
    fn push(&mut self, raw: &[f32]) -> usize;
    /// Enhanced samples ready to pop.
    fn available(&self) -> usize;
    /// Pops up to `out.len()` enhanced samples; returns how many.
    fn pop(&mut self, out: &mut [f32]) -> usize;
    /// Drops up to `n` enhanced samples; returns how many.
    fn skip(&mut self, n: usize) -> usize;
}

/// Makes [`Enhancer`]s that share one model, so a rebuilt audio stream
/// gets a fresh queue without reloading it. Called off the audio thread.
pub trait EnhancerSource: Send + Sync {
    /// A new queue to the shared model. Earlier queues stop being served.
    fn connect(&self) -> Box<dyn Enhancer>;
    fn state(&self) -> EnhancerState;
}
