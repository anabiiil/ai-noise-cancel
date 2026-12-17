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
    /// True for the system default device of its kind (input or output).
    pub is_default: bool,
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

pub(crate) fn key_of(device: &cpal::Device) -> Option<DeviceKey> {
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
        is_default: false,
        key,
        channels: cfg.channels(),
        sample_rate: cfg.sample_rate(),
    })
}

/// Sets `is_default` on the entry whose key equals `default`, if any.
fn mark_default(list: &mut [DeviceInfo], default: Option<&DeviceKey>) {
    for d in list.iter_mut() {
        d.is_default = default == Some(&d.key);
    }
}

/// Input devices on the default host. Devices whose queries fail are skipped;
/// an enumeration failure yields an empty list.
pub fn list_inputs() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let mut list: Vec<DeviceInfo> = match host.input_devices() {
        Ok(devs) => devs.filter_map(|d| info_of(&d, true)).collect(),
        Err(_) => Vec::new(),
    };
    let default = host.default_input_device().and_then(|d| key_of(&d));
    mark_default(&mut list, default.as_ref());
    list
}

/// Output devices on the default host; same failure handling as [`list_inputs`].
pub fn list_outputs() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let mut list: Vec<DeviceInfo> = match host.output_devices() {
        Ok(devs) => devs.filter_map(|d| info_of(&d, false)).collect(),
        Err(_) => Vec::new(),
    };
    let default = host.default_output_device().and_then(|d| key_of(&d));
    mark_default(&mut list, default.as_ref());
    list
}

/// How a saved [`DeviceKey`] matches the devices listed now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyMatch {
    /// The device at this index has the same id.
    Exact(usize),
    /// No id matches, but exactly one device has the same (non-empty) name:
    /// most likely the same device with a new id, e.g. another USB port.
    Renamed(usize),
    /// No id matches and no name, or two or more devices share the name.
    Missing,
}

/// The one rule for finding a saved device in a list: id first, then the
/// name only when exactly one device has it.
pub fn resolve_key(key: &DeviceKey, list: &[DeviceKey]) -> KeyMatch {
    if let Some(i) = list.iter().position(|d| d.id == key.id) {
        return KeyMatch::Exact(i);
    }
    if key.name.is_empty() {
        return KeyMatch::Missing;
    }
    let mut same = list.iter().enumerate().filter(|(_, d)| d.name == key.name);
    match (same.next(), same.next()) {
        (Some((i, _)), None) => KeyMatch::Renamed(i),
        _ => KeyMatch::Missing,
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

    fn info(id: &str) -> DeviceInfo {
        DeviceInfo {
            key: DeviceKey {
                id: id.into(),
                name: id.into(),
            },
            channels: 1,
            sample_rate: 48_000,
            is_virtual_mic: false,
            is_default: true, // must be overwritten
        }
    }

    #[test]
    fn mark_default_flags_only_the_matching_device() {
        let mut list = vec![info("a"), info("b"), info("c")];
        let b = list[1].key.clone();
        mark_default(&mut list, Some(&b));
        let flags: Vec<bool> = list.iter().map(|d| d.is_default).collect();
        assert_eq!(flags, [false, true, false]);
        mark_default(&mut list, None);
        assert!(list.iter().all(|d| !d.is_default));
    }

    fn k(id: &str, name: &str) -> DeviceKey {
        DeviceKey {
            id: id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn resolve_key_prefers_id_then_a_unique_name() {
        let list = [
            k("1", "Mic"),
            k("2", "USB Mic"),
            k("3", "Twin"),
            k("4", "Twin"),
        ];
        // Same id: exact, even when the name changed.
        assert_eq!(resolve_key(&k("2", "Old name"), &list), KeyMatch::Exact(1));
        // Id gone, one device with the name: renamed to that device.
        assert_eq!(resolve_key(&k("9", "USB Mic"), &list), KeyMatch::Renamed(1));
        // Id gone, two devices with the name: ambiguous, not present.
        assert_eq!(resolve_key(&k("9", "Twin"), &list), KeyMatch::Missing);
        // Neither id nor name.
        assert_eq!(resolve_key(&k("9", "Gone"), &list), KeyMatch::Missing);
        // An empty name never matches by name.
        assert_eq!(resolve_key(&k("9", ""), &[k("5", "")]), KeyMatch::Missing);
        assert_eq!(resolve_key(&k("1", "Mic"), &[]), KeyMatch::Missing);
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
