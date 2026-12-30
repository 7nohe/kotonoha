mod audio;
mod commands;
mod config;
mod events;
mod history;
mod overlay;
mod pipeline;
mod state;
mod stt;
mod translate;
mod tray;

use tauri::Manager;

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_nspanel::init())
        .plugin(tauri_plugin_macos_permissions::init())
        .manage(state::AppState::default())
        .invoke_handler(tauri::generate_handler![
            commands::set_click_through,
            commands::set_overlay_content_size,
            commands::reset_overlay_position,
            commands::show_settings,
            commands::start_capture,
            commands::stop_capture,
            commands::get_config,
            commands::set_config,
            commands::list_ollama_models,
            commands::check_ollama,
            commands::check_permissions,
            commands::request_microphone_permission,
            commands::request_system_audio_permission,
            commands::request_screen_recording_permission,
            commands::list_whisper_models,
            commands::download_whisper_model,
            commands::is_onboarding_needed,
            commands::export_transcript,
            commands::list_sessions,
            commands::export_session,
            commands::delete_session,
        ])
        .setup(|app| {
            // Redirect whisper.cpp's stderr spam through the log crate
            whisper_rs::install_logging_hooks();

            // Load persisted configuration
            let loaded = config::load(app.handle());
            *app.state::<state::AppState>().config.lock().unwrap() = loaded;

            // Resident app with no Dock icon (tray + overlay only)
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            tray::init_tray(app.handle())?;
            overlay::init_overlay_panel(app.handle()).map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;

            // On first launch (no model downloaded yet), open onboarding in the settings window
            if !stt::models::is_ready(app.handle()) {
                let _ = commands::show_settings(app.handle().clone());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the settings window frees it (the tray opens a new one). During
            // onboarding it only hides, or reopening it would lose the running download
            if window.label() == "settings" && !stt::models::is_ready(window.app_handle()) {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
