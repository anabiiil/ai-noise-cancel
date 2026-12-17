//! Device-facing engine pieces: device model, channel helpers, clock-drift
//! controller, overrun watchdog and the atomic state shared with the audio
//! threads.

pub mod channels;
pub mod devices;
pub mod drift;
pub mod shared;
pub mod watchdog;

pub use channels::{downmix, upmix};
pub use devices::{is_virtual_mic_name, list_inputs, list_outputs, DeviceInfo, DeviceKey};
pub use drift::DriftController;
pub use shared::{EngineStatus, ParamsSnapshot, SharedMeter, SharedParams};
pub use watchdog::OverrunWatch;
