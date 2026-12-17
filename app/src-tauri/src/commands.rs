//! App state and the Tauri commands the UI calls.
//!
//! All state lives in one [`AppInner`] behind a mutex. Rules that keep the
//! app responsive and deadlock-free:
//! - commands are `async` and do their work in `spawn_blocking`, so nothing
//!   blocks the main (UI/event-loop) thread;
//! - the lock is never held during a capture, nor across a call that waits
//!   for the main thread (tray setters, hotkey registration): take a
//!   snapshot, drop the lock, then call [`notify`].
//!
//! Errors are short snake_case codes the UI maps to messages.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use anc_dsp::{measure_noise_floor_db, measure_speech_level_db, Calibration, MeterSnapshot, Mode};
use anc_engine::{
    list_inputs, list_outputs, DeviceInfo, DeviceKey, Engine, EngineConfig, EngineStatus,
    SharedParams,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_autostart::ManagerExt;

use crate::settings::{
    self, match_calibration, upsert_calibration, CalibrationMatch, Settings, MAX_GATE_RANGE_DB,
    MAX_MAX_DISTANCE_CM, MIN_GATE_RANGE_DB, MIN_MAX_DISTANCE_CM,
};
use crate::{hotkey, tray};

/// Emitted whenever the mode, the engine status or the calibration changes.
pub const STATE_CHANGED: &str = "state-changed";

const SILENCE_SECONDS: f32 = 2.0;
const SPEECH_SECONDS: f32 = 3.0;
/// Speech must also reach this absolute level: the relative check alone
/// lets hiss pass when the noise floor reads very low (e.g. -120 dB).
const MIN_SPEECH_LEVEL_DB: f32 = -70.0;

/// Meter shown while no engine runs (same floor as the engine's own idle meter).
const SILENT_METER: MeterSnapshot = MeterSnapshot {
    level_db: -120.0,
    threshold_db: -120.0,
    gate_open: false,
    distance_cm: None,
};

/// Everything the commands, tray, hotkey and status watcher share.
pub struct AppInner {
    pub settings: Settings,
    /// False when the settings file could not be read or backed up; saving
    /// would then overwrite the user's only copy, so saves are skipped.
    pub save_allowed: bool,
    pub settings_path: PathBuf,
    /// `Arc` so a capture can run without holding the lock.
    pub engine: Option<Arc<Engine>>,
    pub params: Arc<SharedParams>,
    /// Noise floor from `calibrate_silence`, waiting for `calibrate_speech`.
    pub pending_floor_db: Option<f32>,
    /// True while a calibration capture or an engine (re)start runs; each
    /// refuses to begin while the other is in progress. Cleared by
    /// [`BusyGuard`].
    pub busy: bool,
    pub hotkey_active: bool,
}

/// Tauri managed state.
pub struct AppShared(Mutex<AppInner>);

impl AppShared {
    pub fn new(inner: AppInner) -> Self {
        Self(Mutex::new(inner))
    }

    pub fn lock(&self) -> MutexGuard<'_, AppInner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// What the tray and the `state-changed` event show.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StateSnapshot {
    pub mode: Mode,
    pub status: EngineStatus,
    pub calibrated: bool,
    /// Normal can be switched on now: calibrated and an engine is running.
    pub normal_available: bool,
}

/// Clears [`AppInner::busy`] when dropped, also during a panic. Create it
/// after the statement that set `busy` and before any later lock guard in
/// the same scope, so it drops after that guard (no self-deadlock).
struct BusyGuard<'a>(&'a AppHandle);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        shared(self.0).lock().busy = false;
    }
}

impl AppInner {
    pub fn new(settings: Settings, save_allowed: bool, settings_path: PathBuf) -> Self {
        let inner = Self {
            settings,
            save_allowed,
            settings_path,
            engine: None,
            params: Arc::new(SharedParams::new()),
            pending_floor_db: None,
            busy: false,
            hotkey_active: false,
        };
        inner.push_params();
        inner
    }

    /// The single save path. A no-op when saving is not allowed.
    pub fn save(&self) -> Result<(), String> {
        if !self.save_allowed {
            return Ok(());
        }
        settings::save(&self.settings, &self.settings_path).map_err(|e| {
            eprintln!("cannot save settings: {e}");
            "save_failed".to_string()
        })
    }

    pub fn calibration_match(&self) -> CalibrationMatch {
        match &self.settings.input {
            Some(key) => match_calibration(&self.settings, key),
            None => CalibrationMatch::None,
        }
    }

    /// The calibration actually applied: an exact match only. A name-only
    /// match counts once the user accepts it (it is then stored as exact).
    pub fn applied_calibration(&self) -> Option<Calibration> {
        match self.calibration_match() {
            CalibrationMatch::Exact(cal) => Some(cal),
            _ => None,
        }
    }

    pub fn calibrated(&self) -> bool {
        self.applied_calibration().is_some()
    }

    /// Writes the settings and the applied calibration to the engine in one
    /// seqlock write.
    pub fn push_params(&self) {
        let s = &self.settings;
        self.params.set_all(
            s.max_distance_cm,
            s.noise_strength,
            s.gate_range_db,
            self.applied_calibration(),
        );
    }

    pub fn status(&self) -> EngineStatus {
        self.engine
            .as_ref()
            .map_or(EngineStatus::Stopped, |e| e.status())
    }

    /// True when an engine exists and has started (any status but Stopped).
    pub fn engine_ready(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|e| e.status() != EngineStatus::Stopped)
    }

    pub fn snapshot(&self) -> StateSnapshot {
        let calibrated = self.calibrated();
        StateSnapshot {
            mode: self.params.mode(),
            status: self.status(),
            calibrated,
            normal_available: calibrated && self.engine_ready(),
        }
    }

    pub fn set_mode(&mut self, mode: Mode) -> Result<(), String> {
        let ready = self.engine_ready();
        self.set_mode_with(mode, ready)
    }

    /// Off ↔ last active mode. Stays Off when Normal is not available.
    pub fn toggle(&mut self) -> Result<(), String> {
        let ready = self.engine_ready();
        self.toggle_with(ready)
    }

    fn toggle_with(&mut self, engine_ready: bool) -> Result<(), String> {
        let next = next_mode(
            self.params.mode(),
            self.settings.last_active_mode,
            self.calibrated() && engine_ready,
        );
        self.set_mode_with(next, engine_ready)
    }

    /// Normal needs a calibration and a running engine, and ends any
    /// auto-bypass (the engine's latch would otherwise keep the audio
    /// bypassed). Switching to Normal remembers it as the last active mode;
    /// a failed save is returned after the mode is applied.
    fn set_mode_with(&mut self, mode: Mode, engine_ready: bool) -> Result<(), String> {
        match mode {
            Mode::Off => self.params.set_mode(Mode::Off),
            Mode::Normal => {
                if !self.calibrated() {
                    return Err("needs_calibration".into());
                }
                if !engine_ready {
                    return Err("no_engine".into());
                }
                // Unconditional: during a device loss the status shows
                // DeviceLost while the latch is still set.
                if let Some(engine) = &self.engine {
                    engine.clear_auto_bypass();
                }
                self.params.set_mode(Mode::Normal);
                if self.settings.last_active_mode != Mode::Normal {
                    self.settings.last_active_mode = Mode::Normal;
                    self.save()?;
                }
            }
        }
        Ok(())
    }

    fn engine_config(&self) -> Option<EngineConfig> {
        Some(EngineConfig {
            input: self.settings.input.clone()?,
            output: self.settings.output.clone()?,
            input_channel: self.settings.input_channel,
        })
    }

    /// Checks the engine can capture and sets `busy`; the caller then
    /// holds a [`BusyGuard`] for the capture.
    fn begin_capture(&mut self) -> Result<Arc<Engine>, String> {
        if self.busy {
            return Err("busy".into());
        }
        let engine = self.engine.clone().ok_or("no_engine")?;
        if matches!(engine.status(), EngineStatus::DeviceLost { .. }) {
            return Err("device_lost".into());
        }
        self.busy = true;
        Ok(engine)
    }

    /// Ends a capture started by [`begin_capture`](Self::begin_capture).
    fn end_capture(
        &mut self,
        engine: &Arc<Engine>,
        samples: anyhow::Result<Vec<f32>>,
    ) -> Result<Vec<f32>, String> {
        let samples = samples.map_err(|e| {
            eprintln!("calibration capture failed: {e:#}");
            "capture_failed".to_string()
        })?;
        match &self.engine {
            Some(current) if Arc::ptr_eq(current, engine) => Ok(samples),
            _ => Err("device_changed".into()),
        }
    }
}

/// Mode after a bypass toggle: Normal goes Off; Off goes back to the last
/// active mode, but only when the input has a calibration.
pub fn next_mode(current: Mode, last_active: Mode, calibrated: bool) -> Mode {
    match current {
        Mode::Normal => Mode::Off,
        Mode::Off if calibrated => last_active,
        Mode::Off => Mode::Off,
    }
}

fn shared(app: &AppHandle) -> tauri::State<'_, AppShared> {
    app.state::<AppShared>()
}

pub fn snapshot(app: &AppHandle) -> StateSnapshot {
    shared(app).lock().snapshot()
}

/// Serializes [`notify`] so the last tray update and event always reflect
/// the latest state. Never taken on the main thread (tray and hotkey
/// handlers notify from `spawn_blocking`), so waiting on it cannot block
/// the main-thread work a refresh waits for.
static NOTIFY: Mutex<()> = Mutex::new(());

/// Refreshes the tray and emits `state-changed`. Call without the state
/// lock held, and never from the main thread.
pub fn notify(app: &AppHandle) {
    let _serial = NOTIFY.lock().unwrap_or_else(|e| e.into_inner());
    let snap = snapshot(app);
    tray::refresh(app, &snap);
    if let Err(e) = app.emit(STATE_CHANGED, &snap) {
        eprintln!("cannot emit {STATE_CHANGED}: {e}");
    }
}

/// The one path for every mode change: UI, tray and hotkey. Always
/// notifies, so a refused tray click still gets its check marks reset.
pub fn apply_mode(app: &AppHandle, mode: Mode) -> Result<(), String> {
    let result = shared(app).lock().set_mode(mode);
    notify(app);
    result
}

/// Off ↔ last active mode, via [`next_mode`] and [`apply_mode`]'s rules.
pub fn toggle_bypass_action(app: &AppHandle) -> Result<(), String> {
    let result = shared(app).lock().toggle();
    notify(app);
    result
}

/// Startup: start the engine in Off when the saved devices are present,
/// then restore the last active mode if the input has an exact calibration.
pub fn startup(app: &AppHandle) {
    let (inputs, outputs) = (list_inputs(), list_outputs());
    let present = |list: &[DeviceInfo], key: &Option<DeviceKey>| {
        key.as_ref().is_some_and(|k| {
            list.iter()
                .any(|d| d.key.id == k.id || d.key.name == k.name)
        })
    };
    let devices_present = {
        let state = shared(app);
        let inner = state.lock();
        present(&inputs, &inner.settings.input) && present(&outputs, &inner.settings.output)
    };
    if devices_present && restart_engine(app, |_| Ok(())).is_ok() {
        let state = shared(app);
        let mut inner = state.lock();
        if inner.calibrated() && inner.settings.last_active_mode == Mode::Normal {
            if let Err(e) = inner.set_mode(Mode::Normal) {
                eprintln!("cannot restore Normal at startup: {e}");
            }
        }
    }
    // Also when no engine starts: the tray's Normal item must be refreshed.
    notify(app);
}

/// Replaces the engine in Off. Devices are closed and opened without the
/// state lock; `busy` keeps captures and other restarts out meanwhile.
/// `prepare` runs under the lock first (e.g. to store new devices); an Err
/// from it aborts before anything is stopped.
fn restart_engine(
    app: &AppHandle,
    prepare: impl FnOnce(&mut AppInner) -> Result<(), String>,
) -> Result<(), String> {
    let (old, cfg, params) = {
        let state = shared(app);
        let mut inner = state.lock();
        if inner.busy {
            return Err("busy".into());
        }
        prepare(&mut inner)?;
        inner.busy = true;
        inner.params.set_mode(Mode::Off);
        (
            inner.engine.take(),
            inner.engine_config(),
            inner.params.clone(),
        )
    };
    let _busy = BusyGuard(app);
    // Joins the old supervisor. `busy` excluded captures, so this is the
    // only reference.
    drop(old);
    let cfg = cfg.ok_or("no_devices")?;
    let engine = Engine::start(cfg, params).map_err(|e| {
        eprintln!("cannot start the audio engine: {e:#}");
        "engine_start_failed".to_string()
    })?;
    shared(app).lock().engine = Some(Arc::new(engine));
    Ok(())
}

/// Emits `state-changed` and refreshes the tray when the engine status or
/// the mode changes on its own (auto-bypass, device loss and recovery).
pub fn spawn_status_watcher(app: AppHandle) {
    let spawned = std::thread::Builder::new()
        .name("anc-status".into())
        .spawn(move || {
            let mut last = snapshot(&app);
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let now = snapshot(&app);
                if now != last {
                    last = now;
                    notify(&app);
                }
            }
        });
    if let Err(e) = spawned {
        eprintln!("cannot start the status watcher: {e}");
    }
}

/// Stops the engine cleanly before the process exits.
pub fn shutdown(app: &AppHandle) {
    let engine = {
        let state = shared(app);
        let mut inner = state.lock();
        inner.params.set_mode(Mode::Off);
        inner.engine.take()
    };
    drop(engine);
}

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|_| "internal".to_string())?
}

/// Applies `f` to the settings under the lock, saves and pushes params.
fn update_settings(app: &AppHandle, f: impl FnOnce(&mut Settings)) -> Result<(), String> {
    let state = shared(app);
    let mut inner = state.lock();
    f(&mut inner.settings);
    inner.push_params();
    inner.save()
}

fn finite(v: f32) -> Result<f32, String> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err("invalid_value".into())
    }
}

// ---------------------------------------------------------------------------
// Commands

#[derive(Serialize)]
pub struct AppState {
    pub settings: Settings,
    pub inputs: Vec<DeviceInfo>,
    pub outputs: Vec<DeviceInfo>,
    pub has_virtual_mic: bool,
    pub mode: Mode,
    pub status: EngineStatus,
    pub calibration: CalibrationMatch,
    pub latency_ms: f32,
    /// True when the settings file could not be read or backed up: changes
    /// work but are not saved.
    pub settings_save_blocked: bool,
    /// False when the saved hotkey could not be registered.
    pub hotkey_active: bool,
}

/// `MeterSnapshot` with `Serialize`.
#[derive(Serialize)]
pub struct Meter {
    pub level_db: f32,
    pub threshold_db: f32,
    pub gate_open: bool,
    pub distance_cm: Option<f32>,
}

#[tauri::command]
pub async fn get_state(app: AppHandle) -> Result<AppState, String> {
    run_blocking(move || {
        let (inputs, outputs) = (list_inputs(), list_outputs());
        let state = shared(&app);
        let inner = state.lock();
        Ok(AppState {
            settings: inner.settings.clone(),
            has_virtual_mic: outputs.iter().any(|d| d.is_virtual_mic),
            inputs,
            outputs,
            mode: inner.params.mode(),
            status: inner.status(),
            calibration: inner.calibration_match(),
            latency_ms: inner.engine.as_ref().map_or(0.0, |e| e.latency_ms()),
            settings_save_blocked: !inner.save_allowed,
            hotkey_active: inner.hotkey_active,
        })
    })
    .await
}

#[tauri::command]
pub async fn get_meter(app: AppHandle) -> Result<Meter, String> {
    run_blocking(move || {
        let m = shared(&app)
            .lock()
            .engine
            .as_ref()
            .map(|e| e.meter())
            .unwrap_or(SILENT_METER);
        Ok(Meter {
            level_db: m.level_db,
            threshold_db: m.threshold_db,
            gate_open: m.gate_open,
            distance_cm: m.distance_cm,
        })
    })
    .await
}

#[tauri::command]
pub async fn set_devices(
    app: AppHandle,
    input: DeviceKey,
    output: DeviceKey,
    input_channel: Option<usize>,
) -> Result<(), String> {
    run_blocking(move || {
        let mut saved = Ok(());
        let result = restart_engine(&app, |inner| {
            inner.pending_floor_db = None;
            inner.settings.input = Some(input);
            inner.settings.output = Some(output);
            inner.settings.input_channel = input_channel;
            inner.push_params();
            saved = inner.save();
            Ok(())
        });
        notify(&app);
        result.and(saved)
    })
    .await
}

#[tauri::command]
pub async fn set_mode(app: AppHandle, mode: Mode) -> Result<(), String> {
    run_blocking(move || apply_mode(&app, mode)).await
}

#[tauri::command]
pub async fn toggle_bypass(app: AppHandle) -> Result<(), String> {
    run_blocking(move || toggle_bypass_action(&app)).await
}

#[tauri::command]
pub async fn set_max_distance(app: AppHandle, cm: f32) -> Result<(), String> {
    let cm = finite(cm)?.clamp(MIN_MAX_DISTANCE_CM, MAX_MAX_DISTANCE_CM);
    run_blocking(move || update_settings(&app, |s| s.max_distance_cm = cm)).await
}

#[tauri::command]
pub async fn set_noise_strength(app: AppHandle, s: f32) -> Result<(), String> {
    let v = finite(s)?.clamp(0.0, 1.0);
    run_blocking(move || update_settings(&app, |s| s.noise_strength = v)).await
}

/// `None` means full mute.
#[tauri::command]
pub async fn set_gate_range(app: AppHandle, db: Option<f32>) -> Result<(), String> {
    let db = match db {
        Some(v) => Some(finite(v)?.clamp(MIN_GATE_RANGE_DB, MAX_GATE_RANGE_DB)),
        None => None,
    };
    run_blocking(move || update_settings(&app, |s| s.gate_range_db = db)).await
}

/// Captures 2 s of silence and returns the noise floor in dB. The floor is
/// kept for the following `calibrate_speech`.
#[tauri::command]
pub async fn calibrate_silence(app: AppHandle) -> Result<f32, String> {
    run_blocking(move || {
        let engine = shared(&app).lock().begin_capture()?;
        let _busy = BusyGuard(&app);
        let captured = engine.capture(SILENCE_SECONDS);
        let state = shared(&app);
        let mut inner = state.lock();
        let samples = inner.end_capture(&engine, captured)?;
        let floor = measure_noise_floor_db(&samples);
        inner.pending_floor_db = Some(floor);
        Ok(floor)
    })
    .await
}

/// Captures 3 s of speech at `distance_cm`, stores the calibration for the
/// current input and applies it.
#[tauri::command]
pub async fn calibrate_speech(app: AppHandle, distance_cm: f32) -> Result<Calibration, String> {
    let distance_cm = finite(distance_cm)?;
    if distance_cm <= 0.0 {
        return Err("invalid_value".into());
    }
    let result = run_blocking({
        let app = app.clone();
        move || {
            let (engine, floor) = {
                let state = shared(&app);
                let mut inner = state.lock();
                let floor = inner.pending_floor_db.ok_or("needs_silence")?;
                (inner.begin_capture()?, floor)
            };
            let _busy = BusyGuard(&app);
            let captured = engine.capture(SPEECH_SECONDS);
            let state = shared(&app);
            let mut inner = state.lock();
            let samples = inner.end_capture(&engine, captured)?;
            let level_db = measure_speech_level_db(&samples, floor)
                .map_err(|_| "not_enough_speech".to_string())?;
            if level_db < MIN_SPEECH_LEVEL_DB {
                return Err("not_enough_speech".into());
            }
            let cal = Calibration {
                level_db,
                distance_cm,
                noise_floor_db: floor,
            };
            let input = inner.settings.input.clone().ok_or("no_engine")?;
            upsert_calibration(&mut inner.settings, input, cal);
            inner.pending_floor_db = None;
            inner.push_params();
            inner.save()?;
            Ok(cal)
        }
    })
    .await;
    notify(&app);
    result
}

/// Keeps a name-only calibration match: stores it under the current
/// input's key and applies it.
#[tauri::command]
pub async fn accept_name_only_calibration(app: AppHandle) -> Result<(), String> {
    run_blocking(move || {
        let result = {
            let state = shared(&app);
            let mut inner = state.lock();
            match (inner.calibration_match(), inner.settings.input.clone()) {
                (CalibrationMatch::NameOnly(cal), Some(input)) => {
                    upsert_calibration(&mut inner.settings, input, cal);
                    inner.push_params();
                    inner.save()
                }
                _ => Err("no_name_only_match".into()),
            }
        };
        notify(&app);
        result
    })
    .await
}

#[tauri::command]
pub async fn clear_auto_bypass(app: AppHandle) -> Result<(), String> {
    run_blocking(move || {
        if let Some(engine) = &shared(&app).lock().engine {
            engine.clear_auto_bypass();
        }
        notify(&app);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn set_hotkey(app: AppHandle, accel: String) -> Result<(), String> {
    run_blocking(move || hotkey::set(&app, accel)).await
}

#[tauri::command]
pub async fn set_start_at_login(app: AppHandle, on: bool) -> Result<(), String> {
    run_blocking(move || {
        let autolaunch = app.autolaunch();
        if on {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        }
        .map_err(|e| {
            eprintln!("cannot change start at login: {e}");
            "autostart_failed".to_string()
        })?;
        update_settings(&app, |s| s.start_at_login = on)
    })
    .await
}

#[tauri::command]
pub async fn ack_first_run(app: AppHandle) -> Result<(), String> {
    run_blocking(move || update_settings(&app, |s| s.first_run_done = true)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_bypass_flips_between_off_and_last_active() {
        assert_eq!(next_mode(Mode::Normal, Mode::Normal, true), Mode::Off);
        assert_eq!(next_mode(Mode::Normal, Mode::Normal, false), Mode::Off);
        assert_eq!(next_mode(Mode::Off, Mode::Normal, true), Mode::Normal);
        assert_eq!(next_mode(Mode::Off, Mode::Normal, false), Mode::Off);
    }

    fn key(id: &str, name: &str) -> DeviceKey {
        DeviceKey {
            id: id.into(),
            name: name.into(),
        }
    }

    fn cal() -> Calibration {
        Calibration {
            level_db: -25.0,
            distance_cm: 15.0,
            noise_floor_db: -70.0,
        }
    }

    fn inner(settings: Settings) -> AppInner {
        AppInner::new(settings, false, PathBuf::from("unused.json"))
    }

    #[test]
    fn normal_is_refused_without_an_exact_calibration() {
        let mut s = Settings {
            input: Some(key("new-id", "Mic")),
            ..Settings::default()
        };
        // name-only match: not applied until accepted
        upsert_calibration(&mut s, key("old-id", "Mic"), cal());
        let mut app = inner(s);
        assert!(!app.calibrated());
        assert_eq!(app.params.snapshot().unwrap().calibration, None);
        assert_eq!(app.set_mode(Mode::Normal), Err("needs_calibration".into()));
        assert_eq!(app.params.mode(), Mode::Off);
    }

    #[test]
    fn exact_calibration_is_pushed_and_allows_normal() {
        let mut s = Settings {
            input: Some(key("id", "Mic")),
            last_active_mode: Mode::Off,
            ..Settings::default()
        };
        upsert_calibration(&mut s, key("id", "Mic"), cal());
        let mut app = inner(s);
        assert_eq!(app.params.snapshot().unwrap().calibration, Some(cal()));
        assert_eq!(app.set_mode_with(Mode::Normal, true), Ok(()));
        assert_eq!(app.params.mode(), Mode::Normal);
        assert_eq!(app.settings.last_active_mode, Mode::Normal);
        assert_eq!(app.set_mode_with(Mode::Off, true), Ok(()));
        assert_eq!(app.params.mode(), Mode::Off);
        assert_eq!(app.settings.last_active_mode, Mode::Normal);
    }

    #[test]
    fn capture_needs_a_running_engine() {
        let mut app = inner(Settings::default());
        assert_eq!(app.begin_capture().err(), Some("no_engine".into()));
        assert!(!app.busy);
    }

    fn calibrated_settings(last_active_mode: Mode) -> Settings {
        let mut s = Settings {
            input: Some(key("id", "Mic")),
            last_active_mode,
            ..Settings::default()
        };
        upsert_calibration(&mut s, key("id", "Mic"), cal());
        s
    }

    #[test]
    fn normal_is_refused_without_a_running_engine() {
        let mut app = inner(calibrated_settings(Mode::Off));
        assert!(app.calibrated() && !app.engine_ready());
        assert!(!app.snapshot().normal_available);
        assert_eq!(app.set_mode(Mode::Normal), Err("no_engine".into()));
        assert_eq!(app.params.mode(), Mode::Off);
        assert_eq!(app.settings.last_active_mode, Mode::Off);
    }

    #[test]
    fn toggle_stays_off_without_a_running_engine() {
        let mut app = inner(calibrated_settings(Mode::Normal));
        assert_eq!(app.toggle(), Ok(()));
        assert_eq!(app.params.mode(), Mode::Off);
        // with an engine the same toggle goes to Normal, and back
        assert_eq!(app.toggle_with(true), Ok(()));
        assert_eq!(app.params.mode(), Mode::Normal);
        assert_eq!(app.toggle_with(true), Ok(()));
        assert_eq!(app.params.mode(), Mode::Off);
    }

    #[test]
    fn save_is_a_no_op_when_not_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let app = AppInner::new(Settings::default(), false, path.clone());
        assert_eq!(app.save(), Ok(()));
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn failed_save_of_last_active_mode_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "").unwrap();
        // the parent "directory" is a file, so the save fails
        let mut app = AppInner::new(
            calibrated_settings(Mode::Off),
            true,
            blocker.join("settings.json"),
        );
        assert_eq!(
            app.set_mode_with(Mode::Normal, true),
            Err("save_failed".into())
        );
        assert_eq!(app.params.mode(), Mode::Normal, "the mode still applies");
    }
}
