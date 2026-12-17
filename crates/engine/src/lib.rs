//! Device-facing engine pieces: device model, channel helpers, clock-drift
//! controller, overrun watchdog, the atomic state shared with the audio
//! threads, and the live [`Engine`].

pub mod channels;
pub mod devices;
pub mod drift;
mod engine;
pub mod shared;
pub mod watchdog;

pub use channels::{downmix, upmix};
pub use devices::{
    is_virtual_mic_name, list_inputs, list_outputs, resolve_key, DeviceInfo, DeviceKey, KeyMatch,
};
pub use drift::DriftController;
pub use engine::{Engine, EngineConfig, StreamInfo};
pub use shared::{EngineStatus, ParamsSnapshot, SharedMeter, SharedParams};
pub use watchdog::OverrunWatch;
