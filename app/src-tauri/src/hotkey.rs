//! Global shortcut that toggles bypass, registered from `settings.hotkey`.
//!
//! Registration waits for the main thread, so it never runs with the state
//! lock held.

use std::sync::Mutex;

use tauri::AppHandle;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};

use crate::commands::{self, AppShared};
use tauri::Manager;

/// Serializes `set` calls (separate from the state lock).
static CHANGE: Mutex<()> = Mutex::new(());

/// Plugin handler for every registered shortcut (there is only one).
pub fn on_shortcut(app: &AppHandle, _shortcut: &Shortcut, event: ShortcutEvent) {
    if event.state != ShortcutState::Pressed {
        return;
    }
    // Off the main thread: the toggle takes the state lock.
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _ = commands::toggle_bypass_action(&app);
    });
}

fn parse(accel: &str) -> Option<Shortcut> {
    accel.parse::<Shortcut>().ok()
}

/// Registers the saved hotkey at startup. A failure is logged and shown to
/// the UI through `hotkey_active`; the tray still works.
pub fn register_initial(app: &AppHandle) {
    let accel = app.state::<AppShared>().lock().settings.hotkey.clone();
    let ok = match parse(&accel) {
        Some(s) => match app.global_shortcut().register(s) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("cannot register hotkey {accel}: {e}");
                false
            }
        },
        None => {
            eprintln!("invalid hotkey in settings: {accel}");
            false
        }
    };
    app.state::<AppShared>().lock().hotkey_active = ok;
}

/// Registers `accel`, then drops the old shortcut. On failure the old one
/// stays registered.
pub fn set(app: &AppHandle, accel: String) -> Result<(), String> {
    let _serial = CHANGE.lock().unwrap_or_else(|e| e.into_inner());
    let new = parse(&accel).ok_or("hotkey_invalid")?;
    let (old_accel, was_active) = {
        let state = app.state::<AppShared>();
        let inner = state.lock();
        (inner.settings.hotkey.clone(), inner.hotkey_active)
    };
    let old = parse(&old_accel).filter(|_| was_active);
    let gs = app.global_shortcut();
    if old != Some(new) {
        gs.register(new).map_err(|e| {
            eprintln!("cannot register hotkey {accel}: {e}");
            "hotkey_unavailable".to_string()
        })?;
        if let Some(old) = old {
            if let Err(e) = gs.unregister(old) {
                eprintln!("cannot unregister hotkey {old_accel}: {e}");
            }
        }
    }
    let state = app.state::<AppShared>();
    let mut inner = state.lock();
    inner.settings.hotkey = accel;
    inner.hotkey_active = true;
    inner.save()
}
