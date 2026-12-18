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
use std::time::{Duration, Instant};

use anc_ai::AiWorker;
use anc_dsp::{
    measure_noise_floor_db, measure_speech_level_db, Calibration, EnhancerSource, EnhancerState,
    MeterSnapshot, Mode,
};
use anc_engine::{
    list_inputs, list_outputs, resolve_key, DeviceInfo, DeviceKey, Engine, EngineConfig,
    EngineStatus, KeyMatch, SharedParams,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_autostart::ManagerExt;

use crate::settings::{
    self, match_calibration, upsert_calibration, CalibrationMatch, Language, Settings,
    MAX_GATE_RANGE_DB, MAX_MAX_DISTANCE_CM, MIN_GATE_RANGE_DB, MIN_MAX_DISTANCE_CM,
};
use crate::{hotkey, tray};

/// Emitted whenever the mode, the engine status or the calibration changes.
pub const STATE_CHANGED: &str = "state-changed";

const SILENCE_SECONDS: f32 = 2.0;
const SPEECH_SECONDS: f32 = 3.0;
/// Speech must also reach this absolute level: the relative check alone
/// lets hiss pass when the noise floor reads very low (e.g. -120 dB).
const MIN_SPEECH_LEVEL_DB: f32 = -70.0;
/// How often the status watcher retries a missing engine.
pub const RETRY_EVERY: Duration = Duration::from_secs(2);
/// Status watcher poll period.
const WATCH_EVERY: Duration = Duration::from_millis(250);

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
    /// One AI worker for the app's life, shared by every engine, so a
    /// device change does not reload the model.
    pub ai_worker: Option<Arc<AiWorker>>,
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
    /// The AI cleanup setting.
    pub ai_cleanup: bool,
    /// The AI model is loaded in the running engine.
    pub ai_ready: bool,
    /// The AI model could not load or failed; classic Normal runs.
    pub ai_failed: bool,
    /// AI was turned off after the worker repeatedly fell behind.
    pub ai_auto_disabled: bool,
    /// The output currently follows the AI path.
    pub ai_active: bool,
    /// The UI and tray language.
    pub language: Language,
}

/// What the engine says about AI cleanup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiStatus {
    pub ready: bool,
    pub failed: bool,
    pub auto_disabled: bool,
    pub active: bool,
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
            ai_worker: None,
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
            Some(key) => match_calibration(&self.settings, key, self.settings.input_channel),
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
    /// seqlock write (the AI flag is a separate atomic).
    pub fn push_params(&self) {
        let s = &self.settings;
        self.params.set_ai_cleanup(s.ai_cleanup);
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

    pub fn ai_status(&self) -> AiStatus {
        match &self.engine {
            Some(e) => ai_status(
                self.settings.ai_cleanup,
                e.ai_state(),
                e.ai_auto_disabled(),
                e.ai_active(),
            ),
            None => AiStatus::default(),
        }
    }

    pub fn snapshot(&self) -> StateSnapshot {
        let calibrated = self.calibrated();
        let ai = self.ai_status();
        StateSnapshot {
            mode: self.params.mode(),
            status: self.status(),
            calibrated,
            normal_available: calibrated && self.engine_ready(),
            ai_cleanup: self.settings.ai_cleanup,
            ai_ready: ai.ready,
            ai_failed: ai.failed,
            ai_auto_disabled: ai.auto_disabled,
            ai_active: ai.active,
            language: self.settings.language,
        }
    }

    /// Stores the UI language. `code` must be `"ar"` or `"en"`, else
    /// `invalid_value` and nothing changes. A failed save is returned after
    /// the language is applied.
    pub fn set_language(&mut self, code: &str) -> Result<(), String> {
        let language = Language::parse(code).ok_or_else(|| "invalid_value".to_string())?;
        self.settings.language = language;
        self.save()
    }

    /// Stores the AI setting and applies it, ending any auto-disable (on
    /// lets AI run again; off leaves nothing to report). A failed save is
    /// returned after it is applied.
    pub fn set_ai_cleanup(&mut self, on: bool) -> Result<(), String> {
        if let Some(engine) = &self.engine {
            engine.clear_ai_auto_disable();
        }
        self.settings.ai_cleanup = on;
        self.params.set_ai_cleanup(on);
        self.save()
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

    /// Stores a device choice (not saved) and returns the previous one, so
    /// a choice whose engine cannot start can be put back.
    fn swap_devices(&mut self, choice: DeviceChoice) -> DeviceChoice {
        let previous = DeviceChoice {
            input: self.settings.input.take(),
            output: self.settings.output.take(),
            input_channel: self.settings.input_channel,
        };
        self.pending_floor_db = None;
        self.settings.input = choice.input;
        self.settings.output = choice.output;
        self.settings.input_channel = choice.input_channel;
        self.push_params();
        previous
    }

    /// Matches the saved devices with the listed ones (see
    /// [`resolve_saved_devices`]). After a re-key the calibration only
    /// matches by name, so the mode goes Off and the user is asked; the
    /// new keys are saved. Returns whether both devices are present.
    fn resolve_devices(&mut self, inputs: &[DeviceKey], outputs: &[DeviceKey]) -> bool {
        let r = resolve_saved_devices(&mut self.settings, inputs, outputs);
        if r.rekeyed {
            self.pending_floor_db = None;
            // Only a calibration that no longer matches exactly (input
            // re-keyed) stops Normal; a re-keyed output alone does not.
            if !self.calibrated() {
                self.params.set_mode(Mode::Off);
            }
            self.push_params();
            if let Err(e) = self.save() {
                eprintln!("cannot save the re-keyed devices: {e}");
            }
        }
        r.present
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

/// What the UI and tray are told about AI cleanup, from the setting and the
/// running engine's view (`state` is `None` when it has no AI worker, which
/// is a failure while the setting is on). An auto-disable only counts while
/// the setting is on.
pub fn ai_status(
    setting: bool,
    state: Option<EnhancerState>,
    auto_disabled: bool,
    active: bool,
) -> AiStatus {
    AiStatus {
        ready: state == Some(EnhancerState::Ready),
        failed: state == Some(EnhancerState::Failed) || (setting && state.is_none()),
        auto_disabled: setting && auto_disabled,
        active,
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

/// A device selection as stored in the settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceChoice {
    pub input: Option<DeviceKey>,
    pub output: Option<DeviceKey>,
    pub input_channel: Option<usize>,
}

/// What [`resolve_saved_devices`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedDevices {
    /// Both saved devices are listed now.
    pub present: bool,
    /// A saved key was replaced by the current key of its device.
    pub rekeyed: bool,
}

/// The one place saved device keys meet the current device lists, through
/// [`resolve_key`]: an id match is kept as is; a unique name match (the id
/// changed, e.g. another USB port) is re-keyed to the current device, so
/// its calibration then matches by name only and the user is asked; a name
/// shared by two or more devices counts as not present.
pub fn resolve_saved_devices(
    s: &mut Settings,
    inputs: &[DeviceKey],
    outputs: &[DeviceKey],
) -> SavedDevices {
    let mut out = SavedDevices {
        present: true,
        rekeyed: false,
    };
    for (slot, list) in [(&mut s.input, inputs), (&mut s.output, outputs)] {
        let Some(key) = slot.as_mut() else {
            out.present = false;
            continue;
        };
        match resolve_key(key, list) {
            KeyMatch::Exact(_) => {}
            KeyMatch::Renamed(i) => {
                *key = list[i].clone();
                out.rekeyed = true;
            }
            KeyMatch::Missing => out.present = false,
        }
    }
    out
}

/// The status watcher retries a start when no engine runs although devices
/// are chosen, nothing else is starting or capturing, and the last attempt
/// is [`RETRY_EVERY`] old.
pub fn retry_due(
    has_engine: bool,
    busy: bool,
    devices_chosen: bool,
    since_last_attempt: Duration,
) -> bool {
    !has_engine && !busy && devices_chosen && since_last_attempt >= RETRY_EVERY
}

fn keys(list: Vec<DeviceInfo>) -> Vec<DeviceKey> {
    list.into_iter().map(|d| d.key).collect()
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

/// Startup: start the engine when the saved devices are present (see
/// [`try_start`]).
pub fn startup(app: &AppHandle) {
    if let Err(e) = try_start(app) {
        eprintln!("audio engine not started: {e}");
    }
    // Also when no engine starts: the tray's Normal item must be refreshed.
    notify(app);
}

/// Starts the engine in Off when none runs and the saved devices are
/// listed (re-keying them first, see [`resolve_saved_devices`]), then
/// restores Normal if it was the last active mode and the input has an
/// exact calibration. Used at startup, by the status watcher's retries and
/// by `retry_engine`. Does not notify.
fn try_start(app: &AppHandle) -> Result<(), String> {
    let (inputs, outputs) = (keys(list_inputs()), keys(list_outputs()));
    {
        let state = shared(app);
        let mut inner = state.lock();
        if inner.engine.is_some() {
            return Ok(());
        }
        if !inner.resolve_devices(&inputs, &outputs) {
            return Err("devices_missing".into());
        }
    }
    match restart_engine(app, |inner| {
        // A user choice may have started one meanwhile.
        if inner.engine.is_some() {
            Err("already_running".into())
        } else {
            Ok(())
        }
    }) {
        Err(e) if e == "already_running" => return Ok(()),
        other => other?,
    }
    let state = shared(app);
    let mut inner = state.lock();
    if inner.calibrated() && inner.settings.last_active_mode == Mode::Normal {
        if let Err(e) = inner.set_mode(Mode::Normal) {
            eprintln!("cannot restore Normal: {e}");
        }
    }
    Ok(())
}

/// After a device comes back the supervisor may have found it by name
/// under a new id; re-key the settings so its calibration is confirmed.
fn recheck_devices(app: &AppHandle) {
    let (inputs, outputs) = (keys(list_inputs()), keys(list_outputs()));
    shared(app).lock().resolve_devices(&inputs, &outputs);
}

/// Replaces the engine in Off. Devices are closed and opened without the
/// state lock; `busy` keeps captures and other restarts out meanwhile.
/// `prepare` runs under the lock first (e.g. to store new devices); an Err
/// from it aborts before anything is stopped.
fn restart_engine(
    app: &AppHandle,
    prepare: impl FnOnce(&mut AppInner) -> Result<(), String>,
) -> Result<(), String> {
    let (old, cfg, params, worker) = {
        let state = shared(app);
        let mut inner = state.lock();
        if inner.busy {
            return Err("busy".into());
        }
        prepare(&mut inner)?;
        inner.busy = true;
        inner.params.set_mode(Mode::Off);
        // One AI worker for the app's life; it loads the model only once
        // the AI setting asks for it. Without one, AI cleanup is reported
        // as failed and Normal runs on the classic path.
        if inner.ai_worker.is_none() {
            match AiWorker::spawn() {
                Ok(w) => inner.ai_worker = Some(Arc::new(w)),
                Err(e) => eprintln!("AI cleanup unavailable: {e:#}"),
            }
        }
        (
            inner.engine.take(),
            inner.engine_config(),
            inner.params.clone(),
            inner.ai_worker.clone(),
        )
    };
    let _busy = BusyGuard(app);
    // An AI auto-disable carries over to the new engine; only the user
    // ends it.
    let ai_latched = old.as_ref().is_some_and(|e| e.ai_auto_disabled());
    // Joins the old supervisor. `busy` excluded captures, so this is the
    // only reference.
    drop(old);
    let cfg = cfg.ok_or("no_devices")?;
    let ai = worker.map(|w| w as Arc<dyn EnhancerSource>);
    let engine = Engine::start_with_ai(cfg, params, ai).map_err(|e| {
        eprintln!("cannot start the audio engine: {e:#}");
        "engine_start_failed".to_string()
    })?;
    if ai_latched {
        engine.latch_ai_auto_disable();
    }
    shared(app).lock().engine = Some(Arc::new(engine));
    Ok(())
}

/// Emits `state-changed` and refreshes the tray when the engine status or
/// the mode changes on its own (auto-bypass, device loss and recovery),
/// retries a missing engine every [`RETRY_EVERY`], and re-checks the device
/// keys when a lost device comes back.
pub fn spawn_status_watcher(app: AppHandle) {
    let spawned = std::thread::Builder::new()
        .name("anc-status".into())
        .spawn(move || {
            let mut last = snapshot(&app);
            let mut last_attempt = Instant::now();
            loop {
                std::thread::sleep(WATCH_EVERY);
                let due = {
                    let state = shared(&app);
                    let inner = state.lock();
                    retry_due(
                        inner.engine.is_some(),
                        inner.busy,
                        inner.settings.input.is_some() && inner.settings.output.is_some(),
                        last_attempt.elapsed(),
                    )
                };
                if due {
                    last_attempt = Instant::now();
                    // A failure is retried on the next round; not logged
                    // again to keep the log readable.
                    let _ = try_start(&app);
                }
                let now = snapshot(&app);
                if matches!(last.status, EngineStatus::DeviceLost { .. })
                    && !matches!(now.status, EngineStatus::DeviceLost { .. })
                {
                    recheck_devices(&app);
                }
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
    let (engine, worker) = {
        let state = shared(app);
        let mut inner = state.lock();
        inner.params.set_mode(Mode::Off);
        (inner.engine.take(), inner.ai_worker.take())
    };
    // Engine first: it releases the devices and its queue to the worker.
    drop(engine);
    drop(worker);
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
    /// The AI model is loaded in the running engine.
    pub ai_ready: bool,
    /// The AI model could not load or failed; classic Normal runs.
    pub ai_failed: bool,
    /// AI was turned off after the worker repeatedly fell behind.
    pub ai_auto_disabled: bool,
    /// The output currently follows the AI path (latency includes it).
    pub ai_active: bool,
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
        let ai = inner.ai_status();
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
            ai_ready: ai.ready,
            ai_failed: ai.failed,
            ai_auto_disabled: ai.auto_disabled,
            ai_active: ai.active,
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

/// Switches devices. If the engine cannot start on them, the previous
/// devices are put back and restarted, nothing is saved, and the start
/// error is returned.
#[tauri::command]
pub async fn set_devices(
    app: AppHandle,
    input: DeviceKey,
    output: DeviceKey,
    input_channel: Option<usize>,
) -> Result<(), String> {
    run_blocking(move || {
        let choice = DeviceChoice {
            input: Some(input),
            output: Some(output),
            input_channel,
        };
        let mut previous = None;
        let result = restart_engine(&app, |inner| {
            previous = Some(inner.swap_devices(choice));
            Ok(())
        });
        let result = match (result, previous) {
            (Ok(()), _) => shared(&app).lock().save(),
            (Err(e), Some(previous)) => {
                let had_devices = previous.input.is_some() && previous.output.is_some();
                shared(&app).lock().swap_devices(previous);
                if had_devices {
                    if let Err(e) = restart_engine(&app, |_| Ok(())) {
                        eprintln!("cannot restart the previous devices: {e}");
                    }
                }
                Err(e)
            }
            (Err(e), None) => Err(e),
        };
        notify(&app);
        result
    })
    .await
}

/// Tries to start the engine on the saved devices now (the status watcher
/// also retries on its own).
#[tauri::command]
pub async fn retry_engine(app: AppHandle) -> Result<(), String> {
    run_blocking(move || {
        let result = try_start(&app);
        notify(&app);
        result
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
            let channel = inner.settings.input_channel;
            upsert_calibration(&mut inner.settings, input, channel, cal);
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
                    let channel = inner.settings.input_channel;
                    upsert_calibration(&mut inner.settings, input, channel, cal);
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

/// Turns AI cleanup on or off; on also ends an AI auto-disable (the
/// banner's "رجّعه").
#[tauri::command]
pub async fn set_ai_cleanup(app: AppHandle, on: bool) -> Result<(), String> {
    run_blocking(move || {
        let result = shared(&app).lock().set_ai_cleanup(on);
        notify(&app);
        result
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
pub async fn set_keep_running_in_background(app: AppHandle, on: bool) -> Result<(), String> {
    run_blocking(move || update_settings(&app, |s| s.keep_running_in_background = on)).await
}

/// Changes the UI language and relabels the tray at once.
#[tauri::command]
pub async fn set_language(app: AppHandle, language: String) -> Result<(), String> {
    run_blocking(move || {
        let result = shared(&app).lock().set_language(&language);
        notify(&app);
        result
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
        upsert_calibration(&mut s, key("old-id", "Mic"), None, cal());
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
        upsert_calibration(&mut s, key("id", "Mic"), None, cal());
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
        upsert_calibration(&mut s, key("id", "Mic"), None, cal());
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

    #[test]
    fn saved_devices_resolve_by_id_then_unique_name() {
        let inputs = [
            key("mic-2", "USB Mic"),
            key("t1", "Twin"),
            key("t2", "Twin"),
        ];
        let outputs = [key("bh", "BlackHole 2ch")];
        // Same ids: present, unchanged.
        let mut s = Settings {
            input: Some(key("mic-2", "USB Mic")),
            output: Some(key("bh", "BlackHole 2ch")),
            ..Settings::default()
        };
        let r = resolve_saved_devices(&mut s, &inputs, &outputs);
        assert_eq!((r.present, r.rekeyed), (true, false));
        // New id, unique name: re-keyed to the current device.
        s.input = Some(key("mic-1", "USB Mic"));
        let r = resolve_saved_devices(&mut s, &inputs, &outputs);
        assert_eq!((r.present, r.rekeyed), (true, true));
        assert_eq!(s.input, Some(key("mic-2", "USB Mic")));
        // Two devices share the name: not present, key untouched.
        s.input = Some(key("t0", "Twin"));
        let r = resolve_saved_devices(&mut s, &inputs, &outputs);
        assert_eq!((r.present, r.rekeyed), (false, false));
        assert_eq!(s.input, Some(key("t0", "Twin")));
        // Missing output, or nothing chosen.
        s.input = Some(key("mic-2", "USB Mic"));
        assert!(!resolve_saved_devices(&mut s, &inputs, &[]).present);
        assert!(!resolve_saved_devices(&mut Settings::default(), &inputs, &outputs).present);
    }

    #[test]
    fn rekeyed_input_asks_before_normal() {
        let mut s = calibrated_settings(Mode::Normal);
        s.output = Some(key("bh", "BlackHole 2ch"));
        let mut app = inner(s);
        app.params.set_mode(Mode::Normal);
        assert!(app.calibrated());
        // The mic came back on another port: same name, new id.
        let present = app.resolve_devices(&[key("id-2", "Mic")], &[key("bh", "BlackHole 2ch")]);
        assert!(present);
        assert_eq!(app.settings.input, Some(key("id-2", "Mic")));
        assert!(matches!(
            app.calibration_match(),
            CalibrationMatch::NameOnly(_)
        ));
        assert!(!app.calibrated());
        assert_eq!(app.params.mode(), Mode::Off);
        assert_eq!(app.params.snapshot().unwrap().calibration, None);
    }

    #[test]
    fn rekeyed_output_alone_keeps_normal() {
        let mut s = calibrated_settings(Mode::Normal);
        s.output = Some(key("bh", "BlackHole 2ch"));
        let mut app = inner(s);
        app.params.set_mode(Mode::Normal);
        let present = app.resolve_devices(&[key("id", "Mic")], &[key("bh-2", "BlackHole 2ch")]);
        assert!(present);
        assert_eq!(app.settings.output, Some(key("bh-2", "BlackHole 2ch")));
        assert!(app.calibrated());
        assert_eq!(app.params.mode(), Mode::Normal);
    }

    #[test]
    fn ai_cleanup_setting_is_pushed_and_reported() {
        let mut app = inner(Settings {
            ai_cleanup: true,
            ..calibrated_settings(Mode::Normal)
        });
        assert!(app.params.ai_cleanup(), "pushed at start");
        let snap = app.snapshot();
        assert!(snap.ai_cleanup);
        // No engine: nothing loaded, nothing to report.
        assert!(!snap.ai_ready && !snap.ai_failed && !snap.ai_auto_disabled && !snap.ai_active);
        assert_eq!(app.set_ai_cleanup(false), Ok(()));
        assert!(!app.params.ai_cleanup());
        assert!(!app.settings.ai_cleanup);
        assert!(!app.snapshot().ai_cleanup);
        assert_eq!(app.set_ai_cleanup(true), Ok(()));
        assert!(app.params.ai_cleanup() && app.settings.ai_cleanup);
    }

    #[test]
    fn ai_status_reports_ready_failed_and_auto_disabled() {
        use EnhancerState::*;
        let s = ai_status(true, Some(Ready), false, true);
        assert!(s.ready && !s.failed && !s.auto_disabled && s.active);
        let s = ai_status(true, Some(Ready), true, false);
        assert!(s.ready && s.auto_disabled && !s.active);
        // Switched off: an old latch is not reported.
        assert!(!ai_status(false, Some(Ready), true, false).auto_disabled);
        let s = ai_status(true, Some(Failed), false, false);
        assert!(s.failed && !s.ready);
        let s = ai_status(true, Some(Loading), false, false);
        assert!(!s.ready && !s.failed);
        // An engine without an AI worker: failed, not loading forever.
        let s = ai_status(true, None, false, false);
        assert!(s.failed && !s.ready);
        assert_eq!(ai_status(false, None, false, false), AiStatus::default());
    }

    #[test]
    fn ai_cleanup_change_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut app = AppInner::new(Settings::default(), true, path.clone());
        assert_eq!(app.set_ai_cleanup(true), Ok(()));
        assert!(settings::load(&path).settings.ai_cleanup);
        assert_eq!(app.set_ai_cleanup(false), Ok(()));
        assert!(!settings::load(&path).settings.ai_cleanup);
    }

    #[test]
    fn language_change_is_saved_and_shown_in_the_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut app = AppInner::new(Settings::default(), true, path.clone());
        assert_eq!(app.snapshot().language, Language::Ar);
        assert_eq!(app.set_language("en"), Ok(()));
        assert_eq!(app.snapshot().language, Language::En);
        assert_eq!(settings::load(&path).settings.language, Language::En);
        assert_eq!(app.set_language("ar"), Ok(()));
        assert_eq!(settings::load(&path).settings.language, Language::Ar);
    }

    #[test]
    fn unknown_language_is_refused_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut app = AppInner::new(Settings::default(), true, path.clone());
        for bad in ["fr", "", "EN", "arabic"] {
            assert_eq!(app.set_language(bad), Err("invalid_value".into()), "{bad}");
        }
        assert_eq!(app.settings.language, Language::Ar);
        assert!(!path.exists(), "a refused value is not saved");
    }

    #[test]
    fn retry_only_when_chosen_devices_have_no_engine() {
        let late = RETRY_EVERY;
        assert!(retry_due(false, false, true, late));
        assert!(!retry_due(true, false, true, late), "engine running");
        assert!(!retry_due(false, true, true, late), "busy");
        assert!(!retry_due(false, false, false, late), "no devices chosen");
        assert!(!retry_due(false, false, true, late / 2), "too soon");
    }

    #[test]
    fn swap_devices_puts_back_the_previous_choice() {
        let mut s = calibrated_settings(Mode::Off);
        s.output = Some(key("bh", "BlackHole 2ch"));
        s.input_channel = None;
        let mut app = inner(s);
        app.pending_floor_db = Some(-60.0);
        let before = app.settings.clone();
        let previous = app.swap_devices(DeviceChoice {
            input: Some(key("other", "Other Mic")),
            output: Some(key("bh", "BlackHole 2ch")),
            input_channel: Some(1),
        });
        assert!(!app.calibrated());
        assert_eq!(app.pending_floor_db, None);
        app.swap_devices(previous);
        assert_eq!(app.settings.input, before.input);
        assert_eq!(app.settings.output, before.output);
        assert_eq!(app.settings.input_channel, before.input_channel);
        assert_eq!(app.params.snapshot().unwrap().calibration, Some(cal()));
    }
}
