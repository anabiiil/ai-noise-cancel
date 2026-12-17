//! Tray (Windows) / menu bar (macOS) icon and menu.

use anc_dsp::Mode;
use anc_engine::EngineStatus;
use tauri::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Emitter, Manager, Wry};

use crate::commands::{self, StateSnapshot};

// The tray is built natively, so its labels live here rather than in
// app/ui/strings.js.
const LABEL_OFF: &str = "إيقاف";
const LABEL_NORMAL: &str = "عادي";
const LABEL_AI: &str = "ذكاء اصطناعي (قريباً)";
const LABEL_OPEN: &str = "فتح النافذة";
const LABEL_QUIT: &str = "خروج";
const AUTO_BYPASSED: &str = "تم الإيقاف تلقائياً";
const APP_NAME: &str = "AI Noise Cancel";

/// Emitted when the main window is shown or hidden to the tray.
pub const WINDOW_VISIBILITY: &str = "window-visibility";

const ID_OFF: &str = "mode-off";
const ID_NORMAL: &str = "mode-normal";
const ID_AI: &str = "mode-ai";
const ID_OPEN: &str = "open-window";
const ID_QUIT: &str = "quit";

/// Handles kept to update checks and the tooltip.
struct Tray {
    off: CheckMenuItem<Wry>,
    normal: CheckMenuItem<Wry>,
    icon: TrayIcon<Wry>,
}

pub fn tooltip(mode: Mode, status: &EngineStatus) -> String {
    let mode = match mode {
        Mode::Off => LABEL_OFF,
        Mode::Normal => LABEL_NORMAL,
    };
    match status {
        EngineStatus::AutoBypassed => format!("{APP_NAME}: {mode} ({AUTO_BYPASSED})"),
        _ => format!("{APP_NAME}: {mode}"),
    }
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let off = CheckMenuItem::with_id(app, ID_OFF, LABEL_OFF, true, true, None::<&str>)?;
    let normal = CheckMenuItem::with_id(app, ID_NORMAL, LABEL_NORMAL, false, false, None::<&str>)?;
    let ai = MenuItem::with_id(app, ID_AI, LABEL_AI, false, None::<&str>)?;
    let open = MenuItem::with_id(app, ID_OPEN, LABEL_OPEN, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, ID_QUIT, LABEL_QUIT, true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&off, &normal, &ai, &sep, &open, &quit])?;

    let mut builder = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .tooltip(tooltip(Mode::Off, &EngineStatus::Stopped))
        .on_menu_event(on_menu_event);
    builder = builder.icon(match app.default_window_icon() {
        Some(icon) => icon.clone(),
        None => tauri::include_image!("icons/32x32.png"),
    });
    let icon = builder.build(app)?;
    app.manage(Tray { off, normal, icon });
    Ok(())
}

fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    let mode = match event.id().as_ref() {
        ID_OFF => Mode::Off,
        ID_NORMAL => Mode::Normal,
        ID_OPEN => return show_main_window(app),
        ID_QUIT => return app.exit(0),
        _ => return,
    };
    // Off the main thread: apply_mode takes the state lock.
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _ = commands::apply_mode(&app, mode);
    });
}

pub fn show_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        emit_visibility(app, true);
    }
}

/// Tells the UI whether the main window is shown (the webview's own
/// `visibilityState` is not reliable for a window hidden to the tray).
pub fn emit_visibility(app: &AppHandle, visible: bool) {
    let _ = app.emit(WINDOW_VISIBILITY, serde_json::json!({ "visible": visible }));
}

/// Sets the check marks, the Normal item's enabled state and the tooltip.
/// Waits for the main thread: never call it with the state lock held.
pub fn refresh(app: &AppHandle, snap: &StateSnapshot) {
    let Some(tray) = app.try_state::<Tray>() else {
        return;
    };
    let _ = tray.off.set_checked(snap.mode == Mode::Off);
    let _ = tray.normal.set_checked(snap.mode == Mode::Normal);
    let _ = tray.normal.set_enabled(snap.normal_available);
    let _ = tray
        .icon
        .set_tooltip(Some(tooltip(snap.mode, &snap.status)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_shows_mode_and_auto_bypass() {
        assert_eq!(
            tooltip(Mode::Normal, &EngineStatus::Running),
            "AI Noise Cancel: عادي"
        );
        assert_eq!(
            tooltip(Mode::Off, &EngineStatus::AutoBypassed),
            "AI Noise Cancel: إيقاف (تم الإيقاف تلقائياً)"
        );
    }
}
