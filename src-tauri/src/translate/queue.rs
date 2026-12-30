use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;

use crate::config::{Config, Direction};
use crate::events::{emit_pipeline_error, TranslationEvent, EV_TRANSLATION};
use crate::state::AppState;

/// Tokens are coalesced and flushed to the UI at most this often
const FLUSH_INTERVAL: Duration = Duration::from_millis(80);

pub struct TranslationRequest {
    pub utterance_id: String,
    pub text: String,
}

#[derive(Clone)]
pub struct TranslationQueue {
    tx: mpsc::Sender<TranslationRequest>,
}

impl TranslationQueue {
    /// Called from the STT thread. Never blocks, even if the queue is congested.
    pub fn submit(&self, app: &AppHandle, req: TranslationRequest) {
        let utterance_id = req.utterance_id.clone();
        if self.tx.try_send(req).is_err() {
            eprintln!("[translate] queue full, dropping request");
            emit_done(app, utterance_id);
        }
    }
}

/// Ends an utterance's translation without adding text to it, so the overlay
/// stops waiting (and shows the original if nothing arrived at all)
fn emit_done(app: &AppHandle, utterance_id: String) {
    let _ = app.emit(
        EV_TRANSLATION,
        TranslationEvent {
            utterance_id,
            delta: String::new(),
            done: true,
        },
    );
}

/// The configured model or, if none is, the first one Ollama has installed
/// (remembered from then on)
async fn resolve_model(app: &AppHandle) -> Option<String> {
    let configured = app.state::<AppState>().config.lock().unwrap().ollama_model.clone();
    if configured.is_some() {
        return configured;
    }
    let first = super::ollama::list_models().await.ok()?.into_iter().next()?;
    app.state::<AppState>().config.lock().unwrap().ollama_model = Some(first.clone());
    Some(first)
}

/// Loads the translation model in the background. Failures stay silent here:
/// the first real request reports them.
pub fn preload(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        if let Some(model) = resolve_model(&app).await {
            if let Err(e) = super::ollama::preload(&model).await {
                eprintln!("[translate] preload failed: {e}");
            }
        }
    });
}

/// Undoes `preload` once translation with this configuration is over. Only for the mode that translates, so a
/// model somebody uses in another app is left alone otherwise.
pub fn unload(config: &Config) {
    if config.direction != Direction::EnJa {
        return;
    }
    if let Some(model) = config.ollama_model.clone() {
        tauri::async_runtime::spawn(async move { super::ollama::unload(&model).await });
    }
}

/// Spawns the Ollama translation worker (on tauri's tokio runtime).
pub fn spawn(app: AppHandle) -> TranslationQueue {
    let (tx, mut rx) = mpsc::channel::<TranslationRequest>(16);

    tauri::async_runtime::spawn(async move {
        let mut warned = false;

        while let Some(req) = rx.recv().await {
            let Some(model) = resolve_model(&app).await else {
                if !warned {
                    emit_pipeline_error(
                        &app,
                        "Ollama が起動していないかモデルがありません。翻訳をスキップします。",
                    );
                    warned = true;
                }
                emit_done(&app, req.utterance_id);
                continue;
            };

            // Coalesce streamed tokens: emitting one IPC event per token floods
            // the webview with re-renders, so flush at most every FLUSH_INTERVAL
            let app_emit = app.clone();
            let utterance_id = req.utterance_id.clone();
            let mut full_text = String::new();
            let mut pending = String::new();
            let mut last_flush = Instant::now();
            let result = super::ollama::translate_stream(&model, &req.text, |delta, done| {
                full_text.push_str(&delta);
                pending.push_str(&delta);
                if done || last_flush.elapsed() >= FLUSH_INTERVAL {
                    let _ = app_emit.emit(
                        EV_TRANSLATION,
                        TranslationEvent {
                            utterance_id: utterance_id.clone(),
                            delta: std::mem::take(&mut pending),
                            done,
                        },
                    );
                    last_flush = Instant::now();
                }
            })
            .await;

            match result {
                Ok(()) => {
                    warned = false;
                    if !full_text.is_empty() {
                        app.state::<AppState>()
                            .history
                            .set_translation(&req.utterance_id, full_text);
                    }
                }
                Err(e) => {
                    emit_done(&app, req.utterance_id);
                    // Notify connection problems only once; transcription keeps running
                    if !warned {
                        emit_pipeline_error(&app, e);
                        warned = true;
                    }
                }
            }
        }
    });

    TranslationQueue { tx }
}
