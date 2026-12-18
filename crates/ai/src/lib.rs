//! DeepFilterNet3 speech enhancement for the AI cleanup path.
//!
//! - [`Model`] wraps `df::tract::DfTract` (the embedded DFN3 model) and
//!   processes one 480-sample hop at a time.
//! - [`AiWorker`] runs a model on its own thread and hands out real-time
//!   queues ([`EnhancerSource::connect`]) for the audio callback; the model
//!   is loaded on the worker the first time a queue asks for it and kept for
//!   the worker's life.
//! - [`InlineEnhancer`] waits for the worker inside `push`, so output is
//!   ready as soon as a hop is complete: for offline processing and
//!   deterministic tests, never for an audio callback.

mod model;
mod worker;

pub use model::{Model, HOP, MODEL_LATENCY};
pub use worker::{AiWorker, InlineEnhancer, WorkerStats};

pub use anc_dsp::{Enhancer, EnhancerSource, EnhancerState};
