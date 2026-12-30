use tauri::{AppHandle, Emitter, Manager};

use crate::config::{AutoExport, Config};
use crate::events::{EV_CAPTURE_STATE, EV_CONFIG_CHANGED};
use crate::history::{self, HistoryEntry, SessionInfo};
use crate::pipeline::PipelineParams;
use crate::state::AppState;
use crate::stt::models;
use crate::translate::ollama;
use crate::{audio, config, pipeline, stt, translate};

#[tauri::command]
pub fn set_click_through(app: AppHandle, enabled: bool) -> Result<(), String> {
    let window = app
        .get_webview_window("overlay")
        .ok_or("overlay window not found")?;
    window
        .set_ignore_cursor_events(enabled)
        .map_err(|e| e.to_string())?;

    let state = app.state::<AppState>();
    state
        .click_through
        .store(enabled, std::sync::atomic::Ordering::Relaxed);
    crate::tray::sync_click_through_item(&app, enabled);
    Ok(())
}

/// Resizes the overlay window to hug the pill (size in logical px, reported
/// by the frontend) so clicks outside the visible pill reach apps underneath
#[tauri::command]
pub fn set_overlay_content_size(app: AppHandle, width: f64, height: f64) -> Result<(), String> {
    crate::overlay::resize_to_content(&app, width, height)
}

/// Brings the overlay back to the bottom center of the primary display
#[tauri::command]
pub fn reset_overlay_position(app: AppHandle) -> Result<(), String> {
    crate::overlay::reset_position(&app)
}

/// Opens the settings window. It exists only while open (`"create": false` in
/// tauri.conf.json): a hidden one would keep a whole web process in memory.
#[tauri::command]
pub fn show_settings(app: AppHandle) -> Result<(), String> {
    let window = match app.get_webview_window("settings") {
        Some(window) => window,
        None => {
            let windows = &app.config().app.windows;
            let config = windows
                .iter()
                .find(|w| w.label == "settings")
                .ok_or("settings window not configured")?;
            tauri::WebviewWindowBuilder::from_config(&app, config)
                .and_then(|builder| builder.build())
                .map_err(|e| e.to_string())?
        }
    };
    window.show().map_err(|e| e.to_string())?;
    window.set_focus().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn get_config(app: AppHandle) -> Config {
    app.state::<AppState>().config.lock().unwrap().clone()
}

/// How long the models stay loaded after capture stops. Long enough to pause and
/// resume without a reload, short enough to give the memory back after a meeting.
const UNLOAD_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// How long an auto-export waits for the last utterance to be transcribed
const EXPORT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Saves the configuration. Restarts the pipelines if capturing and the change
/// affects them (a restart drops audio, so unrelated settings must not cause one).
#[tauri::command]
pub async fn set_config(app: AppHandle, config: Config) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let was_capturing = is_capturing(&app);

        let previous = {
            let state = app.state::<AppState>();
            let mut current = state.config.lock().unwrap();
            std::mem::replace(&mut *current, config.clone())
        };
        let _ = app.emit(EV_CONFIG_CHANGED, config.clone());
        config::save(&app, &config)?;

        // (No model set means automatic: that keeps using the one already loaded)
        let other_model =
            config.ollama_model.is_some() && config.ollama_model != previous.ollama_model;
        if config.direction != previous.direction || other_model {
            translate::queue::unload(&previous);
        }

        if was_capturing && previous.capture_settings() != config.capture_settings() {
            stop_capture_impl(&app)?;
            start_capture_impl(&app)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn list_ollama_models() -> Result<Vec<String>, String> {
    ollama::list_models().await
}

#[tauri::command]
pub async fn check_ollama() -> bool {
    ollama::check().await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionStatus {
    pub microphone: bool,
    pub screen_recording: bool,
    /// Whether this macOS can only capture system audio via Screen Recording
    pub needs_screen_recording: bool,
}

#[tauri::command]
pub async fn check_permissions() -> PermissionStatus {
    PermissionStatus {
        microphone: tauri_plugin_macos_permissions::check_microphone_permission().await,
        screen_recording: tauri_plugin_macos_permissions::check_screen_recording_permission().await,
        needs_screen_recording: !audio::system_catap::is_supported(),
    }
}

#[tauri::command]
pub async fn request_microphone_permission() -> Result<(), String> {
    tauri_plugin_macos_permissions::request_microphone_permission().await
}

/// Makes macOS ask for System Audio Recording. There is no API to request it;
/// starting a process tap is what brings up the prompt.
#[tauri::command]
pub async fn request_system_audio_permission() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (producer, _consumer) = rtrb::RingBuffer::<f32>::new(1);
        let (_stop_tx, stop_rx) = std::sync::mpsc::channel();
        audio::system_catap::start(producer, stop_rx)?;
        std::thread::sleep(std::time::Duration::from_secs(1));
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn request_screen_recording_permission() {
    tauri_plugin_macos_permissions::request_screen_recording_permission().await
}

#[tauri::command]
pub fn list_whisper_models(app: AppHandle) -> Result<Vec<models::WhisperModelInfo>, String> {
    models::list(&app)
}

#[tauri::command]
pub async fn download_whisper_model(app: AppHandle, file: String) -> Result<(), String> {
    models::download(app, file).await
}

#[tauri::command]
pub fn is_onboarding_needed(app: AppHandle) -> bool {
    !models::is_ready(&app)
}

/// Builds the export Markdown and writes it to ~/Downloads. Returns the path.
/// The filename derives from the session start so re-exports overwrite their
/// earlier copy instead of piling up; `-summary` keeps both variants apart.
async fn export_entries(
    app: &AppHandle,
    entries: &[HistoryEntry],
    with_summary: bool,
) -> Result<String, String> {
    let started: chrono::DateTime<chrono::Local> = entries
        .first()
        .ok_or("書き出す発話がまだありません")?
        .time
        .into();

    let mut md = format!("# ミーティング記録 {}\n\n", started.format("%Y-%m-%d %H:%M"));

    if with_summary {
        let model = app.state::<AppState>().config.lock().unwrap().ollama_model.clone();
        let model = match model {
            Some(m) => m,
            None => ollama::list_models()
                .await?
                .into_iter()
                .next()
                .ok_or("Ollama にモデルがありません")?,
        };
        let summary = ollama::summarize(&model, &history::to_plain_text(entries)).await?;
        md.push_str("## サマリ\n\n");
        md.push_str(&summary);
        md.push_str("\n\n## トランスクリプト\n\n");
    }
    md.push_str(&history::to_markdown(entries));

    let dir = app
        .path()
        .download_dir()
        .map_err(|e| format!("Downloads フォルダが見つかりません: {e}"))?;
    let suffix = if with_summary { "-summary" } else { "" };
    let path = dir.join(format!("kotonoha-{}{}.md", started.format("%Y%m%d-%H%M%S"), suffix));
    std::fs::write(&path, md).map_err(|e| e.to_string())?;
    eprintln!("[export] wrote {}", path.display());
    Ok(path.to_string_lossy().into_owned())
}

/// Exports the current session's history as a Markdown file in ~/Downloads.
/// With `with_summary`, prepends an Ollama-generated summary (key points / decisions / TODOs).
#[tauri::command]
pub async fn export_transcript(app: AppHandle, with_summary: bool) -> Result<String, String> {
    let entries = app.state::<AppState>().history.snapshot();
    export_entries(&app, &entries, with_summary).await
}

/// Fire-and-forget export of the current session: reveals the file in Finder
/// on success, surfaces errors on the overlay. Shared by the tray menu and
/// auto-export on stop.
pub fn export_and_reveal(app: AppHandle, with_summary: bool) {
    tauri::async_runtime::spawn(async move {
        match export_transcript(app.clone(), with_summary).await {
            Ok(path) => {
                let _ = std::process::Command::new("open").args(["-R", &path]).spawn();
            }
            Err(e) => {
                eprintln!("[export] export failed: {e}");
                crate::events::emit_pipeline_error(&app, e);
            }
        }
    });
}

/// Lists stored sessions (newest first) for the settings window
#[tauri::command]
pub fn list_sessions(app: AppHandle) -> Result<Vec<SessionInfo>, String> {
    history::list_sessions(&app)
}

/// Exports a stored session (by id from `list_sessions`) as Markdown
#[tauri::command]
pub async fn export_session(app: AppHandle, id: String, with_summary: bool) -> Result<String, String> {
    let entries = history::load_session(&app, &id)?;
    export_entries(&app, &entries, with_summary).await
}

#[tauri::command]
pub fn delete_session(app: AppHandle, id: String) -> Result<(), String> {
    history::delete_session(&app, &id)
}

/// Starts the capture + transcription pipelines per the current config.
/// Runs off the main thread: model loading and SCK enumeration are slow.
/// Each user-initiated start opens a fresh session (config-change restarts go
/// through `start_capture_impl` directly and keep the running session).
#[tauri::command]
pub async fn start_capture(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !is_capturing(&app) {
            let state = app.state::<AppState>();
            // Persistence failing must not block a live meeting
            if let Err(e) = state.history.rotate_session(&app) {
                crate::events::emit_pipeline_error(&app, e);
            }
        }
        start_capture_impl(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn stop_capture(app: AppHandle) -> Result<(), String> {
    let was_capturing = is_capturing(&app);
    {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || stop_capture_impl(&app))
            .await
            .map_err(|e| e.to_string())??;
    }

    if was_capturing {
        unload_later(&app);
    }

    // Auto-export runs only on a real user-initiated stop with something to
    // export, never on the stop/start cycle set_config performs
    let auto_export = app.state::<AppState>().config.lock().unwrap().auto_export;
    if !was_capturing || auto_export == AutoExport::Off {
        return Ok(());
    }
    let engine = app.state::<AppState>().stt_engine.lock().unwrap().clone();
    if let Some(engine) = engine {
        tauri::async_runtime::spawn_blocking(move || engine.wait_idle(EXPORT_WAIT))
            .await
            .map_err(|e| e.to_string())?;
    }
    if app.state::<AppState>().history.is_empty() {
        return Ok(());
    }
    match auto_export {
        AutoExport::Off => {}
        AutoExport::Transcript => export_and_reveal(app, false),
        AutoExport::Summary => export_and_reveal(app, true),
    }
    Ok(())
}

/// Frees the whisper model (and Ollama's, if we used it) unless capture has been
/// started again by then
fn unload_later(app: &AppHandle) {
    use std::sync::atomic::Ordering;

    let app = app.clone();
    let generation = app.state::<AppState>().capture_generation.load(Ordering::SeqCst);
    let _ = std::thread::Builder::new().name("unload".into()).spawn(move || {
        std::thread::sleep(UNLOAD_AFTER);
        let state = app.state::<AppState>();
        {
            let _guard = state.capture_lock.lock().unwrap();
            if state.capture_generation.load(Ordering::SeqCst) != generation || is_capturing(&app) {
                return;
            }
            drop_engine(&state);
        }
        let config = state.config.lock().unwrap().clone();
        translate::queue::unload(&config);
    });
}

/// Ends the whisper thread and waits until its Metal context is gone
fn drop_engine(state: &AppState) {
    drop(state.stt_engine.lock().unwrap().take());
    let handle = state.stt_thread.lock().unwrap().take();
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

fn start_capture_impl(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let _guard = state.capture_lock.lock().unwrap();
    state
        .capture_generation
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (mic_enabled, system_enabled, language, translate) = {
        let config = state.config.lock().unwrap();
        (
            config.mic_enabled,
            config.system_enabled,
            config.whisper_language(),
            config.direction == crate::config::Direction::EnJa,
        )
    };

    let translation = {
        let mut guard = state.translation_queue.lock().unwrap();
        if guard.is_none() {
            *guard = Some(translate::queue::spawn(app.clone()));
        }
        guard.as_ref().unwrap().clone()
    };

    if translate {
        translate::queue::preload(app.clone());
    }

    let engine = {
        let mut guard = state.stt_engine.lock().unwrap();
        if guard.is_none() {
            let model_path = models::whisper_model_path(app)?;
            let (engine, handle) = stt::engine::spawn(
                app.clone(),
                model_path.to_string_lossy().into_owned(),
                translation,
            );
            *state.stt_thread.lock().unwrap() = Some(handle);
            *guard = Some(engine);
        }
        guard.as_ref().unwrap().clone()
    };

    let params = PipelineParams {
        vad_model_path: models::vad_model_path(app)?.to_string_lossy().into_owned(),
        language,
        translate,
    };

    if mic_enabled {
        let mut guard = state.mic_pipeline.lock().unwrap();
        if guard.is_none() {
            *guard = Some(pipeline::start_mic(app.clone(), engine.clone(), params.clone())?);
        }
    }

    if system_enabled {
        let mut guard = state.system_pipeline.lock().unwrap();
        if guard.is_none() {
            *guard = Some(pipeline::start_system(app.clone(), engine.clone(), params)?);
        }
    }

    let _ = app.emit(EV_CAPTURE_STATE, true);
    Ok(())
}

fn stop_capture_impl(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let _guard = state.capture_lock.lock().unwrap();
    drop(state.mic_pipeline.lock().unwrap().take());
    drop(state.system_pipeline.lock().unwrap().take());
    let _ = app.emit(EV_CAPTURE_STATE, false);
    Ok(())
}

pub fn is_capturing(app: &AppHandle) -> bool {
    let state = app.state::<AppState>();
    let mic = state.mic_pipeline.lock().unwrap().is_some();
    let system = state.system_pipeline.lock().unwrap().is_some();
    mic || system
}

/// Tears down audio + whisper threads. Must run before exiting: process
/// teardown while the ggml Metal context is alive aborts in static destructors.
pub fn shutdown(app: &AppHandle) {
    let state = app.state::<AppState>();
    let _guard = state.capture_lock.lock().unwrap();
    drop(state.mic_pipeline.lock().unwrap().take());
    drop(state.system_pipeline.lock().unwrap().take());
    // Bounded by the in-flight inference plus the utterance that stopping the
    // pipelines flushed (~a second each at most)
    drop_engine(&state);
}
