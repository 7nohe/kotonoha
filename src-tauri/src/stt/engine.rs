use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use tauri::{AppHandle, Emitter, Manager};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::audio::TARGET_SAMPLE_RATE;
use crate::events::{emit_pipeline_error, SourceKind, TranscriptEvent, EV_TRANSCRIPT};
use crate::translate::queue::{TranslationQueue, TranslationRequest};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Partial,
    Final,
}

pub struct TranscribeJob {
    pub source: SourceKind,
    pub utterance_id: String,
    pub kind: JobKind,
    pub audio: Vec<f32>,
    /// Language passed to whisper ("ja" / "en")
    pub language: &'static str,
    /// Whether the finalized utterance should be sent to the translation queue
    pub translate: bool,
}

/// Partials are re-transcriptions of an utterance from its beginning, so they
/// make up most of the inference work. Leave this many times the duration of the
/// last one between two of them, so a slow (or busy) Mac gets fewer partials
/// instead of a GPU that never rests.
const PARTIAL_REST: usize = 4;
/// Bounds of the time between two partials of an utterance
const PARTIAL_MIN: usize = TARGET_SAMPLE_RATE as usize * 3 / 2; // 1.5s
const PARTIAL_MAX: usize = TARGET_SAMPLE_RATE as usize * 6; // 6s

#[derive(Clone)]
pub struct SttEngine {
    job_tx: Sender<TranscribeJob>,
    /// Jobs submitted but not finished yet
    pending: Arc<AtomicUsize>,
    /// Smoothed duration of a partial's inference
    partial_ms: Arc<AtomicU32>,
}

impl SttEngine {
    pub fn submit(&self, job: TranscribeJob) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.job_tx.send(job).is_err() {
            // The whisper thread is gone (model failed to load)
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    pub fn has_backlog(&self) -> bool {
        !self.job_tx.is_empty()
    }

    /// How much new audio (in samples) the next partial should wait for
    pub fn partial_interval(&self) -> usize {
        partial_interval(self.partial_ms.load(Ordering::Relaxed))
    }

    /// Blocks until every submitted job is done, or the timeout passes
    pub fn wait_idle(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.pending.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Spawns the single inference thread that owns the whisper context (Metal).
/// Serializes jobs from both mic and system sources to avoid GPU contention.
/// The returned JoinHandle must be joined before process exit: tearing the
/// process down while ggml Metal resources are alive aborts in static destructors.
pub fn spawn(
    app: AppHandle,
    model_path: String,
    translation: TranslationQueue,
) -> (SttEngine, std::thread::JoinHandle<()>) {
    let (job_tx, job_rx) = crossbeam_channel::unbounded::<TranscribeJob>();
    let pending = Arc::new(AtomicUsize::new(0));
    let done = pending.clone();
    let partial_ms = Arc::new(AtomicU32::new(0));
    let measured = partial_ms.clone();

    let handle = std::thread::Builder::new()
        .name("whisper".into())
        .spawn(move || run(app, model_path, job_rx, translation, done, measured))
        .expect("failed to spawn whisper thread");

    (
        SttEngine {
            job_tx,
            pending,
            partial_ms,
        },
        handle,
    )
}

fn partial_interval(partial_ms: u32) -> usize {
    let rest = partial_ms as usize * PARTIAL_REST * TARGET_SAMPLE_RATE as usize / 1000;
    rest.clamp(PARTIAL_MIN, PARTIAL_MAX)
}

fn run(
    app: AppHandle,
    model_path: String,
    job_rx: Receiver<TranscribeJob>,
    translation: TranslationQueue,
    done: Arc<AtomicUsize>,
    partial_ms: Arc<AtomicU32>,
) {
    let mut ctx_params = WhisperContextParameters::default();
    ctx_params.flash_attn(true);
    let ctx = match WhisperContext::new_with_params(&model_path, ctx_params) {
        Ok(ctx) => ctx,
        Err(e) => {
            emit_pipeline_error(&app, format!("Whisper モデルの読み込みに失敗: {e}"));
            return;
        }
    };
    let mut state = match ctx.create_state() {
        Ok(s) => s,
        Err(e) => {
            emit_pipeline_error(&app, format!("Whisper state の作成に失敗: {e}"));
            return;
        }
    };

    let n_threads = (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        / 2)
    .clamp(2, 8) as i32;

    while let Ok(job) = job_rx.recv() {
        // Drain queued jobs in one batch and drop stale partials
        let mut pending = vec![job];
        while let Ok(next) = job_rx.try_recv() {
            pending.push(next);
        }
        let batch = pending.len();
        let jobs = coalesce(pending);

        for job in jobs {
            let mut audio = job.audio;
            // whisper.cpp gets unstable with inputs under ~1s, so zero-pad
            let min_len = TARGET_SAMPLE_RATE as usize * 11 / 10;
            if audio.len() < min_len {
                audio.resize(min_len, 0.0);
            }

            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            params.set_language(Some(job.language));
            params.set_n_threads(n_threads);
            // No temperature fallback: on noisy input it retries the decode up to
            // 6 times at rising temperatures, blowing realtime latency
            params.set_temperature_inc(0.0);
            params.set_no_context(true);
            params.set_suppress_blank(true);
            params.set_suppress_nst(true);
            params.set_print_special(false);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            // Utterances are far shorter than whisper's 30s window. Without this it
            // can seek past the last timestamp and encode the trailing silence as a
            // second window: twice the latency, and silence is what it hallucinates on
            params.set_single_segment(true);

            // whisper always encodes a full 30s window (1500 frames, 50/s) no matter
            // how short the input is; shrinking the encoder context to the actual
            // audio length is the dominant speedup for short realtime segments.
            let audio_ctx = (audio.len() / (TARGET_SAMPLE_RATE as usize / 50) + 64).min(1500);
            params.set_audio_ctx(audio_ctx as i32);

            let is_final = job.kind == JobKind::Final;
            let started = Instant::now();
            if let Err(e) = state.full(params, &audio) {
                eprintln!("whisper inference failed: {e}");
                retract_if_final(&app, &job.utterance_id, job.source, is_final);
                continue;
            }
            let elapsed_ms = started.elapsed().as_millis() as u32;
            if !is_final {
                let smoothed = (partial_ms.load(Ordering::Relaxed) + elapsed_ms) / 2;
                partial_ms.store(smoothed, Ordering::Relaxed);
            }

            let mut text = String::new();
            for segment in state.as_iter() {
                // Filter out hallucinations caused by silence or noise
                if segment.no_speech_probability() > 0.6 {
                    continue;
                }
                if let Ok(s) = segment.to_str() {
                    text.push_str(s);
                }
            }
            let text = text.trim().to_string();
            if text.is_empty() {
                retract_if_final(&app, &job.utterance_id, job.source, is_final);
                continue;
            }
            if is_repetitive(&text) {
                eprintln!("[stt] dropped repetitive hallucination: {text}");
                retract_if_final(&app, &job.utterance_id, job.source, is_final);
                continue;
            }

            eprintln!(
                "[stt] {:?} {} ({:.1}s audio, {elapsed_ms}ms): {}",
                job.source,
                if is_final { "final" } else { "partial" },
                audio.len() as f32 / TARGET_SAMPLE_RATE as f32,
                text
            );

            let _ = app.emit(
                EV_TRANSCRIPT,
                TranscriptEvent {
                    utterance_id: job.utterance_id.clone(),
                    source: job.source,
                    text: text.clone(),
                    is_final,
                },
            );

            if is_final {
                let state = app.state::<crate::state::AppState>();
                state
                    .history
                    .push_final(job.utterance_id.clone(), job.source, text.clone());

                if job.translate {
                    translation.submit(
                        &app,
                        TranslationRequest {
                            utterance_id: job.utterance_id,
                            text,
                        },
                    );
                }
            }
        }
        done.fetch_sub(batch, Ordering::SeqCst);
    }
}

/// A final that yields no text still has to end its utterance: partials may
/// already be on screen, and would otherwise stay there as if still being
/// spoken. An empty final tells the overlay to remove the row.
fn retract_if_final(app: &AppHandle, utterance_id: &str, source: SourceKind, is_final: bool) {
    if !is_final {
        return;
    }
    let _ = app.emit(
        EV_TRANSCRIPT,
        TranscriptEvent {
            utterance_id: utterance_id.to_string(),
            source,
            text: String::new(),
            is_final: true,
        },
    );
}

/// Detects the degenerate repetition loops whisper produces on noise/silence:
/// when a short phrase repeats, the ratio of distinct character trigrams
/// collapses, while natural speech (Japanese or English) stays well above 0.5.
fn is_repetitive(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 24 {
        return false;
    }
    let distinct: std::collections::HashSet<&[char]> = chars.windows(3).collect();
    (distinct.len() as f32) < (chars.len() - 2) as f32 * 0.45
}

/// Keeps only the latest partial per utterance; finals are always kept and
/// processed first to minimize the latency of finalized captions.
/// (Utterance ids are globally unique and each source sends its jobs in order,
/// so a partial can never arrive after its own final within a batch.)
fn coalesce(jobs: Vec<TranscribeJob>) -> Vec<TranscribeJob> {
    let mut finals = Vec::new();
    let mut latest_partial: HashMap<String, TranscribeJob> = HashMap::new();

    for job in jobs {
        match job.kind {
            JobKind::Final => {
                latest_partial.remove(&job.utterance_id);
                finals.push(job);
            }
            JobKind::Partial => {
                latest_partial.insert(job.utterance_id.clone(), job);
            }
        }
    }

    finals.extend(latest_partial.into_values());
    finals
}

#[cfg(test)]
mod tests {
    use super::{is_repetitive, partial_interval, PARTIAL_MAX, PARTIAL_MIN};

    #[test]
    fn repetition_loops_are_dropped() {
        // Real hallucinations observed on ambient-noise input
        assert!(is_repetitive(
            "I'm just a lot. I'm just I'm just a lot. I'm just a lot. I'm just a lot."
        ));
        assert!(is_repetitive(
            "I just, I just I just I just... I just... I just... I just..."
        ));
        assert!(is_repetitive("そうですねそうですねそうですねそうですねそうですね"));
    }

    #[test]
    fn slow_inference_spaces_partials_out() {
        assert_eq!(partial_interval(0), PARTIAL_MIN);
        assert_eq!(partial_interval(150), PARTIAL_MIN);
        assert_eq!(partial_interval(800), 16_000 * 32 / 10); // 0.8s → every 3.2s
        assert_eq!(partial_interval(5_000), PARTIAL_MAX);
    }

    #[test]
    fn natural_speech_is_kept() {
        assert!(!is_repetitive("Let's review the quarterly roadmap. The activation rate improved."));
        assert!(!is_repetitive("来週の定例までにオンボーディングの改善案をまとめておきます。"));
        assert!(!is_repetitive("はい、はい。そうですね。")); // short → skipped
    }
}
