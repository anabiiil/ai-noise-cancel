pub mod commands;
pub mod hotkey;
pub mod settings;
pub mod tray;

use tauri::{AppHandle, Manager, RunEvent, WindowEvent};

use commands::{AppInner, AppShared};

/// Passed by the login item; the app then starts in the tray only.
const AUTOSTART_ARG: &str = "--autostart";

fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let path = settings::settings_path();
    let loaded = settings::load(&path);
    if !loaded.save_allowed {
        eprintln!(
            "settings at {} could not be read or backed up; changes will not be saved",
            path.display()
        );
    }
    app.manage(AppShared::new(AppInner::new(
        loaded.settings,
        loaded.save_allowed,
        path,
    )));
    tray::create(app)?;
    hotkey::register_initial(app);
    if !std::env::args().any(|a| a == AUTOSTART_ARG) {
        tray::show_main_window(app);
    }
    // Opening devices blocks; keep it off the main thread.
    let handle = app.clone();
    std::thread::Builder::new()
        .name("anc-startup".into())
        .spawn(move || commands::startup(&handle))?;
    commands::spawn_status_watcher(app.clone());
    Ok(())
}

pub fn run() {
    let app = tauri::Builder::default()
        // First, so a second launch exits before touching any device.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::show_main_window(app);
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(hotkey::on_shortcut)
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .arg(AUTOSTART_ARG)
                .build(),
        )
        .setup(|app| setup(app.handle()))
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                tray::emit_visibility(window.app_handle(), false);
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_state,
            commands::get_meter,
            commands::set_devices,
            commands::set_mode,
            commands::toggle_bypass,
            commands::set_max_distance,
            commands::set_noise_strength,
            commands::set_gate_range,
            commands::calibrate_silence,
            commands::calibrate_speech,
            commands::accept_name_only_calibration,
            commands::clear_auto_bypass,
            commands::set_ai_cleanup,
            commands::retry_engine,
            commands::set_hotkey,
            commands::set_start_at_login,
            commands::ack_first_run,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");
    app.run(|app, event| match event {
        RunEvent::Exit => commands::shutdown(app),
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => tray::show_main_window(app),
        _ => {}
    });
}
