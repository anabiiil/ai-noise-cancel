//! Device model and enumeration on cpal's default host.

use cpal::traits::{DeviceTrait, HostTrait};
use serde::{Deserialize, Serialize};

/// Identifies a device across runs: `id` is cpal's `DeviceId` Display string
/// (the device name when cpal cannot provide an id).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceKey {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct DeviceInfo {
    pub key: DeviceKey,
    pub channels: u16,
    pub sample_rate: u32,
    pub is_virtual_mic: bool,
}

/// True for the supported virtual mics: macOS BlackHole, Windows VB-Cable
/// (`CABLE Input`). Case-insensitive.
pub fn is_virtual_mic_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("blackhole") || n.contains("cable input")
}

/// Builds a key from whatever cpal could tell us: a missing id falls back to
/// the name and vice versa; `None` when neither is known.
fn make_key(id: Option<String>, name: Option<String>) -> Option<DeviceKey> {
    match (id, name) {
        (Some(id), Some(name)) => Some(DeviceKey { id, name }),
        (Some(id), None) => Some(DeviceKey {
            name: id.clone(),
            id,
        }),
        (None, Some(name)) => Some(DeviceKey {
            id: name.clone(),
            name,
        }),
        (None, None) => None,
    }
}

fn key_of(device: &cpal::Device) -> Option<DeviceKey> {
    let id = device.id().ok().map(|id| id.to_string());
    let name = device.description().ok().map(|d| d.name().to_string());
    make_key(id, name)
}

fn info_of(device: &cpal::Device, input: bool) -> Option<DeviceInfo> {
    let key = key_of(device)?;
    let cfg = if input {
        device.default_input_config()
    } else {
        device.default_output_config()
    }
    .ok()?;
    Some(DeviceInfo {
        is_virtual_mic: is_virtual_mic_name(&key.name),
        key,
        channels: cfg.channels(),
        sample_rate: cfg.sample_rate(),
    })
}

/// Input devices on the default host. Devices whose queries fail are skipped;
/// an enumeration failure yields an empty list.
pub fn list_inputs() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    match host.input_devices() {
        Ok(devs) => devs.filter_map(|d| info_of(&d, true)).collect(),
        Err(_) => Vec::new(),
    }
}

/// Output devices on the default host; same failure handling as [`list_inputs`].
pub fn list_outputs() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    match host.output_devices() {
        Ok(devs) => devs.filter_map(|d| info_of(&d, false)).collect(),
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_mic_names() {
        assert!(is_virtual_mic_name("BlackHole 2ch"));
        assert!(is_virtual_mic_name("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_virtual_mic_name("blackhole 16ch"));
        assert!(is_virtual_mic_name("cable input"));
        assert!(!is_virtual_mic_name("MacBook Air Microphone"));
        assert!(!is_virtual_mic_name(
            "CABLE Output (VB-Audio Virtual Cable)"
        ));
    }

    #[test]
    fn key_uses_id_and_falls_back_to_name() {
        let k = make_key(Some("coreaudio:abc".into()), Some("Mic".into())).unwrap();
        assert_eq!((k.id.as_str(), k.name.as_str()), ("coreaudio:abc", "Mic"));
        let k = make_key(None, Some("Mic".into())).unwrap();
        assert_eq!((k.id.as_str(), k.name.as_str()), ("Mic", "Mic"));
        let k = make_key(Some("x".into()), None).unwrap();
        assert_eq!((k.id.as_str(), k.name.as_str()), ("x", "x"));
        assert!(make_key(None, None).is_none());
    }

    /// Needs real audio hardware; run with `--ignored`.
    #[test]
    #[ignore]
    fn smoke_lists_devices() {
        for d in list_inputs().iter().chain(list_outputs().iter()) {
            println!("{d:?}");
            assert!(d.channels > 0 && d.sample_rate > 0);
        }
    }
}
