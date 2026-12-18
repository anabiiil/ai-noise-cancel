use anc_dsp::{Calibration, Mode};
use anc_engine::DeviceKey;
use directories::ProjectDirs;
use serde::{Deserialize, Deserializer, Serialize};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_MAX_DISTANCE_CM: f32 = 30.0;
pub(crate) const MIN_MAX_DISTANCE_CM: f32 = 5.0;
pub(crate) const MAX_MAX_DISTANCE_CM: f32 = 150.0;
const DEFAULT_NOISE_STRENGTH: f32 = 0.4;
pub(crate) const MIN_GATE_RANGE_DB: f32 = -60.0;
pub(crate) const MAX_GATE_RANGE_DB: f32 = -20.0;
const MAX_BACKUP_SLOTS: u32 = 100;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub input: Option<DeviceKey>,
    pub output: Option<DeviceKey>,
    pub input_channel: Option<usize>,
    pub max_distance_cm: f32,
    pub noise_strength: f32,
    pub gate_range_db: Option<f32>,
    pub hotkey: String,
    pub last_active_mode: Mode,
    pub start_at_login: bool,
    pub first_run_done: bool,
    pub calibrations: Vec<StoredCalibration>,
    /// AI cleanup (DeepFilterNet) in Normal. Off in files without it; the
    /// file version is unchanged because `#[serde(default)]` fills it in.
    pub ai_cleanup: bool,
    /// Closing the window hides it to the tray instead of quitting. Off by
    /// default: the app is meant to run only while it is open.
    pub keep_running_in_background: bool,
    /// UI and tray language. Arabic in files without it.
    pub language: Language,
}

/// The UI language, stored as `"ar"` or `"en"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Ar,
    En,
}

impl Language {
    /// Strict parse for the `set_language` command: only `"ar"` and `"en"`.
    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "ar" => Some(Self::Ar),
            "en" => Some(Self::En),
            _ => None,
        }
    }
}

/// Lenient on load: an unknown or wrongly typed value means Arabic, so a
/// file from a newer version (or a hand edit) never makes the whole file
/// unreadable.
impl<'de> Deserialize<'de> for Language {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        Ok(v.as_str().and_then(Self::parse).unwrap_or_default())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredCalibration {
    pub device: DeviceKey,
    pub cal: Calibration,
    /// Input channel the calibration was made on; `None` = all channels
    /// averaged (also what older files without the field mean).
    #[serde(default)]
    pub input_channel: Option<usize>,
}

/// Serializes as `{"kind":"exact","calibration":{..}}`,
/// `{"kind":"name_only","calibration":{..}}` or `{"kind":"none"}`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", content = "calibration", rename_all = "snake_case")]
pub enum CalibrationMatch {
    Exact(Calibration),
    NameOnly(Calibration),
    None,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            input: None,
            output: None,
            input_channel: None,
            max_distance_cm: DEFAULT_MAX_DISTANCE_CM,
            noise_strength: DEFAULT_NOISE_STRENGTH,
            gate_range_db: None,
            hotkey: "CommandOrControl+Alt+N".to_string(),
            last_active_mode: Mode::Normal,
            start_at_login: false,
            first_run_done: false,
            calibrations: Vec::new(),
            ai_cleanup: false,
            keep_running_in_background: false,
            language: Language::Ar,
        }
    }
}

/// Picks the stored calibration for `device` and input `channel` (`None` =
/// all channels): an equal id wins; otherwise a calibration is used only
/// when exactly one stored entry has the same name. Only entries made on
/// the same channel count; another channel is another signal level.
pub fn match_calibration(
    s: &Settings,
    device: &DeviceKey,
    channel: Option<usize>,
) -> CalibrationMatch {
    let mut same_channel = s.calibrations.iter().filter(|c| c.input_channel == channel);
    if let Some(c) = same_channel.clone().find(|c| c.device.id == device.id) {
        return CalibrationMatch::Exact(c.cal);
    }
    if device.name.is_empty() {
        return CalibrationMatch::None;
    }
    let mut same_name = same_channel
        .by_ref()
        .filter(|c| c.device.name == device.name);
    match (same_name.next(), same_name.next()) {
        (Some(c), None) => CalibrationMatch::NameOnly(c.cal),
        _ => CalibrationMatch::None,
    }
}

/// Stores `cal` for `device` and `input_channel`, replacing any entry with
/// the same id and channel.
pub fn upsert_calibration(
    s: &mut Settings,
    device: DeviceKey,
    input_channel: Option<usize>,
    cal: Calibration,
) {
    let entry = StoredCalibration {
        device,
        cal,
        input_channel,
    };
    match s
        .calibrations
        .iter_mut()
        .find(|c| c.device.id == entry.device.id && c.input_channel == input_channel)
    {
        Some(existing) => *existing = entry,
        None => s.calibrations.push(entry),
    }
}

/// Clamps out-of-range values and drops unusable calibrations, so a
/// hand-edited or damaged file can never feed bad numbers to the engine.
fn sanitize(mut s: Settings) -> Settings {
    s.max_distance_cm = if s.max_distance_cm.is_finite() {
        s.max_distance_cm
            .clamp(MIN_MAX_DISTANCE_CM, MAX_MAX_DISTANCE_CM)
    } else {
        DEFAULT_MAX_DISTANCE_CM
    };
    s.noise_strength = if s.noise_strength.is_finite() {
        s.noise_strength.clamp(0.0, 1.0)
    } else {
        DEFAULT_NOISE_STRENGTH
    };
    s.gate_range_db = s
        .gate_range_db
        .filter(|db| db.is_finite() && (MIN_GATE_RANGE_DB..=MAX_GATE_RANGE_DB).contains(db));
    s.calibrations.retain(|c| {
        c.cal.level_db.is_finite()
            && c.cal.noise_floor_db.is_finite()
            && c.cal.distance_cm.is_finite()
            && c.cal.distance_cm > 0.0
    });
    s
}

fn unix_ts() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Result of [`load`]. `settings` is always usable. `save_allowed` is false
/// when a file exists at the path but could neither be read nor safely backed
/// up: the caller must then not call [`save`], or it would overwrite the
/// user's only copy.
#[derive(Clone, Debug)]
pub struct LoadOutcome {
    pub settings: Settings,
    pub save_allowed: bool,
}

/// Copies `bytes` to `<path>.bak-<ts>` (then `-1`, `-2`, ... when taken),
/// never overwriting an existing backup, then removes the original. Returns
/// true when a complete backup exists. A failure to remove the original after
/// the backup is written still counts as success: the data is safe.
fn back_up_corrupt_with_ts(path: &Path, bytes: &[u8], ts: u64) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return false;
    };
    for n in 0..MAX_BACKUP_SLOTS {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let backup = path.with_file_name(format!("{name}.bak-{ts}{suffix}"));
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        };
        if file.write_all(bytes).and_then(|_| file.sync_all()).is_err() {
            drop(file);
            let _ = std::fs::remove_file(&backup);
            return false;
        }
        let _ = std::fs::remove_file(path);
        return true;
    }
    false
}

/// Loads settings. Never panics. A missing file gives defaults. A corrupt file
/// is copied to `settings.json.bak-<unix-ts>` and removed, and defaults are
/// returned. If the file exists but cannot be read, or cannot be backed up,
/// defaults are returned with `save_allowed == false`.
pub fn load(path: &Path) -> LoadOutcome {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return LoadOutcome {
                settings: Settings::default(),
                save_allowed: true,
            };
        }
        Err(_) => {
            return LoadOutcome {
                settings: Settings::default(),
                save_allowed: false,
            }
        }
    };
    match serde_json::from_slice::<Settings>(&bytes) {
        Ok(s) => LoadOutcome {
            settings: sanitize(s),
            save_allowed: true,
        },
        Err(_) => {
            let backed_up = back_up_corrupt_with_ts(path, &bytes, unix_ts());
            LoadOutcome {
                settings: Settings::default(),
                save_allowed: backed_up,
            }
        }
    }
}

/// Writes a uniquely named temp file next to `path`, then renames it into place.
pub fn save(s: &Settings, path: &Path) -> io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(s).map_err(io::Error::other)?;
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(tmp_name);
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub fn settings_path() -> PathBuf {
    match ProjectDirs::from("", "", "ai-noise-cancel") {
        Some(dirs) => dirs.config_dir().join("settings.json"),
        None => PathBuf::from("settings.json"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: &str, name: &str) -> DeviceKey {
        DeviceKey {
            id: id.into(),
            name: name.into(),
        }
    }

    fn cal(level_db: f32) -> Calibration {
        Calibration {
            level_db,
            distance_cm: 15.0,
            noise_floor_db: -70.0,
        }
    }

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn defaults_match_spec() {
        let s = Settings::default();
        assert_eq!(s.version, 1);
        assert!(s.input.is_none() && s.output.is_none() && s.input_channel.is_none());
        assert_eq!(s.max_distance_cm, 30.0);
        assert_eq!(s.noise_strength, 0.4);
        assert_eq!(s.gate_range_db, None);
        assert_eq!(s.hotkey, "CommandOrControl+Alt+N");
        assert_eq!(s.last_active_mode, Mode::Normal);
        assert!(!s.start_at_login);
        assert!(!s.first_run_done);
        assert!(s.calibrations.is_empty());
        assert!(!s.ai_cleanup);
        assert!(!s.keep_running_in_background);
        assert_eq!(s.language, Language::Ar);
    }

    #[test]
    fn language_serializes_as_a_short_code() {
        assert_eq!(serde_json::to_value(Language::Ar).unwrap(), "ar");
        assert_eq!(serde_json::to_value(Language::En).unwrap(), "en");
        assert_eq!(Language::parse("en"), Some(Language::En));
        assert_eq!(Language::parse("ar"), Some(Language::Ar));
        assert_eq!(Language::parse("fr"), None);
        assert_eq!(Language::parse("EN"), None);
        assert_eq!(Language::parse(""), None);
    }

    #[test]
    fn language_loads_and_an_unknown_value_falls_back_to_arabic() {
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"version":1,"language":"en"}"#).unwrap();
        assert_eq!(load(&path).settings.language, Language::En);
        // Unknown or wrongly typed: Arabic, and the rest of the file is kept.
        for bad in [r#""fr""#, "3", "null", r#"{"x":1}"#, r#"["en"]"#] {
            std::fs::write(
                &path,
                format!(r#"{{"version":1,"max_distance_cm":50,"language":{bad}}}"#),
            )
            .unwrap();
            let outcome = load(&path);
            assert_eq!(outcome.settings.language, Language::Ar, "{bad}");
            assert_eq!(outcome.settings.max_distance_cm, 50.0, "{bad}");
            assert!(outcome.save_allowed);
            assert!(path.exists(), "{bad}: a loadable file must not be renamed");
        }
    }

    #[test]
    fn match_exact_by_id() {
        let mut s = Settings::default();
        upsert_calibration(&mut s, key("a", "Mic"), None, cal(-30.0));
        upsert_calibration(&mut s, key("b", "Other"), None, cal(-20.0));
        assert_eq!(
            match_calibration(&s, &key("a", "Mic"), None),
            CalibrationMatch::Exact(cal(-30.0))
        );
        // id equal wins even if the name changed
        assert_eq!(
            match_calibration(&s, &key("a", "Renamed"), None),
            CalibrationMatch::Exact(cal(-30.0))
        );
    }

    #[test]
    fn match_name_only_when_id_changed() {
        let mut s = Settings::default();
        upsert_calibration(&mut s, key("a", "Mic"), None, cal(-30.0));
        assert_eq!(
            match_calibration(&s, &key("z", "Mic"), None),
            CalibrationMatch::NameOnly(cal(-30.0))
        );
        assert_eq!(
            match_calibration(&s, &key("z", "Nope"), None),
            CalibrationMatch::None
        );
    }

    #[test]
    fn ambiguous_names_match_none() {
        let mut s = Settings::default();
        upsert_calibration(&mut s, key("a", "Mic"), None, cal(-30.0));
        upsert_calibration(&mut s, key("b", "Mic"), None, cal(-25.0));
        assert_eq!(
            match_calibration(&s, &key("z", "Mic"), None),
            CalibrationMatch::None
        );
        // an exact id match still resolves
        assert_eq!(
            match_calibration(&s, &key("b", "Mic"), None),
            CalibrationMatch::Exact(cal(-25.0))
        );
    }

    #[test]
    fn upsert_replaces_same_id() {
        let mut s = Settings::default();
        upsert_calibration(&mut s, key("a", "Mic"), None, cal(-30.0));
        upsert_calibration(&mut s, key("a", "Mic (new name)"), None, cal(-22.0));
        assert_eq!(s.calibrations.len(), 1);
        assert_eq!(s.calibrations[0].cal, cal(-22.0));
        assert_eq!(s.calibrations[0].device.name, "Mic (new name)");
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tmp();
        let path = dir.path().join("nested").join("settings.json");
        let mut s = Settings {
            input: Some(key("a", "Mic")),
            output: Some(key("o", "BlackHole 2ch")),
            input_channel: Some(1),
            max_distance_cm: 60.0,
            noise_strength: 0.7,
            gate_range_db: Some(-40.0),
            hotkey: "Ctrl+Shift+M".into(),
            last_active_mode: Mode::Off,
            start_at_login: true,
            first_run_done: true,
            ai_cleanup: true,
            keep_running_in_background: true,
            language: Language::En,
            ..Settings::default()
        };
        upsert_calibration(&mut s, key("a", "Mic"), None, cal(-30.0));
        save(&s, &path).unwrap();
        let back = load(&path).settings;
        assert!(back.ai_cleanup);
        assert!(back.keep_running_in_background);
        assert_eq!(back.language, Language::En);
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&s).unwrap()
        );
        // no temp file left behind
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["settings.json".to_string()]);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tmp();
        let s = load(&dir.path().join("settings.json")).settings;
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::to_value(Settings::default()).unwrap()
        );
    }

    #[test]
    fn corrupt_settings_file_falls_back_to_defaults() {
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{not json").unwrap();
        let outcome = load(&path);
        assert!(outcome.save_allowed);
        let s = outcome.settings;
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::to_value(Settings::default()).unwrap()
        );
        assert!(!path.exists());
        let baks: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("settings.json.bak-"))
            .collect();
        assert_eq!(baks.len(), 1);
        let content = std::fs::read_to_string(dir.path().join(&baks[0])).unwrap();
        assert_eq!(content, "{not json");
    }

    #[test]
    fn unknown_fields_and_missing_fields_tolerated() {
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"version":1,"max_distance_cm":50,"future":true}"#).unwrap();
        let s = load(&path).settings;
        assert_eq!(s.max_distance_cm, 50.0);
        let d = Settings::default();
        assert_eq!(s.noise_strength, d.noise_strength);
        assert_eq!(s.hotkey, d.hotkey);
        assert_eq!(s.last_active_mode, d.last_active_mode);
        assert!(s.calibrations.is_empty());
        assert!(
            !s.ai_cleanup,
            "files from before AI cleanup load with it off"
        );
        assert!(!s.keep_running_in_background, "older files quit on close");
        assert!(!s.start_at_login, "a file without it never starts at login");
        assert_eq!(s.language, Language::Ar, "older files keep Arabic");
        assert!(path.exists(), "a loadable file must not be renamed");
    }

    #[test]
    fn ai_cleanup_loads_and_a_wrong_type_is_corrupt() {
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"version":1,"ai_cleanup":true}"#).unwrap();
        let outcome = load(&path);
        assert!(outcome.settings.ai_cleanup);
        assert_eq!(outcome.settings.version, 1);
        // Like any other wrongly typed field: backed up, defaults used.
        std::fs::write(&path, r#"{"version":1,"ai_cleanup":"yes"}"#).unwrap();
        let outcome = load(&path);
        assert!(!outcome.settings.ai_cleanup);
        assert!(!path.exists());
    }

    #[test]
    fn invalid_values_are_sanitized_on_load() {
        let dir = tmp();
        let path = dir.path().join("settings.json");
        let write = |json: &str| std::fs::write(&path, json).unwrap();

        write(r#"{"max_distance_cm":1000,"noise_strength":5,"gate_range_db":-5}"#);
        let s = load(&path).settings;
        assert_eq!(s.max_distance_cm, 150.0);
        assert_eq!(s.noise_strength, 1.0);
        assert_eq!(s.gate_range_db, None);

        write(r#"{"max_distance_cm":0.5,"noise_strength":-2,"gate_range_db":-80}"#);
        let s = load(&path).settings;
        assert_eq!(s.max_distance_cm, 5.0);
        assert_eq!(s.noise_strength, 0.0);
        assert_eq!(s.gate_range_db, None);

        write(r#"{"max_distance_cm":80,"noise_strength":0.5,"gate_range_db":-35}"#);
        let s = load(&path).settings;
        assert_eq!(
            (s.max_distance_cm, s.noise_strength, s.gate_range_db),
            (80.0, 0.5, Some(-35.0))
        );

        // serde_json cannot parse NaN literals, so test the sanitizer directly
        let s = Settings {
            max_distance_cm: f32::NAN,
            noise_strength: f32::INFINITY,
            gate_range_db: Some(f32::NAN),
            calibrations: vec![
                StoredCalibration {
                    device: key("ok", "Ok"),
                    cal: cal(-30.0),
                    input_channel: None,
                },
                StoredCalibration {
                    device: key("nan", "Nan"),
                    cal: cal(f32::NAN),
                    input_channel: None,
                },
                StoredCalibration {
                    device: key("dist0", "D0"),
                    cal: Calibration {
                        level_db: -30.0,
                        distance_cm: 0.0,
                        noise_floor_db: -70.0,
                    },
                    input_channel: None,
                },
                StoredCalibration {
                    device: key("distneg", "Dn"),
                    cal: Calibration {
                        level_db: -30.0,
                        distance_cm: -5.0,
                        noise_floor_db: -70.0,
                    },
                    input_channel: None,
                },
                StoredCalibration {
                    device: key("floor", "F"),
                    cal: Calibration {
                        level_db: -30.0,
                        distance_cm: 15.0,
                        noise_floor_db: f32::NEG_INFINITY,
                    },
                    input_channel: None,
                },
            ],
            ..Settings::default()
        };
        let s = sanitize(s);
        assert_eq!(s.max_distance_cm, 30.0);
        assert_eq!(s.noise_strength, 0.4);
        assert_eq!(s.gate_range_db, None);
        assert_eq!(s.calibrations.len(), 1);
        assert_eq!(s.calibrations[0].device.id, "ok");

        // invalid calibrations are dropped when loading from a file too
        write(
            r#"{"calibrations":[
            {"device":{"id":"a","name":"A"},"cal":{"level_db":-30,"distance_cm":15,"noise_floor_db":-70}},
            {"device":{"id":"b","name":"B"},"cal":{"level_db":-30,"distance_cm":0,"noise_floor_db":-70}}]}"#,
        );
        let s = load(&path).settings;
        assert_eq!(s.calibrations.len(), 1);
        assert_eq!(s.calibrations[0].device.id, "a");
    }

    #[test]
    fn wrong_typed_json_is_treated_as_corrupt() {
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"max_distance_cm":"far"}"#).unwrap();
        let s = load(&path).settings;
        assert_eq!(s.max_distance_cm, 30.0);
        assert!(!path.exists());
    }

    #[test]
    fn calibration_match_serializes_with_kind_tag() {
        let json = |m: CalibrationMatch| serde_json::to_value(m).unwrap();
        assert_eq!(
            json(CalibrationMatch::Exact(cal(-30.0))),
            serde_json::json!({"kind": "exact", "calibration":
                {"level_db": -30.0, "distance_cm": 15.0, "noise_floor_db": -70.0}})
        );
        assert_eq!(
            json(CalibrationMatch::NameOnly(cal(-30.0)))["kind"],
            serde_json::json!("name_only")
        );
        assert_eq!(
            json(CalibrationMatch::None),
            serde_json::json!({"kind": "none"})
        );
    }

    #[test]
    fn empty_device_name_never_name_matches() {
        let mut s = Settings::default();
        upsert_calibration(&mut s, key("a", ""), None, cal(-30.0));
        assert_eq!(
            match_calibration(&s, &key("z", ""), None),
            CalibrationMatch::None
        );
    }

    #[test]
    fn calibration_is_keyed_with_the_input_channel() {
        let mut s = Settings::default();
        upsert_calibration(&mut s, key("a", "Mic"), Some(1), cal(-30.0));
        assert_eq!(
            match_calibration(&s, &key("a", "Mic"), Some(1)),
            CalibrationMatch::Exact(cal(-30.0))
        );
        // Another channel, or all channels, is a different signal.
        assert_eq!(
            match_calibration(&s, &key("a", "Mic"), Some(0)),
            CalibrationMatch::None
        );
        assert_eq!(
            match_calibration(&s, &key("a", "Mic"), None),
            CalibrationMatch::None
        );
        // Name-only matching needs the same channel too.
        assert_eq!(
            match_calibration(&s, &key("z", "Mic"), Some(1)),
            CalibrationMatch::NameOnly(cal(-30.0))
        );
        assert_eq!(
            match_calibration(&s, &key("z", "Mic"), None),
            CalibrationMatch::None
        );
        // Each channel keeps its own calibration.
        upsert_calibration(&mut s, key("a", "Mic"), None, cal(-20.0));
        assert_eq!(s.calibrations.len(), 2);
        assert_eq!(
            match_calibration(&s, &key("a", "Mic"), Some(1)),
            CalibrationMatch::Exact(cal(-30.0))
        );
        assert_eq!(
            match_calibration(&s, &key("a", "Mic"), None),
            CalibrationMatch::Exact(cal(-20.0))
        );
    }

    #[test]
    fn stored_calibration_without_channel_means_all_channels() {
        let json = r#"{"calibrations":[{"device":{"id":"a","name":"Mic"},
            "cal":{"level_db":-30.0,"distance_cm":15.0,"noise_floor_db":-70.0}}]}"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.calibrations[0].input_channel, None);
        assert_eq!(
            match_calibration(&s, &key("a", "Mic"), None),
            CalibrationMatch::Exact(cal(-30.0))
        );
    }

    fn list(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn existing_backup_is_not_clobbered() {
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(dir.path().join("settings.json.bak-100"), "old0").unwrap();
        std::fs::write(dir.path().join("settings.json.bak-100-1"), "old1").unwrap();
        std::fs::write(&path, "{broken").unwrap();
        assert!(back_up_corrupt_with_ts(&path, b"{broken", 100));
        let read = |n: &str| std::fs::read_to_string(dir.path().join(n)).unwrap();
        assert_eq!(read("settings.json.bak-100"), "old0");
        assert_eq!(read("settings.json.bak-100-1"), "old1");
        assert_eq!(read("settings.json.bak-100-2"), "{broken");
        assert!(!path.exists());
    }

    #[test]
    fn backup_gives_up_when_all_slots_taken() {
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{broken").unwrap();
        for n in 0..MAX_BACKUP_SLOTS {
            let suffix = if n == 0 {
                String::new()
            } else {
                format!("-{n}")
            };
            std::fs::write(dir.path().join(format!("settings.json.bak-5{suffix}")), "x").unwrap();
        }
        assert!(!back_up_corrupt_with_ts(&path, b"{broken", 5));
        assert!(
            path.exists(),
            "original must stay when no backup could be made"
        );
    }

    #[cfg(unix)]
    fn is_root_like(dir: &Path) -> bool {
        // permission tests are meaningless when the process ignores mode bits
        std::fs::write(dir.join("probe"), "").is_ok()
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_or_unbackupable_file_disallows_save() {
        use std::os::unix::fs::PermissionsExt;
        let set = |p: &Path, mode| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap()
        };

        // 1. file exists but cannot be read
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"max_distance_cm":50}"#).unwrap();
        set(&path, 0o000);
        if std::fs::read(&path).is_ok() {
            set(&path, 0o644);
            return; // running as root: mode bits are not enforced
        }
        let outcome = load(&path);
        assert!(!outcome.save_allowed);
        assert_eq!(outcome.settings.max_distance_cm, 30.0);
        set(&path, 0o644);
        assert!(path.exists());

        // 2. corrupt file in a read-only directory: backup cannot be created
        let dir = tmp();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{not json").unwrap();
        set(dir.path(), 0o555);
        let skip = is_root_like(dir.path());
        let outcome = load(&path);
        set(dir.path(), 0o755);
        if skip {
            return;
        }
        assert!(!outcome.save_allowed);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
        assert_eq!(list(dir.path()), vec!["settings.json".to_string()]);
    }
}
