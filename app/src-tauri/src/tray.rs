//! Tray (Windows) / menu bar (macOS) icon and menu.

use std::sync::Mutex;

use anc_dsp::Mode;
use anc_engine::EngineStatus;
use tauri::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{TrayIcon, TrayIconBuilder};
use tauri::{AppHandle, Emitter, Manager, Wry};

use crate::commands::{self, AppShared, StateSnapshot};
use crate::settings::Language;

/// Every tray label in one language. The tray is built natively, so its
/// labels live here rather than in app/ui/strings.js.
struct Labels {
    off: &'static str,
    normal: &'static str,
    ai: &'static str,
    open: &'static str,
    quit: &'static str,
    auto_bypassed: &'static str,
    running: &'static str,
    stopped: &'static str,
    device_lost: &'static str,
    ai_auto_off: &'static str,
}

const LABELS_AR: Labels = Labels {
    off: "إيقاف",
    normal: "عادي",
    ai: "ذكاء اصطناعي (قريباً)",
    open: "فتح النافذة",
    quit: "خروج",
    auto_bypassed: "تم الإيقاف تلقائياً",
    running: "الصوت شغال",
    stopped: "مفيش صوت — الجهاز مش متاح",
    device_lost: "المايك أو المخرج مش موجود",
    ai_auto_off: "الصوت شغال — الذكاء الاصطناعي اتقفل تلقائياً",
};

const LABELS_EN: Labels = Labels {
    off: "Off",
    normal: "Normal",
    ai: "AI (coming soon)",
    open: "Open window",
    quit: "Quit",
    auto_bypassed: "Turned off automatically",
    running: "Audio is on",
    stopped: "No audio — device not available",
    device_lost: "Mic or output not found",
    ai_auto_off: "Audio is on — AI turned off automatically",
};

const APP_NAME: &str = "AI Noise Cancel";

fn labels(language: Language) -> &'static Labels {
    match language {
        Language::Ar => &LABELS_AR,
        Language::En => &LABELS_EN,
    }
}

/// Emitted when the main window is shown or hidden to the tray.
pub const WINDOW_VISIBILITY: &str = "window-visibility";

const ID_STATUS: &str = "status";
const ID_OFF: &str = "mode-off";
const ID_NORMAL: &str = "mode-normal";
const ID_AI: &str = "mode-ai";
const ID_OPEN: &str = "open-window";
const ID_QUIT: &str = "quit";

/// Handles kept to update labels, checks and the tooltip.
struct Tray {
    status: MenuItem<Wry>,
    off: CheckMenuItem<Wry>,
    normal: CheckMenuItem<Wry>,
    ai: MenuItem<Wry>,
    open: MenuItem<Wry>,
    quit: MenuItem<Wry>,
    icon: TrayIcon<Wry>,
    /// The language the fixed labels are in, so they are only relabelled
    /// when it changes.
    language: Mutex<Language>,
}

/// The disabled first line of the menu: whether audio flows at all, and
/// whether AI cleanup was turned off because the machine could not keep up.
pub fn status_line(
    language: Language,
    status: &EngineStatus,
    ai_auto_disabled: bool,
) -> &'static str {
    let l = labels(language);
    match status {
        EngineStatus::Running if ai_auto_disabled => l.ai_auto_off,
        EngineStatus::Running => l.running,
        EngineStatus::Stopped => l.stopped,
        EngineStatus::DeviceLost { .. } => l.device_lost,
        EngineStatus::AutoBypassed => l.auto_bypassed,
    }
}

pub fn tooltip(
    language: Language,
    mode: Mode,
    status: &EngineStatus,
    ai_auto_disabled: bool,
) -> String {
    let l = labels(language);
    let mode = match mode {
        Mode::Off => l.off,
        Mode::Normal => l.normal,
    };
    match status {
        EngineStatus::Running if !ai_auto_disabled => format!("{APP_NAME}: {mode}"),
        other => format!(
            "{APP_NAME}: {mode} ({})",
            status_line(language, other, ai_auto_disabled)
        ),
    }
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let language = app.state::<AppShared>().lock().settings.language;
    let l = labels(language);
    let status = MenuItem::with_id(
        app,
        ID_STATUS,
        status_line(language, &EngineStatus::Stopped, false),
        false,
        None::<&str>,
    )?;
    let off = CheckMenuItem::with_id(app, ID_OFF, l.off, true, true, None::<&str>)?;
    let normal = CheckMenuItem::with_id(app, ID_NORMAL, l.normal, false, false, None::<&str>)?;
    let ai = MenuItem::with_id(app, ID_AI, l.ai, false, None::<&str>)?;
    let open = MenuItem::with_id(app, ID_OPEN, l.open, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, ID_QUIT, l.quit, true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let sep_top = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(
        app,
        &[&status, &sep_top, &off, &normal, &ai, &sep, &open, &quit],
    )?;

    let mut builder = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .show_menu_on_left_click(true)
        .tooltip(tooltip(language, Mode::Off, &EngineStatus::Stopped, false))
        .on_menu_event(on_menu_event);
    builder = builder.icon(match app.default_window_icon() {
        Some(icon) => icon.clone(),
        None => tauri::include_image!("icons/32x32.png"),
    });
    let icon = builder.build(app)?;
    app.manage(Tray {
        status,
        off,
        normal,
        ai,
        open,
        quit,
        icon,
        language: Mutex::new(language),
    });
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

/// Sets the status line, the check marks, the Normal item's enabled state
/// and the tooltip, and relabels the menu when the language changed.
/// Waits for the main thread: never call it with the state lock held.
pub fn refresh(app: &AppHandle, snap: &StateSnapshot) {
    let Some(tray) = app.try_state::<Tray>() else {
        return;
    };
    let language = snap.language;
    {
        let mut shown = tray.language.lock().unwrap_or_else(|e| e.into_inner());
        if *shown != language {
            let l = labels(language);
            let _ = tray.off.set_text(l.off);
            let _ = tray.normal.set_text(l.normal);
            let _ = tray.ai.set_text(l.ai);
            let _ = tray.open.set_text(l.open);
            let _ = tray.quit.set_text(l.quit);
            *shown = language;
        }
    }
    let _ = tray
        .status
        .set_text(status_line(language, &snap.status, snap.ai_auto_disabled));
    let _ = tray.off.set_checked(snap.mode == Mode::Off);
    let _ = tray.normal.set_checked(snap.mode == Mode::Normal);
    let _ = tray.normal.set_enabled(snap.normal_available);
    let _ = tray.icon.set_tooltip(Some(tooltip(
        language,
        snap.mode,
        &snap.status,
        snap.ai_auto_disabled,
    )));
}

#[cfg(test)]
mod tests {
    use super::*;

    const AR: Language = Language::Ar;
    const EN: Language = Language::En;

    #[test]
    fn tooltip_shows_mode_and_auto_bypass() {
        assert_eq!(
            tooltip(AR, Mode::Normal, &EngineStatus::Running, false),
            "AI Noise Cancel: عادي"
        );
        assert_eq!(
            tooltip(AR, Mode::Off, &EngineStatus::AutoBypassed, false),
            "AI Noise Cancel: إيقاف (تم الإيقاف تلقائياً)"
        );
        assert_eq!(
            tooltip(EN, Mode::Normal, &EngineStatus::Running, false),
            "AI Noise Cancel: Normal"
        );
        assert_eq!(
            tooltip(EN, Mode::Off, &EngineStatus::AutoBypassed, false),
            "AI Noise Cancel: Off (Turned off automatically)"
        );
    }

    #[test]
    fn status_line_tells_stopped_lost_and_bypassed_apart() {
        let lost = EngineStatus::DeviceLost {
            input: true,
            output: false,
        };
        for lang in [AR, EN] {
            let lines = [
                status_line(lang, &EngineStatus::Running, false),
                status_line(lang, &EngineStatus::Stopped, false),
                status_line(lang, &lost, false),
                status_line(lang, &EngineStatus::AutoBypassed, false),
                status_line(lang, &EngineStatus::Running, true),
            ];
            for (i, a) in lines.iter().enumerate() {
                for b in &lines[i + 1..] {
                    assert_ne!(a, b);
                }
            }
        }
        assert_eq!(
            status_line(AR, &EngineStatus::Stopped, false),
            "مفيش صوت — الجهاز مش متاح"
        );
        assert_eq!(
            tooltip(AR, Mode::Off, &EngineStatus::Stopped, false),
            "AI Noise Cancel: إيقاف (مفيش صوت — الجهاز مش متاح)"
        );
        assert_eq!(
            tooltip(AR, Mode::Normal, &lost, false),
            "AI Noise Cancel: عادي (المايك أو المخرج مش موجود)"
        );
        assert_eq!(
            status_line(EN, &EngineStatus::Running, false),
            "Audio is on"
        );
        assert_eq!(
            tooltip(EN, Mode::Off, &EngineStatus::Stopped, false),
            "AI Noise Cancel: Off (No audio — device not available)"
        );
        assert_eq!(
            tooltip(EN, Mode::Normal, &lost, false),
            "AI Noise Cancel: Normal (Mic or output not found)"
        );
    }

    #[test]
    fn ai_auto_disable_shows_in_the_status_line_and_tooltip() {
        assert_eq!(
            status_line(AR, &EngineStatus::Running, true),
            "الصوت شغال — الذكاء الاصطناعي اتقفل تلقائياً"
        );
        assert_eq!(
            tooltip(AR, Mode::Normal, &EngineStatus::Running, true),
            "AI Noise Cancel: عادي (الصوت شغال — الذكاء الاصطناعي اتقفل تلقائياً)"
        );
        assert_eq!(
            tooltip(EN, Mode::Normal, &EngineStatus::Running, true),
            "AI Noise Cancel: Normal (Audio is on — AI turned off automatically)"
        );
        // A device loss is the more important line.
        let lost = EngineStatus::DeviceLost {
            input: false,
            output: true,
        };
        assert_eq!(status_line(AR, &lost, true), "المايك أو المخرج مش موجود");
        assert_eq!(status_line(EN, &lost, true), "Mic or output not found");
    }

    #[test]
    fn every_menu_label_exists_in_both_languages() {
        let (ar, en) = (labels(AR), labels(EN));
        assert_eq!(
            [ar.off, ar.normal, ar.ai, ar.open, ar.quit],
            [
                "إيقاف",
                "عادي",
                "ذكاء اصطناعي (قريباً)",
                "فتح النافذة",
                "خروج"
            ]
        );
        assert_eq!(
            [en.off, en.normal, en.ai, en.open, en.quit],
            ["Off", "Normal", "AI (coming soon)", "Open window", "Quit"]
        );
    }
}
